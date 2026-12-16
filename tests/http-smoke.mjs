// Run after `cargo build --locked`: node --test tests/http-smoke.mjs
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import test from "node:test";
import { randomBytes } from "node:crypto";

const binary = fileURLToPath(new URL(`../target/debug/tomt${process.platform === "win32" ? ".exe" : ""}`, import.meta.url));
const fixture = (name) => fileURLToPath(new URL(`./fixtures/${name}.jsonl`, import.meta.url));
const project = "00000002-0000-4000-8000-000000000000";
const multi = "00000003-0000-4000-8000-000000000000";
const generic = "00000004-0000-4000-8000-000000000000";

for (const bearer of [false, true]) {
  test(`HTTP retrieval works against the real daemon (${bearer ? "bearer" : "no auth"})`, () => smoke(bearer));
}

async function smoke(bearer) {
  const directory = await mkdtemp(join(tmpdir(), "tomt-http-smoke-"));
  let child;
  let exited;
  try {
    const token = bearer ? randomBytes(32).toString("hex") : undefined;
    const config = join(directory, "config.json");
    await writeFile(config, JSON.stringify({
      state_dir: "state", listen: "127.0.0.1:0", auto_local_embeddings: false,
      sources: [[project, "project"], [multi, "multi-project"], [generic, "generic"]].map(([source_id, name]) => ({ source_id, path: fixture(name) })),
      clients: { reader: { read: [project, multi], token_env: bearer ? "TOMT_HTTP_SMOKE_TOKEN" : undefined } },
    }));
    const env = bearer ? { ...process.env, TOMT_HTTP_SMOKE_TOKEN: token } : process.env;
    child = spawn(binary, ["serve", config], { env, stdio: ["ignore", "ignore", "pipe"] });
    // Attach immediately so cleanup can await an exit even if a startup check fails.
    exited = once(child, "close");
    exited.catch(() => {});
    const lines = createInterface({ input: child.stderr });
    const listen = (async () => {
      const diagnostics = [];
      for await (const line of lines) {
        const bound = line.match(/listening on (http:\/\/127\.0\.0\.1:\d+)$/);
        if (bound) return bound[1];
        diagnostics.push(line);
      }
      throw new Error(`daemon did not start: ${diagnostics.join("\n")}`);
    })();
    let timer;
    const timeout = new Promise((_, reject) => { timer = setTimeout(() => reject(new Error("daemon startup timed out")), 5000); });
    const origin = await Promise.race([listen, timeout]).finally(() => clearTimeout(timer));
    const filters = { sources: [project] };
    const retrieve = (fact_budget, bearerToken = token) => fetch(new URL("/api/v1/retrieve", origin), {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        ...(bearerToken ? { Authorization: `Bearer ${bearerToken}` } : {}),
      },
      body: JSON.stringify({ prompt: "8080", filters, fact_budget }),
      signal: AbortSignal.timeout(5000),
    });
    if (bearer) assert.equal((await retrieve(8, null)).status, 401);
    const response = await retrieve(8);
    assert.equal(response.status, 200);
    const result = await response.json();
    assert.equal(result.groups.length, 1);
    assert.equal(result.facts.length, 2);
    assert.equal(result.facts[1].fact.source_id, multi);
    assert.equal(result.conflicts.length, 1);
    assert.equal(result.facts[0].versions[0].provenance[0].kind, "code");
    assert.ok(!JSON.stringify(result).includes(generic));
    const limited = await retrieve(1);
    assert.equal(limited.status, 200);
    const deferred = await limited.json();
    assert.equal(deferred.groups.length, 0);
    assert.equal(deferred.deferred.length, 1);
  } finally {
    if (child) child.kill();
    await exited?.catch(() => {});
    await rm(directory, { recursive: true, force: true });
  }
}
