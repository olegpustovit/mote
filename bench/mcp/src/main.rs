use mote::{count, http::{self, Body, Ctx, Reply, Req}, rt};
use mote_mcp::{Hints, Server, Tool, ToolResult};
use std::{cell::Cell, sync::LazyLock, time::Instant};

const NAMES: [&str; 90] = [
    "tool_00", "tool_01", "tool_02", "tool_03", "tool_04", "tool_05", "tool_06", "tool_07", "tool_08", "tool_09",
    "tool_10", "tool_11", "tool_12", "tool_13", "tool_14", "tool_15", "tool_16", "tool_17", "tool_18", "tool_19",
    "tool_20", "tool_21", "tool_22", "tool_23", "tool_24", "tool_25", "tool_26", "tool_27", "tool_28", "tool_29",
    "tool_30", "tool_31", "tool_32", "tool_33", "tool_34", "tool_35", "tool_36", "tool_37", "tool_38", "tool_39",
    "tool_40", "tool_41", "tool_42", "tool_43", "tool_44", "tool_45", "tool_46", "tool_47", "tool_48", "tool_49",
    "tool_50", "tool_51", "tool_52", "tool_53", "tool_54", "tool_55", "tool_56", "tool_57", "tool_58", "tool_59",
    "tool_60", "tool_61", "tool_62", "tool_63", "tool_64", "tool_65", "tool_66", "tool_67", "tool_68", "tool_69",
    "tool_70", "tool_71", "tool_72", "tool_73", "tool_74", "tool_75", "tool_76", "tool_77", "tool_78", "tool_79",
    "tool_80", "tool_81", "tool_82", "tool_83", "tool_84", "tool_85", "tool_86", "tool_87", "tool_88", "tool_89",
];
static TOOLS: [Tool; 90] = {
    const TOOL: Tool = Tool {
        name: "", title: "Benchmark tool", description: "Return a short JSON object.",
        input: r#"{"type":"object","properties":{"amount":{"type":"number"},"memo":{"type":"string"}},"required":["amount"]}"#,
        output: Some(r#"{"type":"object"}"#), hints: Hints::READ, streams: false,
        run: |_| Box::pin(async { ToolResult::json(b"{}".to_vec()) }),
    };
    let mut tools = [const { TOOL }; 90];
    let mut i = 0;
    while i < tools.len() { tools[i].name = NAMES[i]; i += 1 }
    tools
};
static SERVER: LazyLock<Server> = LazyLock::new(|| Server::new("probe", "1", &TOOLS));
thread_local! { static TOTAL: Cell<(u64, u64, u128)> = const { Cell::new((0, 0, 0)) }; }

async fn route(r: &Req<'_>, c: &mut Ctx) -> Reply {
    if r.path == "/stats" {
        let (n, alloc, ns) = TOTAL.replace((0, 0, 0));
        c.out.extend_from_slice(format!("{n} {alloc} {ns}").as_bytes());
        return Reply { status: 200, ctype: "text/plain", extra: "", body: Body::Out };
    }
    c.quiet();
    let start = Instant::now();
    let alloc = count::allocations();
    let reply = SERVER.handle(r, c).await;
    let alloc = count::allocations() - alloc;
    let ns = start.elapsed().as_nanos();
    let (n, a, t) = TOTAL.get();
    TOTAL.set((n + 1, a + alloc, t + ns));
    reply
}

fn main() -> std::io::Result<()> {
    LazyLock::force(&SERVER);
    rt::run(async { http::serve(&std::env::args().nth(1).unwrap(), Default::default(), &route).await })?
}
