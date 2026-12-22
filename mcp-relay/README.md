# Rustudio MCP Relay

Zero-credit-card **Vercel Serverless** MCP Relay and ChatGPT Connect Code bridge for **Rustudio Android**.

It gives every Rustudio Android user:
- A **permanent HTTPS MCP URL** (`https://<your-app>.vercel.app/api/mcp/<key>`) that works in **Claude** (Mobile / Web / Desktop) and **ChatGPT Connectors** even when the underlying phone tunnel URL changes.
- A **Connect Code bridge** (`/api/gpt/openapi.json` + `/api/gpt/call`) for a **ChatGPT Custom GPT** ("Rustudio Companion").

Built with zero runtime npm dependencies—plain TypeScript + native `fetch` talking directly to **Turso SQLite over HTTP** (recommended, 500M reads + 10M writes/month free), with **Upstash Redis REST** and in-memory `Map` fallbacks plus a 45s warm-instance read cache.

---

## 3-Step Zero-Credit-Card Deployment

### Step 1: Push to GitHub
Push your repository containing the `mcp-relay/` folder to GitHub (public or private).

### Step 2: Import `mcp-relay` in Vercel Hobby (Free Tier)
1. Sign in to [Vercel](https://vercel.com) on the **Hobby Free Tier** (no credit card required).
2. Click **Add New → Project** and import your GitHub repository.
3. Under **Root Directory**, click **Edit** and select `mcp-relay`.
4. Leave Framework Preset as **Other** and click **Deploy**.

### Step 3: Add Turso (Recommended Free Tier) & Copy Your URL
1. Create a free database at [Turso](https://turso.tech) (no credit card required; 500M row reads/mo & 10M row writes/mo).
2. In your Vercel project → **Settings → Environment Variables**, add:
   - `TURSO_DATABASE_URL` (your `libsql://...turso.io` or `https://...turso.io` URL)
   - `TURSO_AUTH_TOKEN` (your database auth token)
3. Trigger a **Redeploy** so the serverless functions pick up the new environment variables. The `tunnels` table is created automatically on first request.
4. Copy your deployment URL (`https://<your-app>.vercel.app`) and paste it into:
   - **Rustudio Android → MCP Settings → Relay URL**: `https://<your-app>.vercel.app`
   - **Claude / ChatGPT Connectors**: `https://<your-app>.vercel.app/api/mcp/<your-key>`
   - **ChatGPT Custom GPT → Actions → Import from URL**: `https://<your-app>.vercel.app/api/gpt/openapi.json`

> **Fallback backends:** If `TURSO_DATABASE_URL` / `TURSO_AUTH_TOKEN` are not set, the relay automatically falls back to **Upstash Redis** (`UPSTASH_REDIS_REST_URL` + `UPSTASH_REDIS_REST_TOKEN`), and finally to an in-memory `Map` for local testing.

---

## API Endpoints

| Method | Path | Purpose |
| --- | --- | --- |
| `POST` | `/api/register` | Register `{ key, tunnelUrl, token? }` (24h TTL). Returns `permanentMcpUrl`, `gptEndpoint`, `gptOpenApiUrl`, and `storage`. |
| `DELETE` | `/api/register` | Remove `{ key }` mapping when Rustudio shuts down MCP. |
| `POST` / `GET` / `DELETE` | `/api/mcp/<key>` | Permanent Streamable HTTP / SSE MCP proxy (forwards `Mcp-Session-Id`, `Authorization`, and injects `bypass-tunnel-reminder: true`). |
| `GET` | `/api/gpt/openapi.json` | Dynamically generates the OpenAPI 3.1.0 schema pointing to your deployed Vercel host for ChatGPT Custom GPT Actions. |
| `POST` | `/api/gpt/call` | ChatGPT Connect Code bridge supporting `{ connectCode, action: "list_tools" }` and `{ connectCode, action: "call_tool", toolName, arguments }`. |
| `POST` | `/api/gpt/tools` | Alias rewritten to `/api/gpt/call` for the OpenAPI `listTools` operation. |

## Security & Validation
- **Key validation:** `key` / `connectCode` must be 32–128 URL-safe characters (`A-Z`, `a-z`, `0-9`, `_`, `-`).
- **SSRF protection:** `tunnelUrl` must be `https://`, contain no embedded credentials, and cannot target `localhost`, `.local`, `.internal`, or private/link-local/reserved IPv4 & IPv6 ranges.
- **Offline handling:** Unregistered or expired keys return HTTP `503` with a clear message instructing the user to toggle MCP ON in Rustudio.

## Local Typecheck

```bash
cd mcp-relay
npm install
npm run typecheck
```
