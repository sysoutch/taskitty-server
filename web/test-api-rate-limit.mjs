import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import ts from "typescript";

const source = await readFile(new URL("./src/api.ts", import.meta.url), "utf8");
const js = ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 },
}).outputText;
const { ServiceApi, RateLimitError } = await import(`data:text/javascript,${encodeURIComponent(js)}`);
const api = new ServiceApi(() => null);
const originalFetch = globalThis.fetch;

try {
  globalThis.fetch = async () => new Response("Too Many Requests", { status: 429 });
  await assert.rejects(api.request("/v1/auth/login"), (error) =>
    error instanceof RateLimitError && error.retryAfterSeconds === 60);

  globalThis.fetch = async () => new Response('{"error":"slow down"}', {
    status: 429, headers: { "Retry-After": "9" },
  });
  await assert.rejects(api.request("/v1/auth/login"), (error) =>
    error instanceof RateLimitError && error.retryAfterSeconds === 9);

  globalThis.fetch = async () => new Response("gateway unavailable", { status: 502 });
  await assert.rejects(api.request("/v1/auth/login"), /Request failed \(502\)/);

  globalThis.fetch = async () => new Response('{"ok":true}', { status: 200 });
  assert.deepEqual(await api.request("/health"), { ok: true });
  console.log("PASS: proxy/plain-text 429, app/JSON 429, non-JSON error, and JSON success");
} finally {
  globalThis.fetch = originalFetch;
}
