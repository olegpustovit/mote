// What a visitor downloads, checked after `vite build`. The limits are build-react-stack's.
import { readdirSync, readFileSync } from "node:fs";
import { brotliCompressSync, gzipSync } from "node:zlib";

const dist = new URL("../dist/", import.meta.url);
const read = (file: string) => readFileSync(new URL(file, dist));
const gzip = (file: string) => gzipSync(read(file), { level: 9 }).length;
const brotli = (file: string) => brotliCompressSync(read(file)).length;

// Opening "/" loads the entry, the root and index routes' chunks and everything they import:
// with split routes, index.html alone does not name them all.
type Chunk = { file: string; css?: string[]; imports?: string[] };
const manifest: Record<string, Chunk> = JSON.parse(read(".vite/manifest.json").toString());
const first = new Set<string>();
function load(key: string) {
  const chunk = manifest[key]!;
  if (first.has(chunk.file)) return;
  first.add(chunk.file);
  for (const css of chunk.css ?? []) first.add(css);
  for (const imported of chunk.imports ?? []) load(imported);
}
for (const key of Object.keys(manifest)) if (/^(index\.html$|src\/routes\/(__root|index)\.tsx\?)/.test(key)) load(key);

const sum = (files: string[], size = gzip) => files.reduce((total, file) => total + size(file), 0);
const ofKind = (end: string) => [...first].filter((file) => file.endsWith(end));
// The page itself is sent as it is.
const page = read("index.html").length;
const kb = (bytes: number) => (bytes / 1024).toFixed(1);
console.log(`first page: ${kb(page + sum([...first]))} KB with gzip, ${kb(page + sum([...first], brotli))} KB with brotli`);

const failures: string[] = [];
if (sum(ofKind(".js")) > 170_000) failures.push("the first page's JavaScript is over 170 KB gzipped");
if (sum(ofKind(".css")) > 30_000) failures.push("the first page's CSS is over 30 KB gzipped");
for (const name of readdirSync(new URL("assets/", dist))) {
  const file = `assets/${name}`;
  if (name.endsWith(".js") && !first.has(file) && gzip(file) > 100_000) failures.push(`${file} is over 100 KB gzipped`);
}
if (failures.length) {
  console.error(failures.join("\n"));
  process.exit(1);
}
