#!/usr/bin/env python3
"""Is compressing embedded migrations worth it? A new app with a 17 KB migration, built as
`mote build` does: the files raw, deflated (miniz_oxide) and packed (an own 20-line LZ).

    python3 -I bench/migrations-pack.py build            # the three binaries and their sizes
    flock -o ~/.cache/mote-bench.lock python3 -I bench/migrations-pack.py run

Needs target/debug/mote, podman and APP_DATABASE_URL (an empty database)."""
import os, random, re, shutil, statistics, subprocess, sys, time, urllib.request, zlib
from pathlib import Path

repo = Path(__file__).resolve().parent.parent
work = Path(os.environ.get("MOTE_PACK_DIR", Path.home() / ".cache/mote-pack"))
app = work / "sample"
kinds = ["raw", "deflate", "lz"]


def schema(size):
    """Tables as an app writes them, comments and all; the same text on every run."""
    r = random.Random(7)
    words = ("account address amount archive article author balance batch booking branch budget buyer "
             "carrier category channel charge cohort comment contact contract country coupon course "
             "credit customer delivery deposit device discount document draft driver entry event "
             "expense feature folder follower forecast garment grade group holder import invoice item "
             "journal label ledger lesson license listing location machine meeting member message "
             "meter method milestone module office order owner package parcel partner passage payment "
             "period permit picture plan policy portal price printer product profile project quota "
             "rating reason receipt recipe record refund region release reminder report request "
             "reservation result return review role route sample schedule season section seller "
             "sensor series service session shift shipment signal source station status stock student "
             "subject summary supplier survey tariff task team template tenant ticket timeline topic "
             "tracker transfer trip unit upload vehicle vendor version visit voucher wallet warehouse").split()
    say = ("one row for each|kept while the|is filled in by the|never changes after the|may be empty until the|"
           "is read on every page of the|counts what is left of the|points at the|is copied from the|orders the").split("|")
    types = ["text", "bigint", "integer", "boolean", "timestamptz", "date", "numeric(12, 2)", "jsonb", "uuid"]
    out, tables = "", []
    while len(out) < size:
        name = "_".join(r.sample(words, 2))
        out += f"-- {name}: {r.choice(say)} {r.choice(words)} and its {r.choice(words)}.\n"
        lines = ["    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY"]
        if tables:
            other = r.choice(tables)
            lines.append(f"    {other}_id bigint NOT NULL REFERENCES {other} ON DELETE CASCADE")
        columns = r.sample([w for w in words if w not in ("group", "order", "return")], r.randint(3, 7))
        for c in columns:
            kind = r.choice(types)
            rule = r.choice(["", " NOT NULL", "", ""])
            if kind == "text" and r.random() < 0.5:
                rule += f" CONSTRAINT {name}_{c}_length CHECK (length({c}) <= {r.choice([64, 200, 4000])})"
            lines.append(f"    {c} {kind}{rule}")
        lines.append("    created_at timestamptz NOT NULL DEFAULT now()")
        out += f"CREATE TABLE {name} (\n" + ",\n".join(lines) + "\n);\n"
        out += f"-- The {r.choice(words)} page lists them newest first.\n"
        out += f"CREATE INDEX {name}_{columns[0]} ON {name} ({columns[0]}, created_at DESC);\n\n"
        tables.append(name)
    return out


def lz(data):
    """c < 128: c + 1 bytes as they are. Else c - 124 bytes from two-byte offset back."""
    out, literal, seen, i = bytearray(), bytearray(), {}, 0

    def flush():
        for at in range(0, len(literal), 128):
            part = literal[at:at + 128]
            out.append(len(part) - 1)
            out.extend(part)
        literal.clear()

    while i < len(data):
        best, back = 0, 0
        for j in reversed(seen.get(data[i:i + 4], [])[-64:]):
            n = 0
            while n < 131 and i + n < len(data) and data[j + n] == data[i + n]:
                n += 1
            if n > best and i - j < 65536:
                best, back = n, i - j
        step = best if best >= 4 else 1
        for k in range(i, i + step):
            seen.setdefault(data[k:k + 4], []).append(k)
        if best >= 4:
            flush()
            out.append(best + 124)
            out.extend(back.to_bytes(2, "little"))
        else:
            literal.append(data[i])
        i += step
    flush()
    return bytes(out)


def deflate(data):
    c = zlib.compressobj(9, zlib.DEFLATED, -15)
    return c.compress(data) + c.flush()


UNPACK = {
    "deflate": """fn unpack(packed: &[u8]) -> String {
    String::from_utf8(miniz_oxide::inflate::decompress_to_vec(packed).unwrap()).unwrap()
}
""",
    "lz": """fn unpack(mut packed: &[u8]) -> String {
    let mut out = Vec::new();
    while let [c, rest @ ..] = packed {
        packed = rest;
        if *c < 128 {
            let (literal, rest) = packed.split_at(usize::from(*c) + 1);
            out.extend_from_slice(literal);
            packed = rest;
        } else {
            let at = out.len() - (usize::from(packed[0]) | usize::from(packed[1]) << 8);
            for i in at..at + usize::from(*c) - 124 {
                out.push(out[i]);
            }
            packed = &packed[2..];
        }
    }
    String::from_utf8(out).unwrap()
}
""",
}


def command(*args, cwd):
    subprocess.run(args, cwd=cwd, check=True, stdout=subprocess.DEVNULL)


def build():
    shutil.rmtree(work, ignore_errors=True)
    work.mkdir(parents=True)
    mote = str(repo / "target/debug/mote")
    command(mote, "new", "sample", "--no-ui", "--path", str(repo), cwd=work)
    (app / "migrations/0002_schema.sql").write_text(schema(17000))
    command(mote, "sql", cwd=app)
    files = sorted((app / "migrations").glob("*.sql"))
    plain = (app / "src/main.rs").read_text()
    manifest = (app / "Cargo.toml").read_text()
    for f in files:
        data = f.read_bytes()
        brotli = subprocess.run(["brotli", "-c", "-q", "11"], input=data, stdout=subprocess.PIPE, check=True).stdout
        print(f"{f.name}: {len(data)} bytes, deflate {len(deflate(data))}, brotli {len(brotli)}, lz {len(lz(data))}")
    for kind in kinds:
        main, toml = plain, manifest
        if kind != "raw":
            pack = deflate if kind == "deflate" else lz
            table = ""
            for f in files:
                (app / f"src/{f.stem}.z").write_bytes(pack(f.read_bytes()))
                table += f'    ({int(f.name[:4])}, include_bytes!("{f.stem}.z")),\n'
            call = "pg::migrate(&mut *pg::get().await?, db::MIGRATIONS).await?"
            assert call in main
            main = main.replace(call, "migrate().await?")
            main += f"\nconst PACKED: &[(i64, &[u8])] = &[\n{table}];\n\n" + UNPACK[kind] + """
async fn migrate() -> Result<i64, pg::Error> {
    let started = std::time::Instant::now();
    let files: Vec<(i64, String)> = PACKED.iter().map(|(v, packed)| (*v, unpack(packed))).collect();
    let files: Vec<(i64, &str)> = files.iter().map(|(v, sql)| (*v, sql.as_str())).collect();
    log::event("info", "unpacked", &[("us", F::N(started.elapsed().as_micros() as i64))]);
    pg::migrate(&mut *pg::get().await?, &files).await
}
"""
        if kind == "deflate":
            toml = toml.replace("[dependencies]\n", '[dependencies]\nminiz_oxide = { version = "0.8", default-features = false, features = ["with-alloc"] }\n')
        (app / "src/main.rs").write_text(main)
        (app / "Cargo.toml").write_text(toml)
        command(mote, "build", "--podman", "--target", "x86_64", cwd=app)
        binary = work / f"app-{kind}"
        shutil.copy(app / "dist/sample-x86_64", binary)
        print(f"{kind:8} static binary {binary.stat().st_size} bytes")


def start(kind, env):
    began = time.monotonic()
    child = subprocess.Popen([str(work / f"app-{kind}")], env=env, stderr=subprocess.PIPE, text=True)
    unpack = None
    for line in child.stderr:
        if m := re.search(r'"msg":"unpacked","us":(\d+)', line):
            unpack = int(m[1])
        if '"msg":"ready"' in line:
            return child, (time.monotonic() - began) * 1000, unpack
        if '"level":"error"' in line:
            break
    raise SystemExit(f"{kind} did not start: {line}")


def stop(child):
    child.terminate()
    child.wait()


def run():
    pid = os.getpid()  # a loopback address of its own: nothing else can hold the port
    at = f"127.{pid >> 16}.{pid >> 8 & 255}.{pid & 255}:19981"
    env = {"APP_DATABASE_URL": os.environ["APP_DATABASE_URL"], "APP_LISTEN": at}
    stop(start("raw", env)[0])  # the migrations run here, once
    times = {k: [] for k in kinds}
    unpacked = {k: [] for k in kinds}
    for _ in range(150):
        for k in random.sample(kinds, len(kinds)):
            child, ms, us = start(k, env)
            stop(child)
            times[k].append(ms)
            unpacked[k].append(us)
    memory = {k: [] for k in kinds}
    for _ in range(5):
        for k in kinds:
            child = start(k, env)[0]
            for path in ["/healthz", "/api/items"] * 20:
                for attempt in range(100):
                    try:
                        urllib.request.urlopen(f"http://{at}{path}").read()
                        break
                    except OSError:
                        time.sleep(0.01)
            time.sleep(12)  # the database connections close after 10 s
            text = Path(f"/proc/{child.pid}/smaps_rollup").read_text()
            memory[k].append(int(re.search(r"Private_Dirty:\s+(\d+)", text)[1]))
            stop(child)
    for k in kinds:
        t = sorted(times[k])
        line = f"{k:8} exec to ready, 150 starts: median {statistics.median(t):.2f} ms, quartiles {t[37]:.2f}-{t[112]:.2f}"
        if k != "raw":
            line += f"; unpacking median {statistics.median(unpacked[k])} us"
        print(line)
        print(f"{k:8} idle Private_Dirty, 5 runs: {sorted(memory[k])} KB")


{"build": build, "run": run}[sys.argv[1]]()
