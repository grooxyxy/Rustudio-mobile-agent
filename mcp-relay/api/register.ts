import type { VercelRequest, VercelResponse } from "@vercel/node";
import {
  TTL_SECONDS,
  deleteTunnel,
  getBaseUrl,
  getStorageBackend,
  saveTunnel,
  setCorsHeaders,
  validateKey,
  validateTunnelUrl,
} from "../lib/store";

interface RegisterBody {
  key?: unknown;
  tunnelUrl?: unknown;
  token?: unknown;
}

function parseJsonBody(req: VercelRequest): RegisterBody {
  if (!req.body) return {};
  if (typeof req.body === "string") {
    try {
      return JSON.parse(req.body) as RegisterBody;
    } catch {
      return {};
    }
  }
  if (typeof req.body === "object") {
    return req.body as RegisterBody;
  }
  return {};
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

  if (req.method === "POST") {
    const body = parseJsonBody(req);

    const keyCheck = validateKey(body.key);
    if (!keyCheck.ok) {
      res.status(400).json({ ok: false, error: keyCheck.error });
      return;
    }

    const urlCheck = validateTunnelUrl(body.tunnelUrl);
    if (!urlCheck.ok) {
      res.status(400).json({ ok: false, error: urlCheck.error });
      return;
    }

    let token: string | undefined;
    if (body.token !== undefined && body.token !== null && body.token !== "") {
      if (typeof body.token !== "string" || body.token.trim().length > 512) {
        res
          .status(400)
          .json({ ok: false, error: "token must be a string up to 512 characters." });
        return;
      }
      token = body.token.trim();
    }

    try {
      await saveTunnel(keyCheck.key, {
        tunnelUrl: urlCheck.tunnelUrl,
        token,
        updatedAt: Date.now(),
      });
    } catch (err) {
      const message = err instanceof Error ? err.message : "Failed to save tunnel.";
      res.status(500).json({ ok: false, error: message });
      return;
    }

    const baseUrl = getBaseUrl(req);
    res.status(200).json({
      ok: true,
      permanentMcpUrl: `${baseUrl}/api/mcp/${keyCheck.key}`,
      gptEndpoint: `${baseUrl}/api/gpt/call`,
      gptOpenApiUrl: `${baseUrl}/api/gpt/openapi.json`,
      storage: getStorageBackend(),
      ttlSeconds: TTL_SECONDS,
    });
    return;
  }

  if (req.method === "DELETE") {
    const body = parseJsonBody(req);
    const rawKey = body.key ?? (Array.isArray(req.query.key) ? req.query.key[0] : req.query.key);
    const keyCheck = validateKey(rawKey);
    if (!keyCheck.ok) {
      res.status(400).json({ ok: false, error: keyCheck.error });
      return;
    }

    try {
      const deleted = await deleteTunnel(keyCheck.key);
      res.status(200).json({ ok: true, deleted });
    } catch (err) {
      const message = err instanceof Error ? err.message : "Failed to delete tunnel.";
      res.status(500).json({ ok: false, error: message });
    }
    return;
  }

  res.status(405).json({ ok: false, error: "Method not allowed. Use POST or DELETE." });
}
