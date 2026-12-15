// Shared by the Pi extension and the live HTTP smoke test.
export async function retrieveTomt(base, token, prompt, signal, options = {}) {
  const endpoint = new URL(base ?? "http://127.0.0.1:8765");
  // URL canonicalizes literal IPs. Do not accept DNS names with a matching prefix.
  const loopback = endpoint.hostname === "[::1]" || /^127(?:\.\d{1,3}){3}$/.test(endpoint.hostname);
  if (endpoint.protocol !== "http:" || !loopback || endpoint.username || endpoint.password ||
      endpoint.pathname !== "/" || endpoint.search || endpoint.hash) {
    throw new Error("TOMT_URL must be a literal loopback HTTP origin");
  }
  if (token && !/^[a-fA-F0-9]{64}$/.test(token)) throw new Error("TOMT_TOKEN must be a 64-character hexadecimal client token");
  const headers = { "Content-Type": "application/json" };
  if (token) headers.Authorization = `Bearer ${token}`;
  const timeout = AbortSignal.timeout(5_000);
  const response = await fetch(new URL("/api/v1/retrieve", endpoint), {
    method: "POST",
    headers,
    body: JSON.stringify({ prompt, fact_budget: options.factBudget ?? 8, filters: options.filters }),
    signal: signal ? AbortSignal.any([signal, timeout]) : timeout,
    redirect: "error",
  });
  if (response.status === 401 && !token) throw new Error("This tomt server requires a client token; set TOMT_TOKEN");
  if (!response.ok) throw new Error(`tomt retrieval failed (HTTP ${response.status})`);
  const reader = response.body.getReader();
  const decoder = new TextDecoder();
  const parts = [];
  let size = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    size += value.byteLength;
    if (size > 48_000) {
      await reader.cancel();
      throw new Error("tomt response exceeded the context limit; narrow the query. No partial conflict groups were returned.");
    }
    parts.push(decoder.decode(value, { stream: true }));
  }
  parts.push(decoder.decode());
  const result = JSON.parse(parts.join(""));
  if (!result || !["sources", "groups", "facts", "conflicts", "deferred", "unavailable_sources"].every((field) => Array.isArray(result[field]))) {
    throw new Error("tomt returned an unexpected retrieval response");
  }
  return result;
}
