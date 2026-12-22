import type { VercelRequest, VercelResponse } from "@vercel/node";
import {
  checkStorageHealth,
  getStorageBackend,
  isUsingTurso,
  isUsingUpstash,
  setCorsHeaders,
} from "../lib/store";

export default async function handler(
  req: VercelRequest,
  res: VercelResponse
): Promise<void> {
  setCorsHeaders(res);

  if (req.method === "OPTIONS") {
    res.status(204).end();
    return;
  }

  if (req.method !== "GET" && req.method !== "HEAD") {
    res.status(405).json({ ok: false, error: "Method not allowed. Use GET." });
    return;
  }

  const probe = req.query.probe === "1" || req.query.probe === "true";
  const storage = getStorageBackend();

  if (!probe) {
    res.status(200).json({
      ok: true,
      storage,
      tursoConfigured: isUsingTurso(),
      upstashConfigured: isUsingUpstash(),
    });
    return;
  }

  const health = await checkStorageHealth();
  res.status(health.ok ? 200 : 503).json({
    ok: health.ok,
    storage: health.backend,
    tursoConfigured: isUsingTurso(),
    upstashConfigured: isUsingUpstash(),
    ...(health.error ? { error: health.error } : {}),
  });
}
