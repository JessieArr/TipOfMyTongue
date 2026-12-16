// End-to-end check with the official MCP TypeScript client and a real tomt binary.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { copyFile, mkdtemp, readdir, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import test from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";

const binary = process.env.TOMT_BIN ? resolve(process.env.TOMT_BIN) : fileURLToPath(
  new URL(`../../target/release/tomt${process.platform === "win32" ? ".exe" : ""}`, import.meta.url),
);
const project = "00000002-0000-4000-8000-000000000000";
const multi = "00000003-0000-4000-8000-000000000000";
const flat = "00000004-0000-4000-8000-000000000000";
const sharedFact = "00000106-0000-4000-8000-000000000000";
const modelHome = process.env.TOMT_MODEL_HOME;
const token = () => randomBytes(32).toString("hex");
const fact = assertion => ({ kind: "fact", assertion, provenance: [{ kind: "person", name: "Smoke test" }] });

async function start(config, credentials) {
  const child = spawn(binary, ["serve", config], {
    env: { ...process.env, ...credentials }, stdio: ["ignore", "ignore", "pipe"],
  });
  const exited = once(child, "close");
  exited.catch(() => {});
  const lines = createInterface({ input: child.stderr });
  const diagnostics = [];
  let resolveOrigin;
  const listening = new Promise(resolve => { resolveOrigin = resolve; });
  lines.on("line", line => {
    diagnostics.push(line);
    const match = line.match(/listening on (http:\/\/127\.0\.0\.1:\d+)$/);
    if (match) resolveOrigin(match[1]);
  });
  const stop = async () => {
    child.kill();
    await exited;
  };
  try {
    const origin = await Promise.race([
      listening,
      exited.then(([code]) => { throw new Error(`tomt exited (${code}): ${diagnostics.join("\n")}`); }),
      delay(5000, null, { ref: false }).then(() => { throw new Error(`startup timeout: ${diagnostics.join("\n")}`); }),
    ]);
    return { origin, stop };
  } catch (error) {
    await stop().catch(() => {});
    throw error;
  }
}

async function connect(origin, bearer) {
  const client = new Client({ name: "tomt-smoke", version: "1.0.0" });
  await client.connect(new StreamableHTTPClientTransport(new URL("/mcp", origin), {
    requestInit: { headers: { Authorization: `Bearer ${bearer}` } },
  }));
  assert.equal(client.getServerVersion()?.name, "tomt");
  return client;
}

async function call(client, name, args = {}, error) {
  const result = await client.callTool({ name, arguments: args }, undefined, { timeout: 5000 });
  assert.equal(!!result.isError, !!error, JSON.stringify(result));
  assert.deepEqual(JSON.parse(result.content[0].text), result.structuredContent, "text fallback matches structured content");
  if (error) assert.equal(result.structuredContent.error.code, error);
  return result.structuredContent;
}

test("MCP on a clean installation: grants, compare-and-write, and index recovery", { timeout: 20000 }, async () => {
  const directory = await mkdtemp(join(tmpdir(), "tomt-mcp-smoke-"));
  const credentials = { TOMT_SMOKE_EDITOR: token(), TOMT_SMOKE_VIEWER: token() };
  const config = join(directory, "config.json");
  let daemon;
  let editor;
  let viewer;
  try {
    for (const name of ["project", "multi-project"]) {
      await copyFile(new URL(`../fixtures/${name}.jsonl`, import.meta.url), join(directory, `${name}.jsonl`));
    }
    await writeFile(join(directory, "flat.jsonl"), JSON.stringify({
      record: "source", version: 1, source_id: flat, source_type: "generic", identifier: "Flat",
    }) + "\n");
    await writeFile(config, JSON.stringify({
      state_dir: "state", listen: "127.0.0.1:0", auth: "bearer", auto_local_embeddings: false,
      sources: [{ source_id: project, path: "project.jsonl" }, { source_id: multi, path: "multi-project.jsonl" }, { source_id: flat, path: "flat.jsonl" }],
      clients: {
        editor: { read: [project, multi, flat], write: [project, flat], token_env: "TOMT_SMOKE_EDITOR" },
        viewer: { read: [project], token_env: "TOMT_SMOKE_VIEWER" },
      },
    }));
    daemon = await start(config, credentials);
    const mcp = new URL("/mcp", daemon.origin);
    const headers = { "Content-Type": "application/json", Accept: "application/json, text/event-stream" };
    const init = {
      jsonrpc: "2.0", id: 1, method: "initialize",
      params: { protocolVersion: "2025-11-25", capabilities: {}, clientInfo: { name: "guard-test", version: "1" } },
    };
    const post = (body, extra = {}) => fetch(mcp, { method: "POST", headers: { ...headers, ...extra }, body: JSON.stringify(body) });
    const editorAuth = { Authorization: `Bearer ${credentials.TOMT_SMOKE_EDITOR}` };
    assert.equal((await post(init)).status, 401);
    assert.equal((await post(init, { ...editorAuth, Origin: "https://example.org" })).status, 403);
    assert.equal((await post({ ...init, filler: "a".repeat(65 * 1024) }, editorAuth)).status, 413);

    const handshake = await post(init, editorAuth);
    assert.equal(handshake.status, 200);
    assert.equal(handshake.headers.has("mcp-session-id"), false);
    assert.match((await handshake.json()).result.instructions, /list_sources/);

    editor = await connect(daemon.origin, credentials.TOMT_SMOKE_EDITOR);
    viewer = await connect(daemon.origin, credentials.TOMT_SMOKE_VIEWER);
    const tools = (await editor.listTools()).tools;
    assert.deepEqual(tools.map(t => t.name).sort(), ["create_resource", "create_tag", "delete_resource", "delete_tag", "get_resource", "get_tag", "list_resources", "list_sources", "list_tags", "rename_tag", "search_memories", "update_resource"]);
    assert.match(tools.find(t => t.name === "create_resource").inputSchema.properties.source_id.description, /list_sources/);
    const { sources } = await call(editor, "list_sources");
    const destination = sources.find(s => s.metadata?.identifier === "Flat" && s.writable && s.available);
    assert.equal(destination?.source_id, flat);
    const source_id = destination.source_id;
    const refTag = { source_id, tag_name: "release" };
    const tagged = { source_id, snapshot: { ...fact("Tag smoke test"), tags: ["release"] } };
    await call(viewer, "list_tags", { source_id: flat }, "not_found");
    await call(viewer, "create_tag", refTag, "forbidden");
    await call(editor, "create_resource", tagged, "unknown_tag");
    await call(editor, "create_tag", refTag);
    assert.deepEqual(await call(editor, "get_tag", refTag), { tag_name: "release" });
    assert.deepEqual((await call(editor, "list_tags", { source_id: flat })).tags, [{ tag_name: "release" }]);
    const flatFact = await call(editor, "create_resource", tagged);
    await call(editor, "delete_tag", refTag, "tag_in_use");
    await call(editor, "rename_tag", { ...refTag, new_tag_name: "deployment" });
    const factRef = { source_id: flat, kind: "fact", resource_id: flatFact.resource_id };
    const renamed = await call(editor, "get_resource", factRef);
    assert.deepEqual(renamed.heads[0].change.tags, ["deployment"]);
    assert.equal(renamed.history, undefined);
    await call(editor, "delete_resource", { ...factRef, expected_heads: [renamed.heads[0].revision_id] });
    await call(editor, "delete_tag", { ...refTag, tag_name: "deployment" });
    assert(tools.find(t => t.name === "update_resource").inputSchema.required.includes("expected_heads"));
    assert.deepEqual((await call(viewer, "list_sources")).sources.map(s => s.source_id), [project]);
    const ports = await call(editor, "search_memories", { prompt: "port" });
    assert.deepEqual(new Set(ports.groups.map(g => g.matched.source_id)), new Set([project, multi]));

    const apiSearch = await fetch(new URL("/api/v1/retrieve", daemon.origin), {
      method: "POST", headers: { ...headers, ...editorAuth }, body: JSON.stringify({ prompt: "offline help" }),
    });
    const apiResult = await apiSearch.json();
    assert.equal(apiSearch.status, 200);
    assert.equal(apiResult.groups.length, 1);
    const invalidSearch = await fetch(new URL("/api/v1/retrieve", daemon.origin), {
      method: "POST", headers: { ...headers, ...editorAuth }, body: JSON.stringify({ prompt: "" }),
    });
    assert.equal(invalidSearch.status, 400);
    const historyUrl = new URL("/api/v1/query-history", daemon.origin);
    assert.equal((await fetch(historyUrl)).status, 401);
    const history = await (await fetch(historyUrl, { headers: editorAuth })).json();
    assert.deepEqual(history.map(({ prompt, source, result_count }) => ({ prompt, source, result_count })), [
      { prompt: "offline help", source: "api", result_count: 1 },
      { prompt: "port", source: "mcp", result_count: ports.groups.length },
    ]);
    assert.deepEqual(await (await fetch(historyUrl, {
      headers: { Authorization: `Bearer ${credentials.TOMT_SMOKE_VIEWER}` },
    })).json(), []);


    await call(viewer, "create_resource", { source_id: project, snapshot: fact("Forbidden") }, "forbidden");
    await call(editor, "create_resource", { source_id: multi, snapshot: fact("Read-only source") }, "forbidden");
    const made = await call(editor, "create_resource", { source_id: project, snapshot: fact("MCP validation uses marker smoke9337") });
    const ref = { source_id: project, resource_id: made.resource_id };
    await call(editor, "update_resource", { ...ref, snapshot: fact("Missing revision") }, "revision_required");
    const edit = { ...ref, expected_heads: [made.revision_id], snapshot: fact("MCP validation updated marker smoke9337") };
    const updated = await call(editor, "update_resource", edit);
    const stale = await call(editor, "update_resource", edit, "stale_revision");
    const rest = await fetch(new URL(`/api/v1/sources/${project}/facts/${made.resource_id}`, daemon.origin), {
      method: "PUT", headers: { ...headers, ...editorAuth },
      body: JSON.stringify({ expected_heads: edit.expected_heads, snapshot: edit.snapshot }),
    });
    assert.equal(rest.status, 409);
    assert.deepEqual(await rest.json(), stale, "MCP and REST have identical stale-revision behavior");
    await call(viewer, "list_resources", { source_id: multi, kind: "fact" }, "not_found");
    await call(editor, "create_resource", { source_id: project, snapshot: { kind: "conflict", members: [
      { source_id: project, fact_id: made.resource_id }, { source_id: multi, fact_id: sharedFact },
    ], status: "open", reason: "Verify limited conflict membership" } }).then(async receipt => {
      const link = { source_id: project, resource_id: receipt.resource_id };
      const viewed = await call(viewer, "get_resource", { ...link, kind: "conflict" });
      assert(!JSON.stringify(viewed).includes(multi));
      const resolved = await call(editor, "update_resource", { ...link, expected_heads: [receipt.revision_id],
        snapshot: { kind: "conflict", reason: "Reviewed", status: "resolved", resolution: "Both were test records" } });
      await call(editor, "delete_resource", { ...link, kind: "conflict", expected_heads: [resolved.revision_id] });
      assert(!(await call(editor, "list_resources", { source_id: project, kind: "conflict" })).resources.some(r => r.resource_id === receipt.resource_id));
    });

    await editor.close();
    await viewer.close();
    await daemon.stop();
    const state = join(directory, "state");
    const indexes = (await readdir(state)).filter(name => name.startsWith("index-"));
    assert.equal(indexes.length, 3);
    for (const name of indexes) await rm(join(state, name));
    daemon = await start(config, credentials);
    editor = await connect(daemon.origin, credentials.TOMT_SMOKE_EDITOR);
    assert.deepEqual(await (await fetch(new URL("/api/v1/query-history", daemon.origin), { headers: editorAuth })).json(), []);
    const recovered = await call(editor, "search_memories", { prompt: "smoke9337" });
    assert.equal(recovered.facts[0].versions[0].revision_id, updated.revision_id);
    await call(editor, "delete_resource", { ...ref, kind: "fact", expected_heads: [updated.revision_id] });
    assert.deepEqual((await call(editor, "search_memories", { prompt: "smoke9337" })).groups, []);
    await call(editor, "get_resource", { ...ref, kind: "fact" }, "not_found");
  } finally {
    await editor?.close();
    await viewer?.close();
    await daemon?.stop();
    await rm(directory, { recursive: true, force: true });
  }
});

test("installed CPU models are discovered, served, and used without Ollama", { skip: !modelHome, timeout: 30000 }, async () => {
  const directory = await mkdtemp(join(tmpdir(), "tomt-local-models-"));
  let daemon;
  try {
    const bytes = await readFile(new URL("../fixtures/project.jsonl", import.meta.url), "utf8");
    await writeFile(join(directory, "memory.jsonl"), bytes.replace("The application uses port 8080.", "The most delicious apples are Gala apples"));
    const config = join(directory, "config.json");
    const env = { HOME: resolve(modelHome), USERPROFILE: resolve(modelHome) };
    for (const model of ["bge-small-en-v1.5", "potion-base-8m"]) {
      await writeFile(config, JSON.stringify({
        state_dir: "state", listen: "127.0.0.1:0", poll_ms: 100,
        sources: [{ source_id: project, path: "memory.jsonl" }],
        ...(model === "potion-base-8m" ? { local_embedding_model: model, embedding_cache_dir: "cache" } : {}),
      }));
      daemon = await start(config, env);
      const url = new URL("/api/v1/models", daemon.origin);
      const { provider, active_model, can_manage, models } = await (await fetch(url)).json();
      assert.equal(provider, "local");
      assert.equal(active_model, model);
      assert.equal(can_manage, true);
      assert(models.every(item => item.installed));
      let result;
      for (let tries = 0; tries < 40; tries++) {
        const response = await fetch(new URL("/api/v1/retrieve", daemon.origin), {
          method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ prompt: "best type of apples" }),
        });
        assert.equal(response.status, 200);
        result = await response.json();
        if (result.ranking === "hybrid") break;
        await delay(100);
      }
      assert.equal(result.ranking, "hybrid");
      assert(result.facts.some(fact => fact.versions.some(version => version.assertion.includes("Gala apples"))));
      if (model === "potion-base-8m") {
        const installed = await fetch(url, {
          method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ model }),
        });
        assert.equal(installed.status, 204);
        const download = await fetch(new URL(`/api/v1/models/${model}/download`, daemon.origin));
        assert.equal(download.status, 200);
        assert.equal(download.headers.get("Content-Disposition"), `attachment; filename="${model}.tomtmodel"`);
        const bundle = await readFile(join(env.HOME, ".tomt", `${model}.tomtmodel`));
        assert(Buffer.from(await download.arrayBuffer()).equals(bundle));
      }
      await daemon.stop();
      daemon = undefined;
    }
    assert((await readdir(directory)).includes("memory.jsonl.tomt-vectors.sqlite3"));
    assert.deepEqual(await readdir(join(directory, "cache")), [`index-${project}.tomt-vectors.sqlite3`]);
  } finally {
    await daemon?.stop();
    await rm(directory, { recursive: true, force: true });
  }
});
