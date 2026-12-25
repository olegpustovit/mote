// The official TypeScript SDK against apps/notes, both generations of it. Not part of `cargo t`.
//
//   cargo build -p notes && cd crates/mote-mcp/sdk-test && bun install && MOTE_DB=lab MOTE_PORT=9900 bun test.ts
import { Client, StreamableHTTPClientTransport, discoverOAuthProtectedResourceMetadata, extractResourceMetadataUrl } from "@modelcontextprotocol/client";
import { Client as ClientV1 } from "@modelcontextprotocol/sdk/client/index.js";
import { StreamableHTTPClientTransport as TransportV1 } from "@modelcontextprotocol/sdk/client/streamableHttp.js";

const root = new URL("../../..", import.meta.url).pathname;
const db = process.env.MOTE_DB ?? "lab";
const origin = `http://127.0.0.1:${process.env.MOTE_PORT ?? 9900}`;
const url = new URL(`${origin}/mcp`);
const token = "sdk-test-token";
const headers = { authorization: `Bearer ${token}` };
const issuer = "https://id.example";

const server = Bun.spawn([process.env.NOTES_BIN ?? `${root}target/debug/notes`], {
  env: { APP_DATABASE_URL: `postgres://postgres:lab@127.0.0.1:55432/${db}`, APP_LISTEN: url.host, APP_PUBLIC_URL: origin, APP_MCP_TOKEN: token, APP_OIDC_ISSUER: issuer },
  stderr: "pipe",
});
let log = "";
const logged = (async () => { for await (const chunk of server.stderr) log += new TextDecoder().decode(chunk); })();

let failed = 0;
function check(name: string, ok: boolean, info: unknown = "") {
  if (!ok) failed++;
  console.log(`${ok ? "PASS" : "FAIL"} ${name}${ok ? "" : " " + JSON.stringify(info)}`);
}
const rejects = (p: Promise<unknown>) => p.then(() => null, (e: Error) => e);

type Progress = { progress: number; total?: number; message?: string; at: number };

async function exercise(label: string, client: any, call: (name: string, args?: object, options?: object) => Promise<any>) {
  const tools = (await client.listTools()).tools;
  check(`${label}: lists both tools with schemas and annotations`, tools.length === 2 && tools[0].name === "list_notes" && tools[0].outputSchema?.type === "object" && tools[0].annotations?.readOnlyHint === true, tools);
  const list = await call("list_notes");
  check(`${label}: structured output`, Array.isArray(list.structuredContent?.notes) && list.structuredContent.notes.length >= 3 && JSON.parse(list.content[0].text).notes.length === list.structuredContent.notes.length && !list.isError, list);
  const seen: Progress[] = [];
  const t0 = performance.now();
  const out = await call("export_notes", { pause_ms: 40 }, { onprogress: (p: Progress) => seen.push({ ...p, at: performance.now() - t0 }) });
  const done = performance.now() - t0;
  check(`${label}: progress streams while the tool runs`, seen.length >= 3 && seen.every((p, i) => p.progress === i + 1 && p.total === seen.length) && seen[0].at < done - 40 && out.content[0].text.startsWith("## "), { seen, done });
  const bad = await call("export_notes", { pause_ms: 5000 });
  check(`${label}: a tool error is a result`, bad.isError === true && bad.content[0].text.includes("pause_ms"), bad);
  const unknown = await rejects(call("no_such_tool"));
  check(`${label}: an unknown tool is a protocol error`, unknown !== null && /Unknown tool/.test(unknown.message), unknown?.message);
}

async function modern(label: string, mode: "auto" | "legacy" | { pin: string }, version: string) {
  const client = new Client({ name: "sdk-test", version: "1" }, { versionNegotiation: { mode } });
  await client.connect(new StreamableHTTPClientTransport(url, { requestInit: { headers } }));
  check(`${label}: negotiates ${version}`, client.getNegotiatedProtocolVersion() === version, client.getNegotiatedProtocolVersion());
  await exercise(label, client, (name, args = {}, options) => client.callTool({ name, arguments: args as any }, options as any));
  return client;
}

try {
  for (let i = 0; ; i++) {
    if (await fetch(`${origin}/healthz`).then((r) => r.ok, () => false)) break;
    if (i > 500) throw new Error("server did not start: " + log);
    await Bun.sleep(10);
  }
  for (const n of [1, 2, 3]) await fetch(`${origin}/api/notes`, { method: "POST", body: JSON.stringify({ title: `mcp-sdk-${n}`, body: "line one\nline two" }) });

  const auto = await modern("v2 auto", "auto", "2026-07-28");
  // Closing the response stream is how a 2026-07-28 client cancels.
  const abort = new AbortController();
  const cancelled = await rejects(auto.callTool({ name: "export_notes", arguments: { pause_ms: 100 } }, { signal: abort.signal, onprogress: () => abort.abort() } as any));
  for (let i = 0; i < 100 && !log.includes("export cancelled"); i++) await Bun.sleep(20);
  check("v2 auto: hanging up cancels the tool", cancelled !== null && log.includes("export cancelled"), log.slice(-600));
  await auto.close();
  await (await modern("v2 pinned", { pin: "2026-07-28" }, "2026-07-28")).close();
  await (await modern("v2 legacy", "legacy", "2025-11-25")).close();

  const v1 = new ClientV1({ name: "sdk-test-v1", version: "1" });
  const transport = new TransportV1(url, { requestInit: { headers } });
  await v1.connect(transport);
  check("v1: negotiates 2025-11-25", transport.protocolVersion === "2025-11-25" && transport.sessionId === undefined, [transport.protocolVersion, transport.sessionId]);
  await exercise("v1", v1, (name, args = {}, options) => v1.callTool({ name, arguments: args as any }, undefined, options as any));
  await v1.ping();
  await v1.close();

  for (const [label, auth] of [["no token", {}], ["a wrong token", { authorization: "Bearer nope" }]] as const) {
    const client = new Client({ name: "sdk-test", version: "1" });
    const error = await rejects(client.connect(new StreamableHTTPClientTransport(url, { requestInit: { headers: auth } })));
    check(`auth: ${label} is refused`, error !== null, error);
  }
  const denied = await fetch(url, { method: "POST", body: "{}" });
  const metadataUrl = extractResourceMetadataUrl(denied);
  check("auth: 401 names the resource metadata", denied.status === 401 && metadataUrl?.href === `${origin}/.well-known/oauth-protected-resource/mcp`, denied.headers.get("www-authenticate"));
  const metadata = await discoverOAuthProtectedResourceMetadata(url);
  check("auth: the SDK reads the RFC 9728 document", metadata.resource === url.href && metadata.authorization_servers?.[0] === issuer, metadata);
  const foreign = await fetch(url, { method: "POST", headers: { ...headers, origin: "https://evil.example" }, body: "{}" });
  check("a foreign Origin is refused", foreign.status === 403, foreign.status);
} finally {
  server.kill("SIGTERM");
  check("the server exits cleanly", (await server.exited) === 0, [server.exitCode, server.signalCode, log.slice(-600)]);
  await logged;
  Bun.spawnSync(["podman", "exec", "leanlab-pg", "psql", "-h", "127.0.0.1", "-p", "55432", "-U", "postgres", db, "-qc", "delete from notes where title like 'mcp-sdk-%'"]);
}
console.log(failed ? `${failed} FAILED` : "all passed");
process.exit(failed ? 1 : 0);
