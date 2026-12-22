import type { VercelRequest, VercelResponse } from "@vercel/node";
import {
  type TunnelRecord,
  getTunnel,
  invalidateCachedTunnel,
  setCorsHeaders,
  validateKey,
} from "../../lib/store";

interface GptCallBody {
  connectCode?: unknown;
  action?: unknown;
  toolName?: unknown;
  arguments?: unknown;
}

interface JsonRpcResponse {
  jsonrpc?: string;
  id?: string | number | null;
  result?: Record<string, unknown>;
  error?: { code?: number; message?: string; data?: unknown };
}

function parseBody(req: VercelRequest): GptCallBody {
  if (!req.body) return {};
  if (typeof req.body === "string") {
    try {
      return JSON.parse(req.body) as GptCallBody;
    } catch {
      return {};
    }
  }
  if (typeof req.body === "object") {
    return req.body as GptCallBody;
  }
  return {};
}

function parseSseJsonRpc(sseText: string, expectedId: number): JsonRpcResponse | null {
  const lines = sseText.split(/\r?\n/);
  let dataBuffer: string[] = [];
  let lastParsed: JsonRpcResponse | null = null;

  const flushEvent = (): JsonRpcResponse | null => {
    if (dataBuffer.length === 0) return null;
    const payload = dataBuffer.join("\n").trim();
    dataBuffer = [];
    if (!payload) return null;
    try {
      const parsed = JSON.parse(payload) as JsonRpcResponse;
      lastParsed = parsed;
      if (parsed.id === expectedId) {
        return parsed;
      }
    } catch {
      // Ignore non-JSON SSE comments or keep-alive frames
    }
    return null;
  };

  for (const line of lines) {
    if (line.startsWith("data:")) {
      dataBuffer.push(line.slice(5).trimStart());
    } else if (line.trim() === "") {
      const match = flushEvent();
      if (match) return match;
    }
  }

  return flushEvent() ?? lastParsed;
}

async function sendMcpJsonRpc(
  tunnelUrl: string,
  token: string | undefined,
  sessionId: string | undefined,
  payload: Record<string, unknown>,
  expectedId?: number
): Promise<{
  status: number;
  sessionId?: string;
  rpc: JsonRpcResponse | null;
  rawText?: string;
}> {
  const headers: Record<string, string> = {
    "Content-Type": "application/json",
    Accept: "application/json, text/event-stream",
    "bypass-tunnel-reminder": "true",
  };

  if (token) {
    headers.Authorization = `Bearer ${token}`;
  }
  if (sessionId) {
    headers["Mcp-Session-Id"] = sessionId;
  }

  const response = await fetch(tunnelUrl, {
    method: "POST",
    headers,
    body: JSON.stringify(payload),
    redirect: "follow",
  });

  const nextSessionId = response.headers.get("mcp-session-id") ?? sessionId;
  const contentType = response.headers.get("content-type")?.toLowerCase() ?? "";
  const text = await response.text();

  if (!text.trim()) {
    return { status: response.status, sessionId: nextSessionId, rpc: null };
  }

  if (contentType.includes("text/event-stream")) {
    const rpc = parseSseJsonRpc(text, expectedId ?? 0);
    return {
      status: response.status,
      sessionId: nextSessionId,
      rpc,
      rawText: rpc ? undefined : text.slice(0, 500),
    };
  }

  try {
    const rpc = JSON.parse(text) as JsonRpcResponse;
    return { status: response.status, sessionId: nextSessionId, rpc };
  } catch {
    return {
      status: response.status,
      sessionId: nextSessionId,
      rpc: null,
      rawText: text.slice(0, 500),
    };
  }
}

export default async function handler(
  req: VercelRequest,
  res: VercelResponse
): Promise<void> {
  setCorsHeaders(res);

  if (req.method === "OPTIONS") {
    res.status(204).end();
    return;
  }

  if (req.method !== "POST") {
    res.status(405).json({ ok: false, error: "Method not allowed. Use POST." });
    return;
  }

  const body = parseBody(req);

  const keyCheck = validateKey(body.connectCode);
  if (!keyCheck.ok) {
    res.status(400).json({
      ok: false,
      error: `Invalid connectCode: ${keyCheck.error}`,
    });
    return;
  }

  // Default to list_tools if called via /api/gpt/tools rewrite without an explicit action
  const inferredAction =
    body.action ?? (req.url?.includes("/api/gpt/tools") ? "list_tools" : undefined);

  if (inferredAction !== "list_tools" && inferredAction !== "call_tool") {
    res.status(400).json({
      ok: false,
      error: "action must be 'list_tools' or 'call_tool'.",
    });
    return;
  }

  if (inferredAction === "call_tool") {
    if (typeof body.toolName !== "string" || !body.toolName.trim()) {
      res.status(400).json({
        ok: false,
        error: "toolName is required when action is 'call_tool'.",
      });
      return;
    }
    if (
      body.arguments !== undefined &&
      (typeof body.arguments !== "object" ||
        body.arguments === null ||
        Array.isArray(body.arguments))
    ) {
      res.status(400).json({
        ok: false,
        error: "arguments must be a JSON object when provided.",
      });
      return;
    }
  }

  let record: TunnelRecord | null;
  try {
    record = await getTunnel(keyCheck.key);
  } catch (err) {
    const message = err instanceof Error ? err.message : "Relay storage error.";
    res.status(500).json({ ok: false, error: message });
    return;
  }

  if (!record) {
    res.status(503).json({
      ok: false,
      error:
        "Rustudio is offline. Open Rustudio on your Android device and toggle MCP ON, then try again.",
    });
    return;
  }

  const initPayload = {
    jsonrpc: "2.0",
    id: 1,
    method: "initialize",
    params: {
      protocolVersion: "2025-03-26",
      capabilities: {},
      clientInfo: {
        name: "rustudio-gpt-bridge",
        version: "1.0.0",
      },
    },
  };

  try {
    // Step 1: Initialize MCP session (with stale-cache retry if tunnel reconnected)
    let initResp: Awaited<ReturnType<typeof sendMcpJsonRpc>> | null = null;
    let firstErr: unknown = null;
    try {
      initResp = await sendMcpJsonRpc(record.tunnelUrl, record.token, undefined, initPayload, 1);
    } catch (err) {
      firstErr = err;
    }

    if (
      !initResp ||
      initResp.status === 502 ||
      initResp.status === 503 ||
      initResp.status === 504
    ) {
      invalidateCachedTunnel(keyCheck.key);
      const freshRecord = await getTunnel(keyCheck.key, { bypassCache: true }).catch(() => null);
      if (
        freshRecord &&
        (freshRecord.tunnelUrl !== record.tunnelUrl || freshRecord.token !== record.token)
      ) {
        record = freshRecord;
        firstErr = null;
        initResp = await sendMcpJsonRpc(record.tunnelUrl, record.token, undefined, initPayload, 1);
      }
    }

    if (!initResp) {
      throw firstErr instanceof Error ? firstErr : new Error("Upstream request failed.");
    }

    if (initResp.status >= 400 && !initResp.rpc?.result) {
      res.status(502).json({
        ok: false,
        error:
          initResp.rpc?.error?.message ??
          `Rustudio MCP initialize failed with HTTP ${initResp.status}.`,
      });
      return;
    }

    const sessionId = initResp.sessionId;

    // Best-effort MCP initialized notification
    await sendMcpJsonRpc(record.tunnelUrl, record.token, sessionId, {
      jsonrpc: "2.0",
      method: "notifications/initialized",
    }).catch(() => undefined);

    // Step 2: Execute requested MCP operation
    if (inferredAction === "list_tools") {
      const listResp = await sendMcpJsonRpc(
        record.tunnelUrl,
        record.token,
        sessionId,
        {
          jsonrpc: "2.0",
          id: 2,
          method: "tools/list",
          params: {},
        },
        2
      );

      if (listResp.rpc?.error) {
        res.status(502).json({
          ok: false,
          error: listResp.rpc.error.message ?? "MCP tools/list returned an error.",
        });
        return;
      }

      if (!listResp.rpc?.result) {
        res.status(502).json({
          ok: false,
          error: `Unexpected response from Rustudio MCP (HTTP ${listResp.status}).`,
        });
        return;
      }

      res.status(200).json({
        ok: true,
        tools: listResp.rpc.result.tools ?? [],
      });
      return;
    }

    const toolName = (body.toolName as string).trim();
    const toolArgs = (body.arguments as Record<string, unknown> | undefined) ?? {};

    const callResp = await sendMcpJsonRpc(
      record.tunnelUrl,
      record.token,
      sessionId,
      {
        jsonrpc: "2.0",
        id: 2,
        method: "tools/call",
        params: {
          name: toolName,
          arguments: toolArgs,
        },
      },
      2
    );

    if (callResp.rpc?.error) {
      res.status(502).json({
        ok: false,
        toolName,
        error: callResp.rpc.error.message ?? "MCP tools/call returned an error.",
      });
      return;
    }

    if (!callResp.rpc?.result) {
      res.status(502).json({
        ok: false,
        toolName,
        error: `Unexpected response from Rustudio MCP (HTTP ${callResp.status}).`,
      });
      return;
    }

    res.status(200).json({
      ok: true,
      toolName,
      isError: Boolean(callResp.rpc.result.isError),
      content: callResp.rpc.result.content ?? [],
      ...(callResp.rpc.result.structuredContent !== undefined
        ? { structuredContent: callResp.rpc.result.structuredContent }
        : {}),
    });
  } catch (err) {
    const detail = err instanceof Error ? err.message : "Upstream request failed.";
    res.status(503).json({
      ok: false,
      error: `Could not reach your Rustudio device (${detail}). Toggle MCP OFF and ON in Rustudio to reconnect.`,
    });
  }
}
