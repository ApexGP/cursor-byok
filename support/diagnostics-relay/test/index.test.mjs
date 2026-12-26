import assert from "node:assert/strict";
import { test } from "node:test";
import worker from "../src/index.js";

const BASE_URL = "https://relay.example";
const REPORT_ID = "r-20261226-0123456789abcdef0123456789abcdef";
const OTHER_REPORT_ID = "r-20261226-fedcba9876543210fedcba9876543210";

function makeZipBytes(payload = "diagnostics-payload") {
  const tail = new TextEncoder().encode(payload);
  const bytes = new Uint8Array(4 + tail.length);
  bytes.set([0x50, 0x4b, 0x03, 0x04], 0);
  bytes.set(tail, 4);
  return bytes;
}

async function sha256Hex(bytes) {
  const digest = await crypto.subtle.digest("SHA-256", bytes);
  return [...new Uint8Array(digest)]
    .map((byte) => byte.toString(16).padStart(2, "0"))
    .join("");
}

function createMockBucket({ onBeforePut } = {}) {
  const objects = new Map();
  const putCalls = [];
  let headCalls = 0;

  return {
    objects,
    putCalls,
    get headCalls() {
      return headCalls;
    },
    async head(key) {
      headCalls += 1;
      const entry = objects.get(key);
      if (!entry) return null;
      return {
        key,
        etag: entry.etag,
        httpMetadata: entry.httpMetadata,
        customMetadata: entry.customMetadata,
      };
    },
    async put(key, value, options = {}) {
      putCalls.push({ key, options });
      if (onBeforePut) {
        await onBeforePut({ key, value, options, objects });
      }
      if (options.onlyIf?.etagDoesNotMatch === "*" && objects.has(key)) {
        return null;
      }
      const bytes = value instanceof Uint8Array ? new Uint8Array(value) : new Uint8Array(value);
      const entry = {
        key,
        bytes,
        etag: `etag-${objects.size + 1}`,
        httpMetadata: options.httpMetadata ?? {},
        customMetadata: options.customMetadata ?? {},
      };
      objects.set(key, entry);
      return {
        key,
        etag: entry.etag,
        httpMetadata: entry.httpMetadata,
        customMetadata: entry.customMetadata,
      };
    },
    async get(key) {
      const entry = objects.get(key);
      if (!entry) return null;
      const copy = new Uint8Array(entry.bytes);
      return {
        key,
        etag: entry.etag,
        httpMetadata: entry.httpMetadata,
        customMetadata: entry.customMetadata,
        body: new ReadableStream({
          start(controller) {
            controller.enqueue(copy);
            controller.close();
          },
        }),
      };
    },
  };
}

function makeEnv(bucket, overrides = {}) {
  return {
    DIAGNOSTICS_BUCKET: bucket,
    MAX_BUNDLE_BYTES: String(8 * 1024 * 1024),
    RETENTION_DAYS: "30",
    ...overrides,
  };
}

async function makeUploadRequest({
  reportId = REPORT_ID,
  body = makeZipBytes(),
  sha256,
  schemaVersion = "1",
  contentType = "application/zip",
  headers = {},
} = {}) {
  const computedSha =
    sha256 ?? (body instanceof Uint8Array ? await sha256Hex(body) : "a".repeat(64));
  const requestHeaders = new Headers();
  if (reportId !== null) requestHeaders.set("x-report-id", reportId);
  if (computedSha !== null) requestHeaders.set("x-report-sha256", computedSha);
  if (schemaVersion !== null) requestHeaders.set("x-schema-version", schemaVersion);
  if (contentType !== null) requestHeaders.set("content-type", contentType);
  for (const [key, value] of Object.entries(headers)) {
    requestHeaders.set(key, value);
  }
  const init = { method: "POST", headers: requestHeaders };
  if (body !== null) {
    init.body = body;
    if (body instanceof ReadableStream) {
      init.duplex = "half";
    }
  }
  return new Request(`${BASE_URL}/v1/reports`, init);
}

test("uploads a valid zip bundle, returns 201, and enforces R2 onlyIf", async () => {
  const bucket = createMockBucket();
  const payload = makeZipBytes("hello-world");
  const request = await makeUploadRequest({
    body: payload,
    headers: {
      "x-app-version": "1.2.3",
      "x-platform": "darwin-aarch64",
    },
  });
  const env = makeEnv(bucket, { PUBLIC_BASE_URL: "https://diag.example///" });

  const before = Date.now();
  const response = await worker.fetch(request, env);
  const after = Date.now();

  assert.equal(response.status, 201);
  assert.equal(response.headers.get("cache-control"), "no-store");
  const body = await response.json();
  assert.equal(body.id, REPORT_ID);
  assert.equal(body.url, `https://diag.example/r/${REPORT_ID}`);

  const expiryMs = Date.parse(body.expiresAt);
  const thirtyDaysMs = 30 * 24 * 60 * 60 * 1000;
  assert.ok(expiryMs >= before + thirtyDaysMs - 1000);
  assert.ok(expiryMs <= after + thirtyDaysMs + 1000);

  assert.equal(bucket.putCalls.length, 1);
  assert.deepEqual(bucket.putCalls[0].options.onlyIf, { etagDoesNotMatch: "*" });
  assert.deepEqual(bucket.putCalls[0].options.httpMetadata, {
    contentType: "application/zip",
  });
  assert.deepEqual(bucket.putCalls[0].options.customMetadata, {
    schemaVersion: "1",
    appVersion: "1.2.3",
    platform: "darwin-aarch64",
  });

  const stored = bucket.objects.get(`reports/${REPORT_ID}.zip`);
  assert.deepEqual(stored.bytes, payload);
});

test("accepts normalized application/zip content-type with parameters and uppercase", async () => {
  const bucket = createMockBucket();
  const payload = makeZipBytes("case-insensitive");
  const request = await makeUploadRequest({
    body: payload,
    contentType: " Application/ZIP ; charset=binary ",
  });

  const response = await worker.fetch(request, makeEnv(bucket));
  assert.equal(response.status, 201);
  const body = await response.json();
  assert.equal(body.url, `${BASE_URL}/r/${REPORT_ID}`);
});

test("cancels chunked streaming uploads early with 413 when exceeding MAX_BUNDLE_BYTES without Content-Length", async () => {
  const bucket = createMockBucket();
  const totalChunks = 20;
  let pulled = 0;
  let cancelled = false;
  const stream = new ReadableStream({
    pull(controller) {
      if (pulled < totalChunks) {
        const chunk = new Uint8Array(6);
        if (pulled === 0) chunk.set([0x50, 0x4b, 0x03, 0x04], 0);
        controller.enqueue(chunk);
        pulled += 1;
      } else {
        controller.close();
      }
    },
    cancel() {
      cancelled = true;
    },
  });

  const request = await makeUploadRequest({ body: stream });
  assert.equal(request.headers.get("content-length"), null);

  const response = await worker.fetch(
    request,
    makeEnv(bucket, { MAX_BUNDLE_BYTES: "16" }),
  );
  assert.equal(response.status, 413);
  assert.deepEqual(await response.json(), { message: "bundle too large" });
  assert.equal(cancelled, true);
  // 3 chunks cross the 16-byte cap (18 bytes); default HWM=1 may prefetch at most 1 extra chunk.
  assert.ok(pulled >= 3 && pulled <= 4, `expected early abort after 3-4 pulls, got ${pulled}`);
  assert.equal(bucket.putCalls.length, 0);
});

test("allows streaming upload at exact MAX_BUNDLE_BYTES boundary and rejects declared Content-Length over limit", async () => {
  const bucket = createMockBucket();
  const exactBytes = makeZipBytes("12345678"); // 12 bytes total
  const exactStream = new ReadableStream({
    start(controller) {
      controller.enqueue(exactBytes.subarray(0, 6));
      controller.enqueue(exactBytes.subarray(6));
      controller.close();
    },
  });

  const exactReq = await makeUploadRequest({
    body: exactStream,
    sha256: await sha256Hex(exactBytes),
  });
  const exactRes = await worker.fetch(
    exactReq,
    makeEnv(bucket, { MAX_BUNDLE_BYTES: String(exactBytes.byteLength) }),
  );
  assert.equal(exactRes.status, 201);

  let declaredCancelled = false;
  const largeStream = new ReadableStream({
    pull() {
      assert.fail("should not pull body when declared Content-Length exceeds limit");
    },
    cancel() {
      declaredCancelled = true;
    },
  });
  const declaredReq = await makeUploadRequest({
    reportId: OTHER_REPORT_ID,
    body: largeStream,
    headers: { "content-length": "1024" },
  });
  const declaredRes = await worker.fetch(
    declaredReq,
    makeEnv(bucket, { MAX_BUNDLE_BYTES: "16" }),
  );
  assert.equal(declaredRes.status, 413);
  assert.equal(declaredCancelled, true);
});

test("rejects duplicate uploads with 409 on both head hit and conditional put TOCTOU race", async () => {
  const bucket = createMockBucket();
  const payload = makeZipBytes("first-upload");
  const env = makeEnv(bucket);

  const first = await worker.fetch(await makeUploadRequest({ body: payload }), env);
  assert.equal(first.status, 201);

  const duplicate = await worker.fetch(await makeUploadRequest({ body: payload }), env);
  assert.equal(duplicate.status, 409);
  assert.deepEqual(await duplicate.json(), { message: "report already exists" });
  assert.equal(bucket.putCalls.length, 1);

  // Simulate TOCTOU: head returns null, then concurrent writer inserts key right before put.
  const winnerPayload = makeZipBytes("concurrent-winner");
  const raceBucket = createMockBucket({
    onBeforePut({ key, objects }) {
      objects.set(key, {
        key,
        bytes: winnerPayload,
        etag: "etag-winner",
        httpMetadata: { contentType: "application/zip" },
        customMetadata: { schemaVersion: "1", appVersion: "winner", platform: "linux" },
      });
    },
  });
  const raceRes = await worker.fetch(
    await makeUploadRequest({ body: makeZipBytes("losing-writer") }),
    makeEnv(raceBucket),
  );
  assert.equal(raceRes.status, 409);
  assert.deepEqual(await raceRes.json(), { message: "report already exists" });
  assert.equal(raceBucket.headCalls, 1);
  assert.equal(raceBucket.putCalls.length, 1);
  assert.deepEqual(raceBucket.putCalls[0].options.onlyIf, { etagDoesNotMatch: "*" });
  assert.deepEqual(
    raceBucket.objects.get(`reports/${REPORT_ID}.zip`).bytes,
    winnerPayload,
  );
});

test("returns 400 on sha256 mismatch and invalid headers, and 415 on non-zip or null body", async () => {
  const bucket = createMockBucket();
  const env = makeEnv(bucket);

  const mismatchReq = await makeUploadRequest({
    body: makeZipBytes("actual"),
    sha256: "0".repeat(64),
  });
  const mismatchRes = await worker.fetch(mismatchReq, env);
  assert.equal(mismatchRes.status, 400);
  assert.deepEqual(await mismatchRes.json(), { message: "sha256 mismatch" });

  const badIdRes = await worker.fetch(
    await makeUploadRequest({ reportId: "bad-id" }),
    env,
  );
  assert.equal(badIdRes.status, 400);

  const badShaRes = await worker.fetch(
    await makeUploadRequest({ sha256: "NOTHEX" }),
    env,
  );
  assert.equal(badShaRes.status, 400);

  const badSchemaRes = await worker.fetch(
    await makeUploadRequest({ schemaVersion: "2" }),
    env,
  );
  assert.equal(badSchemaRes.status, 400);

  const wrongMimeRes = await worker.fetch(
    await makeUploadRequest({ contentType: "application/octet-stream" }),
    env,
  );
  assert.equal(wrongMimeRes.status, 415);
  assert.deepEqual(await wrongMimeRes.json(), {
    message: "content-type must be application/zip",
  });

  const missingMimeRes = await worker.fetch(
    await makeUploadRequest({ contentType: null }),
    env,
  );
  assert.equal(missingMimeRes.status, 415);

  const notZipBytes = new TextEncoder().encode("plain text not a zip");
  const notZipRes = await worker.fetch(
    await makeUploadRequest({
      body: notZipBytes,
      sha256: await sha256Hex(notZipBytes),
    }),
    env,
  );
  assert.equal(notZipRes.status, 415);
  assert.deepEqual(await notZipRes.json(), { message: "body is not a zip" });

  const nullBodyReq = await makeUploadRequest({ body: null });
  assert.equal(nullBodyReq.body, null);
  const nullBodyRes = await worker.fetch(nullBodyReq, env);
  assert.equal(nullBodyRes.status, 415);
  assert.deepEqual(await nullBodyRes.json(), { message: "body is not a zip" });
});

test("falls back to safe defaults when MAX_BUNDLE_BYTES or RETENTION_DAYS env vars are invalid", async () => {
  const invalidValues = ["", "   ", "abc", "NaN", "Infinity", "0", "-7", "1.5", undefined, null];

  for (const invalid of invalidValues) {
    const bucket = createMockBucket();
    const payload = makeZipBytes(`fallback-${String(invalid)}`);
    const before = Date.now();
    const response = await worker.fetch(
      await makeUploadRequest({ body: payload }),
      makeEnv(bucket, {
        MAX_BUNDLE_BYTES: invalid,
        RETENTION_DAYS: invalid,
      }),
    );
    const after = Date.now();
    assert.equal(response.status, 201, `expected 201 for invalid env value ${String(invalid)}`);
    const body = await response.json();
    const expiryMs = Date.parse(body.expiresAt);
    const defaultRetentionMs = 30 * 24 * 60 * 60 * 1000;
    assert.ok(expiryMs >= before + defaultRetentionMs - 1000);
    assert.ok(expiryMs <= after + defaultRetentionMs + 1000);
  }
});

test("strips control characters and truncates x-app-version and x-platform metadata to <=64 chars", async () => {
  const bucket = createMockBucket();
  const payload = makeZipBytes("meta-test");
  const digest = await sha256Hex(payload);

  // Use a lightweight Request-shaped object so we can exercise NUL/CR/LF/C0/DEL/C1 chars
  // that WHATWG Headers rejects at construction time in Node.
  const rawHeaders = new Map([
    ["x-report-id", REPORT_ID],
    ["x-report-sha256", digest],
    ["x-schema-version", "1"],
    ["content-type", "application/zip"],
    ["x-app-version", `\x00\x07\r\n1.2.3\t\x1b[31m\x7f\u0085-${"v".repeat(80)}`],
    ["x-platform", `  \x01\x1fmacOS\r\n-${"p".repeat(80)}  `],
  ]);
  const syntheticRequest = {
    url: `${BASE_URL}/v1/reports`,
    method: "POST",
    headers: {
      get(name) {
        return rawHeaders.get(name.toLowerCase()) ?? null;
      },
    },
    body: new ReadableStream({
      start(controller) {
        controller.enqueue(payload);
        controller.close();
      },
    }),
  };

  const response = await worker.fetch(syntheticRequest, makeEnv(bucket));
  assert.equal(response.status, 201);

  const meta = bucket.objects.get(`reports/${REPORT_ID}.zip`).customMetadata;
  assert.equal(meta.appVersion.length, 64);
  assert.equal(meta.platform.length, 64);
  assert.equal(/[\u0000-\u001f\u007f-\u009f]/.test(meta.appVersion), false);
  assert.equal(/[\u0000-\u001f\u007f-\u009f]/.test(meta.platform), false);
  assert.equal(meta.appVersion, `1.2.3[31m-${"v".repeat(80)}`.slice(0, 64));
  assert.equal(meta.platform, `macOS-${"p".repeat(80)}`.slice(0, 64));

  // Missing optional metadata headers default to empty string.
  const secondRes = await worker.fetch(
    await makeUploadRequest({ reportId: OTHER_REPORT_ID, body: payload }),
    makeEnv(bucket),
  );
  assert.equal(secondRes.status, 201);
  const secondMeta = bucket.objects.get(`reports/${OTHER_REPORT_ID}.zip`).customMetadata;
  assert.equal(secondMeta.appVersion, "");
  assert.equal(secondMeta.platform, "");
});

test("downloads stored reports with nosniff header and handles 404, 400, and unknown routes", async () => {
  const bucket = createMockBucket();
  const env = makeEnv(bucket);
  const payload = makeZipBytes("downloadable-bundle");

  const uploadRes = await worker.fetch(await makeUploadRequest({ body: payload }), env);
  assert.equal(uploadRes.status, 201);

  const downloadRes = await worker.fetch(
    new Request(`${BASE_URL}/r/${REPORT_ID}`, { method: "GET" }),
    env,
  );
  assert.equal(downloadRes.status, 200);
  assert.equal(downloadRes.headers.get("content-type"), "application/zip");
  assert.equal(
    downloadRes.headers.get("content-disposition"),
    `attachment; filename="${REPORT_ID}.zip"`,
  );
  assert.equal(downloadRes.headers.get("cache-control"), "private, max-age=0");
  assert.equal(downloadRes.headers.get("x-robots-tag"), "noindex");
  assert.equal(downloadRes.headers.get("x-content-type-options"), "nosniff");
  assert.deepEqual(new Uint8Array(await downloadRes.arrayBuffer()), payload);

  const missingRes = await worker.fetch(
    new Request(`${BASE_URL}/r/${OTHER_REPORT_ID}`, { method: "GET" }),
    env,
  );
  assert.equal(missingRes.status, 404);
  assert.deepEqual(await missingRes.json(), { message: "not found" });

  const invalidIdRes = await worker.fetch(
    new Request(`${BASE_URL}/r/not-valid`, { method: "GET" }),
    env,
  );
  assert.equal(invalidIdRes.status, 400);
  assert.deepEqual(await invalidIdRes.json(), { message: "invalid report id" });

  const unknownRouteRes = await worker.fetch(
    new Request(`${BASE_URL}/v1/reports`, { method: "GET" }),
    env,
  );
  assert.equal(unknownRouteRes.status, 404);
});
