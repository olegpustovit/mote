// Appends one usage snapshot to usage.jsonl and rewrites effort.md. Runs inside an agentpack execute call:
//   const AF = (async () => {}).constructor;
//   text(await new AF("tools", "note", (await tools.sh("cat " + ROOT + "/research/record.js")).stdout)(tools, "what just happened"));
// Source: agentpack get_usage. Tokens of a chat are booked when its turn ends, so chats still working are too low.
// Only names, counts and times are stored, never any text from a chat.
const dir = (await tools.sh("echo $HOME")).stdout.trim() + "/.local/share/agentpack/projects/mote/research";
const conf = JSON.parse((await tools.sh(`cat ${dir}/chats.json`)).stdout);
const now = new Date().toISOString();
// One query for the whole study is refused as too large: ask in windows, halved until accepted, and add them up.
const usage = { sessions: [], hourly: [] }, byId = new Map();
for (let from = Date.parse(conf.since), span = 864e5; from < Date.parse(now); ) {
  const to = Math.min(from + span, Date.parse(now));
  let part;
  try { ({ usage: part } = await tools.get_usage({ from: new Date(from).toISOString(), to: new Date(to).toISOString() })); }
  catch (e) { if (!String(e).includes("too large") || span <= 36e5) throw e; span /= 2; continue; }
  usage.hourly.push(...part.hourly);
  for (const s of part.sessions) {
    const a = byId.get(s.id);
    if (!a) { byId.set(s.id, { ...s }); continue; }
    for (const k of ["turns", "input_tokens", "cache_write_tokens", "cache_read_tokens", "output_tokens"]) a[k] += s[k];
    a.cost_micros = a.cost_micros < 0 || s.cost_micros < 0 ? -1 : a.cost_micros + s.cost_micros;
    a.started_ms = Math.min(a.started_ms, s.started_ms); a.last_event_ms = Math.max(a.last_event_ms, s.last_event_ms);
  }
  from = to;
}
usage.sessions = [...byId.values()];
const listed = [];
for (let cursor; ;) {
  const page = await tools.list_sessions(cursor ? { cursor } : {});
  listed.push(...page.sessions);
  if (!(cursor = page.next_cursor) || listed.length >= 400) break;
}
const ours = new Map(listed.filter(s => conf.coordinators.includes(s.id) || conf.coordinators.includes(s.parent_id)).map(s => [s.id, s]));
const rows = usage.sessions.filter(s => ours.has(s.id)).map(s => {
  const name = ours.get(s.id).name || s.name;
  return { id: s.id, name, phase: conf.phases.find(p => name.startsWith(p.prefix))?.phase ?? "unsorted", model: s.model, turns: s.turns,
    input: s.input_tokens, cache_write: s.cache_write_tokens, cache_read: s.cache_read_tokens, output: s.output_tokens,
    cost_usd: s.cost_micros < 0 ? null : s.cost_micros / 1e6, started: new Date(s.started_ms).toISOString(), last: new Date(s.last_event_ms).toISOString() };
});
const missing = [...ours.values()].filter(s => !rows.some(r => r.id === s.id)).map(s => s.name);
const folders = new Set(usage.sessions.filter(s => ours.has(s.id)).map(s => s.folder_id));
const work = {};
for (const h of usage.hourly) if (folders.has(h.folder_id)) work[h.model] = (work[h.model] ?? 0) + h.agent_ms / 60000;
const commit = (await tools.sh(`git -C ${dir} rev-parse --short HEAD`)).stdout.trim();
const old = await tools.sh(`cat ${dir}/usage.jsonl`)
if (old.exit_code !== 0) throw new Error("cannot read the history: " + old.stderr);
await tools.write({ path: dir + "/usage.jsonl", content: old.stdout + JSON.stringify({ at: now, commit, note, not_yet_booked: missing, work_minutes: work, chats: rows }) + "\n" });
const n = x => String(Math.round(x)).replace(/\B(?=(\d{3})+$)/g, ","), sum = (g, k) => g.reduce((a, r) => a + (r[k] ?? 0), 0);
const table = key => {
  const line = (label, g) => `| ${label} | ${["turns", "input", "cache_write", "cache_read", "output"].map(k => n(sum(g, k))).join(" | ")} | ${g.some(r => r.cost_usd !== null) ? "$" + sum(g, "cost_usd").toFixed(2) : "not reported"} |`;
  return [`| ${key} | turns | new input | cache write | cache read | output | cost |`, "|---|--:|--:|--:|--:|--:|--:|",
    ...[...new Set(rows.map(r => r[key]))].map(v => line(v, rows.filter(r => r[key] === v))), line("**total**", rows)].join("\n");
};
const md = `# Effort so far

Written by record.js on ${now} at commit ${commit}, from agentpack's usage records. The history is in usage.jsonl.
The three kinds of input have very different prices, so do not add them up. Cost is reported only for Claude models, so the total is too low.
${missing.length ? "Still in their first turn, not booked yet: " + missing.join(", ") + ".\n" : ""}
## By phase

${table("phase")}

## By model

${table("model")}

Working time, all chats in the project's folders: ${Object.entries(work).filter(([, m]) => m > 0).map(([k, m]) => `${k} ${n(m)} min`).join(", ")}. Chats run in parallel, so this is more than the clock time.

## By chat

${table("name")}
`;
await tools.write({ path: dir + "/effort.md", content: md });
return md;
