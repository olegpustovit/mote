// Fails the build when what a visitor must download grows too large. Run after `vite build`.
import { readdirSync, readFileSync } from "node:fs";
import { gzipSync } from "node:zlib";

const dist = new URL("../dist/", import.meta.url);
const gzipped = (file: string) => gzipSync(readFileSync(new URL(file, dist))).length;
const page = readFileSync(new URL("index.html", dist), "utf8");
const first = [...page.matchAll(/(?:src|href)="\/(assets\/[^"]+\.(?:js|css))"/g)].map((m) => m[1]!);
const total = first.reduce((sum, file) => sum + gzipped(file), gzipped("index.html"));
const failures: string[] = [];
if (total > 120_000) failures.push(`the first page is ${total} B gzipped; the limit is 120 KB`);
for (const file of readdirSync(new URL("assets/", dist))) {
  const path = `assets/${file}`;
  if (file.endsWith(".js") && !first.includes(path) && gzipped(path) > 100_000) failures.push(`${path} is over 100 KB gzipped`);
}
if (failures.length) {
  console.error(failures.join("\n"));
  process.exit(1);
}
