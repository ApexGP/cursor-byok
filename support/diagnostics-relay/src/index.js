import {
  expiresAt,
  objectKey,
  validateReportId,
  validateSha256,
  validateZip,
} from "./validate.js";

const SCHEMA_VERSION = "1";
const DEFAULT_MAX_BUNDLE_BYTES = 8 * 1024 * 1024;
const DEFAULT_RETENTION_DAYS = 30;
const MAX_METADATA_LENGTH = 64;

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    if (request.method === "POST" && url.pathname === "/v1/reports") {
      return upload(request, env);
    }
    if (request.method === "GET" && url.pathname.startsWith("/r/")) {
      return download(env, url.pathname.slice("/r/".length));
    }
    return json({ message: "not found" }, 404);
  },
};

async function upload(request, env) {
  const reportId = request.headers.get("x-report-id");
  const sha256 = request.headers.get("x-report-sha256");
  const schemaVersion = request.headers.get("x-schema-version");
  if (!validateReportId(reportId)) return json({ message: "invalid report id" }, 400);
  if (!validateSha256(sha256)) return json({ message: "invalid report sha256" }, 400);
  if (schemaVersion !== SCHEMA_VERSION) return json({ message: "unsupported schema" }, 400);
  if (
    request.headers.get("content-type")?.split(";")[0]?.trim().toLowerCase() !==
    "application/zip"
  ) {
    return json({ message: "content-type must be application/zip" }, 415);
  }

  const maxBytes = parsePositiveInt(env.MAX_BUNDLE_BYTES, DEFAULT_MAX_BUNDLE_BYTES);
  const rawContentLength = request.headers.get("content-length");
  const declared =
    rawContentLength !== null && rawContentLength.trim() !== ""
      ? Number(rawContentLength)
      : NaN;
  if (Number.isFinite(declared) && declared > maxBytes) {
    await request.body?.cancel();
    return json({ message: "bundle too large" }, 413);
  }
  const bytes = await readBoundedBody(request.body, maxBytes);
  if (bytes === null) return json({ message: "bundle too large" }, 413);
  if (!validateZip(bytes)) return json({ message: "body is not a zip" }, 415);
  if ((await sha256Hex(bytes)) !== sha256) return json({ message: "sha256 mismatch" }, 400);

  const key = objectKey(reportId);
  if (await env.DIAGNOSTICS_BUCKET.head(key)) {
    return json({ message: "report already exists" }, 409);
  }
  const written = await env.DIAGNOSTICS_BUCKET.put(key, bytes, {
    onlyIf: { etagDoesNotMatch: "*" },
    httpMetadata: { contentType: "application/zip" },
    customMetadata: {
      schemaVersion,
      appVersion: sanitizeMetadataValue(request.headers.get("x-app-version")),
      platform: sanitizeMetadataValue(request.headers.get("x-platform")),
    },
  });
  if (!written) {
    return json({ message: "report already exists" }, 409);
  }

  const retentionDays = parsePositiveInt(env.RETENTION_DAYS, DEFAULT_RETENTION_DAYS);
  const expires = expiresAt(new Date(), retentionDays);
  const base = (env.PUBLIC_BASE_URL?.trim() || new URL(request.url).origin).replace(
    /\/+$/,
    "",
  );
  return json({ id: reportId, url: `${base}/r/${reportId}`, expiresAt: expires.toISOString() }, 201);
}

async function download(env, reportId) {
  if (!validateReportId(reportId)) return json({ message: "invalid report id" }, 400);
  const object = await env.DIAGNOSTICS_BUCKET.get(objectKey(reportId));
  if (!object) return json({ message: "not found" }, 404);
  const headers = new Headers({
    "content-type": "application/zip",
    "content-disposition": `attachment; filename="${reportId}.zip"`,
    "cache-control": "private, max-age=0",
    "x-robots-tag": "noindex",
    "x-content-type-options": "nosniff",
  });
  return new Response(object.body, { status: 200, headers });
}

function parsePositiveInt(value, fallback) {
  if (typeof value !== "number" && typeof value !== "string") return fallback;
  if (typeof value === "string" && value.trim() === "") return fallback;
  const parsed = Number(value);
  if (!Number.isSafeInteger(parsed) || parsed <= 0) return fallback;
  return parsed;
}

function sanitizeMetadataValue(value) {
  if (typeof value !== "string") return "";
  return value
    .replace(/[\u0000-\u001f\u007f-\u009f]/g, "")
    .trim()
    .slice(0, MAX_METADATA_LENGTH);
}

async function readBoundedBody(body, maxBytes) {
  if (!body) return new Uint8Array(0);
  const reader = body.getReader();
  const chunks = [];
  let total = 0;
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      const chunk =
        value instanceof Uint8Array
          ? value
          : ArrayBuffer.isView(value)
            ? new Uint8Array(value.buffer, value.byteOffset, value.byteLength)
            : new Uint8Array(value);
      if (chunk.byteLength === 0) continue;
      if (total + chunk.byteLength > maxBytes) {
        await reader.cancel();
        return null;
      }
      chunks.push(chunk);
      total += chunk.byteLength;
    }
  } finally {
    reader.releaseLock();
  }
  const bytes = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    bytes.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return bytes;
}

async function sha256Hex(bytes) {
  const digest = await crypto.subtle.digest("SHA-256", bytes);
  return [...new Uint8Array(digest)]
    .map((byte) => byte.toString(16).padStart(2, "0"))
    .join("");
}

function json(value, status) {
  return new Response(JSON.stringify(value), {
    status,
    headers: { "content-type": "application/json", "cache-control": "no-store" },
  });
}
