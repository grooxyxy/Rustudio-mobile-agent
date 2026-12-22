import type { VercelRequest, VercelResponse } from "@vercel/node";

export interface TunnelRecord {
  tunnelUrl: string;
  token?: string;
  updatedAt: number;
}

export type StorageBackend = "turso" | "upstash" | "memory";

export const TTL_SECONDS = 86_400; // 24 hours
const REDIS_PREFIX = "rustudio:mcp:";
const KEY_REGEX = /^[A-Za-z0-9_-]{32,128}$/;
const WARM_CACHE_TTL_MS = 45_000; // 45s warm-instance read cache
const WARM_CACHE_MAX_ENTRIES = 2_000;

interface CachedTunnel {
  record: TunnelRecord;
  cachedAt: number;
}

// Persist fallback Map & warm read cache across warm serverless invocations.
const globalForStore = globalThis as typeof globalThis & {
  __rustudioMcpMemoryStore?: Map<string, TunnelRecord>;
  __rustudioMcpReadCache?: Map<string, CachedTunnel>;
  __rustudioMcpTursoSchemaReady?: boolean;
};

const memoryStore: Map<string, TunnelRecord> =
  globalForStore.__rustudioMcpMemoryStore ?? new Map<string, TunnelRecord>();
globalForStore.__rustudioMcpMemoryStore = memoryStore;

const readCache: Map<string, CachedTunnel> =
  globalForStore.__rustudioMcpReadCache ?? new Map<string, CachedTunnel>();
globalForStore.__rustudioMcpReadCache = readCache;

function isRecordExpired(record: TunnelRecord, now = Date.now()): boolean {
  return now - record.updatedAt > TTL_SECONDS * 1000;
}

function getCachedTunnel(key: string): TunnelRecord | null {
  const entry = readCache.get(key);
  if (!entry) return null;
  const now = Date.now();
  if (now - entry.cachedAt > WARM_CACHE_TTL_MS || isRecordExpired(entry.record, now)) {
    readCache.delete(key);
    return null;
  }
  return entry.record;
}

function setCachedTunnel(key: string, record: TunnelRecord): void {
  if (readCache.size >= WARM_CACHE_MAX_ENTRIES) {
    const oldestKey = readCache.keys().next().value;
    if (oldestKey !== undefined) {
      readCache.delete(oldestKey);
    }
  }
  readCache.set(key, { record, cachedAt: Date.now() });
}

export function invalidateCachedTunnel(key: string): void {
  readCache.delete(key);
}

function getTursoConfig(): { url: string; token: string } | null {
  const rawUrl = (
    process.env.TURSO_DATABASE_URL ||
    process.env.TURSO_URL ||
    process.env.LIBSQL_URL
  )?.trim();
  const token = (
    process.env.TURSO_AUTH_TOKEN ||
    process.env.TURSO_TOKEN ||
    process.env.LIBSQL_AUTH_TOKEN
  )?.trim();
  if (!rawUrl || !token) {
    return null;
  }
  const normalizedUrl = rawUrl
    .replace(/^(libsql|turso):\/\//i, "https://")
    .replace(/\/+$/, "");
  return { url: `${normalizedUrl}/v2/pipeline`, token };
}

function getUpstashConfig(): { url: string; token: string } | null {
  const url = (process.env.UPSTASH_REDIS_REST_URL || process.env.KV_REST_API_URL)?.trim();
  const token = (process.env.UPSTASH_REDIS_REST_TOKEN || process.env.KV_REST_API_TOKEN)?.trim();
  if (!url || !token) {
    return null;
  }
  return { url: url.replace(/\/+$/, ""), token };
}

export function isUsingTurso(): boolean {
  return getTursoConfig() !== null;
}

export function isUsingUpstash(): boolean {
  return !isUsingTurso() && getUpstashConfig() !== null;
}

export function getStorageBackend(): StorageBackend {
  if (getTursoConfig() !== null) return "turso";
  if (getUpstashConfig() !== null) return "upstash";
  return "memory";
}

type TursoArg =
  | { type: "text"; value: string }
  | { type: "integer"; value: string }
  | { type: "null" };

interface TursoCell {
  type: string;
  value?: string | null;
}

interface TursoExecuteResult {
  rows?: TursoCell[][];
  affected_row_count?: number;
}

interface TursoPipelineStepResult {
  type: "ok" | "error";
  response?: {
    type: string;
    result?: TursoExecuteResult;
  };
  error?: {
    message?: string;
    code?: string;
  };
}

interface TursoPipelineResponse {
  results?: TursoPipelineStepResult[];
}

const CREATE_TUNNELS_TABLE_SQL = `
CREATE TABLE IF NOT EXISTS tunnels (
  key TEXT PRIMARY KEY,
  tunnel_url TEXT NOT NULL,
  token TEXT,
  updated_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL
)`;

async function tursoExecute(
  sql: string,
  args: TursoArg[] = [],
  ensureSchema = true
): Promise<TursoExecuteResult> {
  const cfg = getTursoConfig();
  if (!cfg) {
    throw new Error("Turso environment variables are not configured");
  }

  const includeSchema = ensureSchema && !globalForStore.__rustudioMcpTursoSchemaReady;
  const requests: Array<Record<string, unknown>> = [];
  if (includeSchema) {
    requests.push({
      type: "execute",
      stmt: { sql: CREATE_TUNNELS_TABLE_SQL },
    });
  }
  requests.push({
    type: "execute",
    stmt: args.length > 0 ? { sql, args } : { sql },
  });
  requests.push({ type: "close" });

  const response = await fetch(cfg.url, {
    method: "POST",
    headers: {
      Authorization: `Bearer ${cfg.token}`,
      "Content-Type": "application/json",
    },
    body: JSON.stringify({ requests }),
  });

  if (!response.ok) {
    const text = await response.text().catch(() => "");
    throw new Error(
      `Turso HTTP error (${response.status}): ${text.slice(0, 200)}`
    );
  }

  const data = (await response.json()) as TursoPipelineResponse;
  const results = data.results ?? [];

  for (const step of results) {
    if (step.type === "error") {
      throw new Error(
        `Turso query failed: ${step.error?.message || step.error?.code || "unknown error"}`
      );
    }
  }

  if (includeSchema) {
    globalForStore.__rustudioMcpTursoSchemaReady = true;
  }

  const targetStep = results[includeSchema ? 1 : 0];
  return targetStep?.response?.result ?? {};
}

async function upstashCommand<T = unknown>(
  command: (string | number)[]
): Promise<T> {
  const cfg = getUpstashConfig();
  if (!cfg) {
    throw new Error("Upstash Redis environment variables are not configured");
  }

  const response = await fetch(cfg.url, {
    method: "POST",
    headers: {
      Authorization: `Bearer ${cfg.token}`,
      "Content-Type": "application/json",
    },
    body: JSON.stringify(command),
  });

  if (!response.ok) {
    const text = await response.text().catch(() => "");
    if (text.includes("max requests limit exceeded")) {
      throw new Error(
        "Upstash Redis free-tier request limit exceeded. Configure TURSO_DATABASE_URL and TURSO_AUTH_TOKEN in Vercel Environment Variables and redeploy."
      );
    }
    throw new Error(
      `Upstash REST error (${response.status}): ${text.slice(0, 200)}`
    );
  }

  const data = (await response.json()) as { result?: T; error?: string };
  if (data.error) {
    throw new Error(`Upstash command failed: ${data.error}`);
  }
  return data.result as T;
}

export async function checkStorageHealth(): Promise<{
  backend: StorageBackend;
  ok: boolean;
  error?: string;
}> {
  const backend = getStorageBackend();
  try {
    if (backend === "turso") {
      await tursoExecute("SELECT 1", [], true);
      return { backend, ok: true };
    }
    if (backend === "upstash") {
      await upstashCommand(["PING"]);
      return { backend, ok: true };
    }
    return { backend, ok: true };
  } catch (err) {
    return {
      backend,
      ok: false,
      error: err instanceof Error ? err.message : "Unknown storage error",
    };
  }
}

export function validateKey(key: unknown): { ok: true; key: string } | { ok: false; error: string } {
  if (typeof key !== "string") {
    return { ok: false, error: "key must be a string." };
  }
  const trimmed = key.trim();
  if (!KEY_REGEX.test(trimmed)) {
    return {
      ok: false,
      error:
        "key must be 32-128 URL-safe characters (letters, digits, '_' or '-').",
    };
  }
  return { ok: true, key: trimmed };
}

function isPrivateOrReservedIpv4(octets: number[]): boolean {
  const [a, b] = octets;
  if (a === 0) return true; // 0.0.0.0/8
  if (a === 10) return true; // 10.0.0.0/8
  if (a === 100 && b >= 64 && b <= 127) return true; // 100.64.0.0/10 (CGNAT)
  if (a === 127) return true; // 127.0.0.0/8 (loopback)
  if (a === 169 && b === 254) return true; // 169.254.0.0/16 (link-local / metadata)
  if (a === 172 && b >= 16 && b <= 31) return true; // 172.16.0.0/12
  if (a === 192 && b === 0 && octets[2] === 0) return true; // 192.0.0.0/24
  if (a === 192 && b === 0 && octets[2] === 2) return true; // 192.0.2.0/24
  if (a === 192 && b === 168) return true; // 192.168.0.0/16
  if (a === 198 && (b === 18 || b === 19)) return true; // 198.18.0.0/15
  if (a >= 224) return true; // multicast & reserved (224.0.0.0/4, 240.0.0.0/4)
  return false;
}

function isBlockedHost(hostname: string): boolean {
  const normalized = hostname.toLowerCase().replace(/\.$/, "");
  if (!normalized) return true;

  // Reject localhost and internal DNS suffixes
  if (
    normalized === "localhost" ||
    normalized.endsWith(".localhost") ||
    normalized.endsWith(".local") ||
    normalized.endsWith(".internal") ||
    normalized.endsWith(".home.arpa")
  ) {
    return true;
  }

  // IPv6 literal (URL.hostname wraps IPv6 in brackets in Node)
  if (normalized.startsWith("[") && normalized.endsWith("]")) {
    const ipv6 = normalized.slice(1, -1);
    if (
      ipv6 === "::1" ||
      ipv6 === "::" ||
      ipv6.startsWith("fc") ||
      ipv6.startsWith("fd") ||
      ipv6.startsWith("fe8") ||
      ipv6.startsWith("fe9") ||
      ipv6.startsWith("fea") ||
      ipv6.startsWith("feb") ||
      ipv6.startsWith("ff") ||
      ipv6.startsWith("::ffff:") ||
      ipv6.startsWith("0:0:0:0:0:ffff:")
    ) {
      return true;
    }
    return false;
  }

  // Dotted IPv4 literal
  const ipv4Match = normalized.match(/^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/);
  if (ipv4Match) {
    const octets = ipv4Match.slice(1).map((part) => Number(part));
    if (octets.some((n) => n < 0 || n > 255)) return true;
    return isPrivateOrReservedIpv4(octets);
  }

  // Reject numeric-only / hex / octal IP shorthand or single-label internal hostnames
  if (/^(0x[0-9a-f]+|\d+)$/i.test(normalized) || !normalized.includes(".")) {
    return true;
  }

  return false;
}

export function validateTunnelUrl(
  rawUrl: unknown
): { ok: true; tunnelUrl: string } | { ok: false; error: string } {
  if (typeof rawUrl !== "string") {
    return { ok: false, error: "tunnelUrl must be a string." };
  }
  const trimmed = rawUrl.trim();
  if (!trimmed || trimmed.length > 2048) {
    return { ok: false, error: "tunnelUrl must be a non-empty HTTPS URL." };
  }

  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return { ok: false, error: "tunnelUrl is not a valid URL." };
  }

  if (parsed.protocol !== "https:") {
    return { ok: false, error: "tunnelUrl must use the https:// protocol." };
  }

  if (parsed.username || parsed.password) {
    return { ok: false, error: "tunnelUrl must not include embedded credentials." };
  }

  if (isBlockedHost(parsed.hostname)) {
    return {
      ok: false,
      error: "tunnelUrl cannot target localhost, private, or internal network addresses.",
    };
  }

  return { ok: true, tunnelUrl: parsed.toString() };
}

export async function saveTunnel(
  key: string,
  record: TunnelRecord
): Promise<void> {
  const backend = getStorageBackend();

  if (backend === "turso") {
    const expiresAt = record.updatedAt + TTL_SECONDS * 1000;
    await tursoExecute(
      `INSERT INTO tunnels (key, tunnel_url, token, updated_at, expires_at)
       VALUES (?, ?, ?, ?, ?)
       ON CONFLICT(key) DO UPDATE SET
         tunnel_url = excluded.tunnel_url,
         token = excluded.token,
         updated_at = excluded.updated_at,
         expires_at = excluded.expires_at`,
      [
        { type: "text", value: key },
        { type: "text", value: record.tunnelUrl },
        record.token !== undefined
          ? { type: "text", value: record.token }
          : { type: "null" },
        { type: "integer", value: String(Math.trunc(record.updatedAt)) },
        { type: "integer", value: String(Math.trunc(expiresAt)) },
      ]
    );
    setCachedTunnel(key, record);
    return;
  }

  if (backend === "upstash") {
    await upstashCommand([
      "SETEX",
      `${REDIS_PREFIX}${key}`,
      TTL_SECONDS,
      JSON.stringify(record),
    ]);
    setCachedTunnel(key, record);
    return;
  }

  memoryStore.set(key, record);
}

export async function getTunnel(
  key: string,
  opts?: { bypassCache?: boolean }
): Promise<TunnelRecord | null> {
  const backend = getStorageBackend();
  const bypassCache = opts?.bypassCache ?? false;

  if (backend === "turso") {
    if (!bypassCache) {
      const cached = getCachedTunnel(key);
      if (cached) return cached;
    }

    const now = Date.now();
    const result = await tursoExecute(
      `SELECT tunnel_url, token, updated_at
       FROM tunnels
       WHERE key = ? AND expires_at > ?
       LIMIT 1`,
      [
        { type: "text", value: key },
        { type: "integer", value: String(Math.trunc(now)) },
      ]
    );
    const row = result.rows?.[0];
    if (!row || row.length < 3) return null;

    const tunnelUrl = row[0]?.type === "text" ? row[0].value ?? "" : "";
    if (!tunnelUrl) return null;

    const token =
      row[1]?.type === "text" && typeof row[1].value === "string" && row[1].value.length > 0
        ? row[1].value
        : undefined;
    const updatedAt = Number(row[2]?.value ?? now);
    const record: TunnelRecord = {
      tunnelUrl,
      token,
      updatedAt: Number.isFinite(updatedAt) ? updatedAt : now,
    };

    if (isRecordExpired(record, now)) {
      return null;
    }

    setCachedTunnel(key, record);
    return record;
  }

  if (backend === "upstash") {
    if (!bypassCache) {
      const cached = getCachedTunnel(key);
      if (cached) return cached;
    }

    const raw = await upstashCommand<string | null>([
      "GET",
      `${REDIS_PREFIX}${key}`,
    ]);
    if (!raw) return null;
    try {
      const parsed = JSON.parse(raw) as TunnelRecord;
      if (typeof parsed?.tunnelUrl === "string") {
        setCachedTunnel(key, parsed);
        return parsed;
      }
      return null;
    } catch {
      return null;
    }
  }

  const record = memoryStore.get(key);
  if (!record) return null;
  if (isRecordExpired(record)) {
    memoryStore.delete(key);
    return null;
  }
  return record;
}

export async function deleteTunnel(key: string): Promise<boolean> {
  readCache.delete(key);
  const backend = getStorageBackend();

  if (backend === "turso") {
    const result = await tursoExecute(
      "DELETE FROM tunnels WHERE key = ?",
      [{ type: "text", value: key }]
    );
    return Number(result.affected_row_count ?? 0) > 0;
  }

  if (backend === "upstash") {
    const deleted = await upstashCommand<number>([
      "DEL",
      `${REDIS_PREFIX}${key}`,
    ]);
    return Number(deleted) > 0;
  }

  return memoryStore.delete(key);
}

export function setCorsHeaders(res: VercelResponse): void {
  res.setHeader("Access-Control-Allow-Origin", "*");
  res.setHeader("Access-Control-Allow-Methods", "GET, POST, DELETE, OPTIONS");
  res.setHeader(
    "Access-Control-Allow-Headers",
    "Content-Type, Authorization, Accept, Mcp-Session-Id, Last-Event-ID, MCP-Protocol-Version"
  );
  res.setHeader(
    "Access-Control-Expose-Headers",
    "Mcp-Session-Id, Content-Type, MCP-Protocol-Version"
  );
}

export function getBaseUrl(req: VercelRequest): string {
  const protoHeader = req.headers["x-forwarded-proto"];
  const proto =
    (Array.isArray(protoHeader) ? protoHeader[0] : protoHeader)
      ?.split(",")[0]
      ?.trim() || "https";
  const hostHeader = req.headers["x-forwarded-host"] ?? req.headers.host;
  const host =
    (Array.isArray(hostHeader) ? hostHeader[0] : hostHeader)
      ?.split(",")[0]
      ?.trim() || "localhost:3000";
  return `${proto}://${host}`;
}
