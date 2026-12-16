"use strict";

const $ = (id) => document.getElementById(id);
const node = (tag, text, cls) => {
  const element = document.createElement(tag);
  if (text != null) element.textContent = text;
  if (cls) element.className = cls;
  return element;
};
const warning = (text) => node("p", text, "warning");
const field = (title, input) => { const label = node("label", title); label.append(input); return label; };
const option = (title, value) => new Option(title, value);
const refKey = (fact) => `${fact.source_id}/${fact.fact_id}`;
const collection = (kind) => kind === "fact" ? "facts" : "conflicts";
const pathFor = (source, kind, id) => `/sources/${encodeURIComponent(source)}/${collection(kind)}${id ? `/${encodeURIComponent(id)}` : ""}`;
let session;
let sources = [];
let browseRequest = 0;
let detailRequest = 0;
let searchRequest = 0;

function notify(message) { $("notice").textContent = message; }
function report(error) { if (error.name !== "AbortError") notify(error.message); }
function action(label, perform) {
  const button = node("button", label);
  button.type = "button";
  button.addEventListener("click", () => Promise.resolve().then(perform).catch(report));
  return button;
}
function submit(form, perform, onError = report) {
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    const button = form.querySelector('button[type="submit"], button:not([type])');
    if (button?.disabled) return;
    if (button) button.disabled = true;
    notify("");
    try { await perform(); } catch (error) { onError(error); } finally { if (button) button.disabled = false; }
  });
}
async function api(path, method = "GET", payload, asBlob = false) {
  const current = session;
  if (!current) throw new Error("Not connected to the local daemon.");
  const headers = {};
  if (current.token) headers.Authorization = `Bearer ${current.token}`;
  if (payload !== undefined) headers["Content-Type"] = "application/json";
  const response = await fetch(`/api/v1${path}`, {
    method, headers, body: payload === undefined ? undefined : JSON.stringify(payload),
    signal: current.abort.signal, credentials: "omit", redirect: "error", cache: "no-store",
  });
  const data = response.status === 204 ? null
    : asBlob && response.ok ? await response.blob() : await response.json();
  if (current !== session) throw new DOMException("Disconnected", "AbortError");
  if (!response.ok) {
    const error = new Error(data.error?.message ?? `Request failed (${response.status})`);
    error.status = response.status;
    error.code = data.error?.code;
    error.committed = data.error?.committed;
    throw error;
  }
  return data;
}
function sourceName(id) { return sources.find((source) => source.source_id === id)?.metadata?.identifier ?? id; }
function access(id) { return sources.find((source) => source.source_id === id); }
function writableSources() { return sources.filter((source) => source.writable && source.available); }
function closeFactComposer(restoreFocus = false) {
  const composer = $("fact-composer");
  composer.replaceChildren();
  composer.hidden = true;
  $("add-fact").setAttribute("aria-expanded", "false");
  if (restoreFocus) $("add-fact").focus();
}
function fillSelect(select, options) {
  const previous = select.value;
  select.replaceChildren(...options);
  if ([...select.options].some((item) => item.value === previous)) select.value = previous;
}
async function refreshSources() {
  sources = await api("/sources");
  $("sources").replaceChildren(...sources.map((source) =>
    node("li", `${sourceName(source.source_id)} — ${source.available ? "ready" : "unavailable (check the file and daemon logs)"}; ${source.readable ? "read" : ""}${source.readable && source.writable ? "/" : ""}${source.writable ? "write" : ""}`)));
  fillSelect($("search-source"), [option("All readable sources", ""), ...sources.filter((item) => item.readable).map((item) => option(sourceName(item.source_id), item.source_id))]);
  fillSelect($("browse-source"), sources.map((item) => option(sourceName(item.source_id), item.source_id)));
  const canAdd = writableSources().length > 0;
  $("add-fact").disabled = !canAdd;
  $("add-fact-help").hidden = canAdd;
  $("add-fact-help").textContent = !canAdd
    ? sources.some((source) => source.writable)
      ? "Your writable sources are unavailable. Check the source files, then refresh."
      : "Adding facts requires a source with write access."
    : "";
}
function disconnect() {
  session?.abort.abort();
  session = undefined;
  sources = [];
  closeFactComposer();
  for (const id of ["results", "sources", "facts", "conflicts", "detail", "editor", "search-source", "browse-source"]) $(id).replaceChildren();
  $("query-history").replaceChildren();
  $("query-history").hidden = true;
  $("query-history-status").textContent = "";
  $("model-settings").open = false;
  $("model-status").textContent = "";
  $("models").replaceChildren();
  $("search").reset();
  $("include-deleted").checked = false;
  $("conflict-filter").value = "open";
  $("token").value = "";
  $("workspace").hidden = true;
  $("login").hidden = true;
  notify("");
}
async function connect(token = "") {
  const current = { token, abort: new AbortController() };
  session = current;
  try {
    await refreshSources();
    $("workspace").hidden = false;
    $("logout").hidden = !token;
    $("login").hidden = true;
    browse().catch(report);
  } catch (error) {
    if (session === current) {
      disconnect();
      $("login").hidden = !token && error.status !== 401;
    }
    if (token || error.status !== 401) throw error;
  }
}
submit($("login"), async () => {
  const token = $("token").value.trim();
  $("token").value = "";
  await connect(token);
});
$("logout").addEventListener("click", () => {
  disconnect();
  $("login").hidden = false;
});
$("refresh").addEventListener("click", async () => {
  try { await refreshSources(); await browse(); } catch (error) { report(error); }
});
$("add-fact").addEventListener("click", () => {
  if (!$("fact-composer").hidden) {
    $("fact-composer").querySelector("textarea").focus();
    return;
  }
  const writable = writableSources();
  const source = writable.find((item) => item.source_id === $("browse-source").value) ?? writable[0];
  if (source) edit(source.source_id, "fact");
});

function provenance(entries) {
  const list = node("ul");
  for (const entry of entries) {
    const value = entry.kind === "code" ? [entry.repository, entry.path, entry.commit, entry.class, entry.method].filter(Boolean).join(" · ") : entry.name ?? entry.url;
    list.append(node("li", `${entry.kind}: ${value}`));
  }
  return list;
}
function factText(container, value) {
  container.append(node("p", value.assertion, "assertion"), node("p", `Tags: ${value.tags?.join(", ") || "none"}`));
  container.append(node("strong", "Provenance"), provenance(value.provenance));
}
function factCard(record, label) {
  const card = node("article");
  const { source_id, fact_id } = record.fact;
  card.append(node("h3", `${label} — ${sourceName(source_id)}`));
  if (record.versions.length > 1 || record.deletion_heads.length) card.append(warning("Competing revisions; no winner has been chosen."));
  for (const version of record.versions) factText(card, version);
  if (record.deletion_heads.length) card.append(warning("A competing deletion exists."));
  card.append(action("Inspect fact", () => inspect(source_id, "fact", fact_id)));
  return card;
}
submit($("search"), async () => {
  const ticket = ++searchRequest;
  const selected = (id) => $(id).value === "" ? [] : [$(id).value];
  const result = await api("/retrieve", "POST", {
    prompt: $("query").value, fact_budget: Number($("budget").value),
    filters: { sources: selected("search-source"), types: selected("source-type"), projects: selected("project") },
  });
  if (ticket !== searchRequest) return;
  const output = $("results");
  const ranking = result.ranking === "hybrid" ? "Hybrid" : "Lexical";
  output.replaceChildren(node("p", `${ranking} search · ${result.groups.length} matches · ${result.deferred.length} deferred`));
  if (result.unavailable_sources.length) output.append(warning(`Unavailable: ${result.unavailable_sources.map(sourceName).join(", ")}`));
  if (result.deferred.length) output.append(warning("Some complete groups did not fit the fact budget. Increase the budget or narrow the search."));
  const facts = new Map(result.facts.map((record) => [refKey(record.fact), record]));
  const conflicts = new Map(result.conflicts.map((record) => [`${record.conflict.source_id}/${record.conflict.conflict_id}`, record]));
  for (const group of result.groups) {
    const section = node("article");
    section.append(factCard(facts.get(refKey(group.matched)), "Match"));
    for (const ref of group.conflicts) {
      const conflict = conflicts.get(`${ref.source_id}/${ref.conflict_id}`);
      section.append(node("h3", `Open conflict — ${sourceName(ref.source_id)}`));
      if (conflict.competing_heads) section.append(warning("This conflict has competing revisions."));
      for (const version of conflict.open_versions) {
        section.append(node("p", version.reason));
        const cards = node("div", null, "columns");
        for (const member of version.members) {
          if (refKey(member.fact) === refKey(group.matched)) continue;
          cards.append(member.available ? factCard(facts.get(refKey(member.fact)), "Related fact") : warning(`Unavailable fact in ${sourceName(member.fact.source_id)}`));
        }
        section.append(cards);
      }
      section.append(action("Review conflict", () => inspect(ref.source_id, "conflict", ref.conflict_id)));
    }
    output.append(section);
  }
});

$("load-query-history").addEventListener("click", async (event) => {
  const button = event.currentTarget;
  button.disabled = true;
  try {
    const entries = await api("/query-history");
    const list = $("query-history");
    list.replaceChildren(...entries.map((entry) => {
      const item = node("li");
      const timestamp = node("time", new Date(entry.completed_at).toLocaleString());
      timestamp.dateTime = entry.completed_at;
      const source = entry.source === "mcp" ? "MCP" : "API";
      item.append(timestamp, ` · ${source} · ${entry.result_count} ${entry.result_count === 1 ? "result" : "results"}`,
        node("div", entry.prompt, "assertion"));
      return item;
    }));
    list.hidden = !entries.length;
    $("query-history-status").textContent = entries.length ? "" : "No recent searches for this client.";
  } catch (error) {
    report(error);
  } finally {
    button.disabled = false;
  }
});

async function refreshModels() {
  const status = await api("/models");
  $("model-status").textContent = status.provider === "ollama" ? "Ollama is configured and takes precedence."
    : status.active_model ? `Active local model: ${status.models.find(item => item.id === status.active_model)?.label ?? status.active_model}.`
    : "No embedding provider is active. Install a model and restart Tomt to enable hybrid search.";
  $("models").replaceChildren(...status.models.map((model) => {
    const item = node("li", `${model.label} — ${model.installed ? "installed" : "not installed"} (~${Math.round(model.bytes / 1e6)} MB) `);
    if (status.can_manage && !model.installed) {
      const button = action("Install model", async () => {
        button.disabled = true;
        $("model-status").textContent = `Downloading ${model.label}…`;
        try {
          await api("/models", "POST", { model: model.id });
          await refreshModels();
          $("model-status").textContent += " Installation complete. Restart Tomt to pick up local models.";
        } finally { button.disabled = false; }
      });
      item.append(button);
    } else if (status.can_manage && model.installed) {
      const button = action("Download a copy", async () => {
        button.disabled = true;
        try {
          const blob = await api(`/models/${encodeURIComponent(model.id)}/download`, "GET", undefined, true);
          const url = URL.createObjectURL(blob);
          const link = node("a");
          link.href = url;
          link.download = `${model.id}.tomtmodel`;
          link.click();
          setTimeout(() => URL.revokeObjectURL(url), 60_000);
        } finally { button.disabled = false; }
      });
      item.append(button);
    }
    return item;
  }));
}
$("model-settings").addEventListener("toggle", () => {
  if ($("model-settings").open && session) refreshModels().catch(report);
});
$("refresh-models").addEventListener("click", () => refreshModels().catch(report));

function summary(resource) {
  const first = resource.heads.find((head) => head.change.kind !== "tombstone")?.change;
  return `${first?.assertion ?? first?.reason ?? "Deleted"}${resource.heads.length > 1 ? " (competing revisions)" : ""}`;
}
async function browse() {
  const ticket = ++browseRequest;
  const source = $("browse-source").value, grant = access(source);
  $("new-conflict").disabled = !grant?.available || !grant.writable;
  $("facts").replaceChildren(); $("conflicts").replaceChildren();
  if (!grant?.readable || !grant.available) return;
  const status = $("conflict-filter").value;
  const filters = new URLSearchParams({ include_deleted: String($("include-deleted").checked) });
  const conflictFilters = new URLSearchParams(filters);
  if (status) conflictFilters.set("status", status);
  const [facts, conflicts] = await Promise.all([
    api(`${pathFor(source, "fact")}?${filters}`), api(`${pathFor(source, "conflict")}?${conflictFilters}`),
  ]);
  if (ticket !== browseRequest) return;
  for (const [target, records] of [["facts", facts], ["conflicts", conflicts]]) {
    const items = records.map((record) => {
      const li = node("li");
      li.append(action(summary(record), () => inspect(source, record.kind, record.resource_id)));
      return li;
    });
    $(target).replaceChildren(...(items.length ? items : [node("li", "None")]));
  }
}
$("browse-source").addEventListener("change", () => {
  detailRequest++; $("detail").replaceChildren(); $("editor").replaceChildren(); browse().catch(report);
});
$("conflict-filter").addEventListener("change", () => browse().catch(report));
$("include-deleted").addEventListener("change", () => {
  if ($("include-deleted").checked) $("conflict-filter").value = "";
  browse().catch(report);
});
$("new-conflict").addEventListener("click", () => edit($("browse-source").value, "conflict"));

function showVersion(container, version) {
  const snapshot = version.change;
  container.append(node("p", `Revision ${version.revision_id} · ${version.revised_at} · installation ${version.installation_id}`));
  container.append(node("p", `Parents: ${version.parents.join(", ") || "creation"}`));
  if (snapshot.kind === "tombstone") container.append(warning("Deletion revision"));
  if (snapshot.kind === "fact") factText(container, snapshot);
  if (snapshot.kind === "conflict") {
    container.append(node("p", `${snapshot.status}: ${snapshot.reason}`));
    if (snapshot.resolution) container.append(node("p", `Resolution: ${snapshot.resolution}`));
    container.append(node("p", `Visible members: ${snapshot.members.map((member) => `${sourceName(member.source_id)} / ${member.fact_id}`).join(", ") || "none"}`));
  }
}
async function inspect(source, kind, id) {
  const ticket = ++detailRequest;
  $("editor").replaceChildren();
  const record = await api(pathFor(source, kind, id));
  if (ticket !== detailRequest) return;
  const target = node("article");
  target.append(node("h3", `${kind === "fact" ? "Fact" : "Conflict"} — ${sourceName(source)}`), node("p", id));
  if (record.heads.length > 1) target.append(warning("Competing revisions. Saving a reviewed version joins all displayed heads."));
  const heads = node("div", null, "columns");
  const writable = access(source)?.writable;
  const flatFact = kind === "fact" && !record.history;
  for (const head of record.heads) {
    const card = node("article");
    if (flatFact) {
      card.append(node("p", `Created ${head.created_at} · Updated ${head.revised_at}`));
      factText(card, head.change);
    } else showVersion(card, head);
    if (writable && head.change.kind !== "tombstone") card.append(action(flatFact ? "Edit fact" : "Edit this version", () => edit(source, kind, record, head.change)));
    if (head.change.kind === "conflict") {
      if (writable && head.change.status === "open") {
        card.append(action("Resolve conflict", () => edit(source, kind, record, { ...head.change, status: "resolved" })));
      }
      const cards = node("div", null, "columns"); card.append(cards);
      for (const member of head.change.members) {
        const slot = node("div", "Loading member…"); cards.append(slot);
        api(pathFor(member.source_id, "fact", member.fact_id)).then((fact) => {
          const live = fact.heads.filter((version) => version.change.kind === "fact");
          slot.replaceChildren(node("h4", sourceName(member.source_id)));
          if (live.length > 1 || live.length !== fact.heads.length) slot.append(warning(live.length ? "Competing revisions" : "Deleted"));
          for (const version of live) slot.append(node("p", version.change.assertion, "assertion"));
          slot.append(action("Inspect member", () => inspect(member.source_id, "fact", member.fact_id)));
        }).catch((error) => { if (error.name !== "AbortError") slot.replaceChildren(warning("Member unavailable")); });
      }
    }
    heads.append(card);
  }
  target.append(heads);
  const expected_heads = record.heads.map((head) => head.revision_id);
  if (writable && record.heads.some((head) => head.change.kind !== "tombstone")) target.append(action("Delete", async () => {
    if (!window.confirm(`Delete this ${kind}?${flatFact ? "" : " Its history will be retained."}`)) return;
    await api(pathFor(source, kind, id), "DELETE", { expected_heads });
    await browse();
    if (flatFact) $("detail").replaceChildren();
    else await inspect(source, kind, id);
    notify(flatFact ? "Fact deleted." : "Deletion recorded.");
  }));
  if (record.history) {
    const history = node("details"); history.append(node("summary", "Revision history"));
    for (const version of record.history) {
      const card = node("article"); showVersion(card, version);
      if (writable && version.change.kind !== "tombstone") card.append(action("Use as draft", () => edit(source, kind, record, version.change, true)));
      history.append(card);
    }
    target.append(history);
  }
  $("detail").replaceChildren(target);
  target.scrollIntoView({ block: "nearest" });
}

function input(type = "text", value = "") { const element = node("input"); element.type = type; element.value = value; return element; }
function area(value = "") { const element = node("textarea"); element.rows = 4; element.value = value; return element; }
function provenanceEditor(form, existing) {
  const rows = node("div");
  const entries = new Set();
  function add(initial = { kind: "person" }) {
    const row = node("fieldset");
    const kind = node("select");
    kind.replaceChildren(...["person", "url", "code"].map((type) => option(type, type)));
    kind.value = initial.kind;
    const fields = node("div", null, "controls");
    let inputs;
    const populate = (value) => {
      const keys = { person: ["name"], url: ["url"], code: ["repository", "path", "commit", "class", "method"] }[kind.value];
      inputs = keys.map((key) => [key, input("text", value[key] ?? "")]);
      inputs.forEach(([key, control]) => { control.required = ["name", "url", "repository", "path"].includes(key); });
      const labels = { name: "Person's name", url: "Source URL", repository: "Repository", path: "File path", commit: "Commit (optional)", class: "Class (optional)", method: "Method (optional)" };
      fields.replaceChildren(...inputs.map(([key, control]) => field(labels[key], control)));
    };
    const read = () => Object.fromEntries([["kind", kind.value], ...inputs.filter(([, control]) => control.value.trim()).map(([key, control]) => [key, control.value])]);
    kind.addEventListener("change", () => populate({}));
    populate(initial);
    row.append(field("Provenance type", kind), fields, action("Remove entry", () => { entries.delete(read); row.remove(); }));
    entries.add(read); rows.append(row);
  }
  for (const entry of existing) add(entry);
  form.append(node("h4", "Provenance (at least one source required)"), rows, action("Add provenance", () => add()));
  return () => [...entries].map((read) => read());
}
function memberEditor(form, initial, isNew, useHistory) {
  let changed = isNew || useHistory;
  const members = new Map(initial.map((fact) => [refKey(fact), fact]));
  const list = node("ul");
  function render() {
    list.replaceChildren(...[...members.values()].map((fact) => {
      const item = node("li", `${sourceName(fact.source_id)} / ${fact.fact_id} `);
      item.append(action("Remove", () => { changed = true; members.delete(refKey(fact)); render(); }));
      return item;
    }));
  }
  render();
  const source = node("select"); const fact = node("select");
  source.replaceChildren(option("Choose a readable source", ""), ...sources.filter((item) => item.readable && item.available).map((item) => option(sourceName(item.source_id), item.source_id)));
  const add = action("Add member", () => {
    const value = { source_id: source.value, fact_id: fact.value };
    if (!value.fact_id) return;
    changed = true; members.set(refKey(value), value); render();
  });
  add.disabled = true;
  source.addEventListener("change", async () => {
    const selected = source.value;
    fact.replaceChildren(); add.disabled = true;
    if (!selected) return;
    try {
      const records = await api(pathFor(selected, "fact"));
      if (source.value !== selected) return;
      fact.replaceChildren(...records.map((record) => option(summary(record), record.resource_id)));
      add.disabled = records.length === 0;
    } catch (error) { report(error); }
  });
  form.append(node("p", "Visible members (unreadable links are preserved by the server):"), list, field("Member source", source), field("Member fact", fact), add);
  return () => changed ? [...members.values()] : undefined;
}
function edit(source, kind, record, snapshot = {}, useHistory = false) {
  const form = node("form");
  const creatingFact = kind === "fact" && !record;
  const destination = creatingFact ? node("select") : null;
  form.append(node("h3", creatingFact ? "Add a fact" : `${record ? "Edit" : "New"} ${kind} — ${sourceName(source)}`));
  if (destination) {
    destination.required = true;
    destination.replaceChildren(...writableSources().map((item) => option(sourceName(item.source_id), item.source_id)));
    destination.value = source;
    form.append(field("Save to source", destination));
  }
  let collect;
  if (kind === "fact") {
    const assertion = area(snapshot.assertion); assertion.required = true;
    assertion.placeholder = "Example: The development API listens on port 8080.";
    const tags = input("text", snapshot.tags?.join(", "));
    form.append(field("Fact", assertion), field("Tags (optional, comma separated)", tags));
    const readProvenance = provenanceEditor(form, snapshot.provenance ?? [{ kind: "person" }]);
    collect = () => ({ kind, assertion: assertion.value, tags: tags.value.split(",").map((value) => value.trim()).filter(Boolean), provenance: readProvenance() });
  } else {
    const reason = area(snapshot.reason); reason.required = true;
    const status = node("select"); status.replaceChildren(option("Open", "open"), option("Resolved", "resolved")); status.value = snapshot.status ?? "open";
    const resolution = area(snapshot.resolution ?? "");
    form.append(field("Reason", reason), field("Status", status), field("Resolution note (optional)", resolution));
    const readMembers = memberEditor(form, snapshot.members ?? [], !record, useHistory);
    collect = () => ({ kind, reason: reason.value, status: status.value, resolution: status.value === "resolved" ? resolution.value.trim() || null : null, members: readMembers() });
  }
  const errorMessage = warning("");
  errorMessage.setAttribute("role", "alert");
  errorMessage.hidden = true;
  const save = node("button", kind === "fact" ? "Save fact" : "Save revision", "primary");
  save.type = "submit";
  form.append(errorMessage, save, action("Cancel", () => creatingFact ? closeFactComposer(true) : form.remove()));
  submit(form, async () => {
    errorMessage.hidden = true;
    const target = destination?.value ?? source;
    const payload = { snapshot: collect() };
    if (creatingFact && !writableSources().some((item) => item.source_id === target)) {
      throw new Error("Choose a writable, available source. Refresh sources if needed.");
    }
    if (record) payload.expected_heads = record.heads.map((head) => head.revision_id);
    let receipt;
    try {
      receipt = await api(pathFor(target, kind, record?.resource_id), record ? "PUT" : "POST", payload);
    } catch (error) {
      if (error.code !== "write_committed" || !error.committed) throw error;
      if (creatingFact) closeFactComposer(); else form.remove();
      notify(error.message);
      return;
    }
    if (creatingFact) {
      closeFactComposer();
      $("browse-source").value = target;
      notify(`Fact added to ${sourceName(target)}.`);
    } else {
      form.remove();
      notify(`Saved revision ${receipt.revision_id}.`);
    }
    try {
      await browse();
      if (access(target)?.readable) await inspect(target, kind, receipt.resource_id);
    } catch (error) {
      if (error.name !== "AbortError") notify(`Saved, but could not refresh the view: ${error.message}`);
    }
  }, (error) => {
    if (error.name === "AbortError") return;
    errorMessage.textContent = error.message;
    errorMessage.hidden = false;
  });
  const container = $(creatingFact ? "fact-composer" : "editor");
  container.replaceChildren(form);
  if (creatingFact) {
    container.hidden = false;
    $("add-fact").setAttribute("aria-expanded", "true");
    form.querySelector("textarea").focus();
  }
  form.scrollIntoView({ block: "nearest" });
}

connect().catch(report);
