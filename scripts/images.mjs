// Draws the README images, in light and dark. Run with: node scripts/images.mjs
// After new benchmark runs, update `BENCH` here and the tables in README.md.
import { writeFileSync } from "node:fs";

const OUT = new URL("../docs/images/", import.meta.url);
const W = 880;
const THEMES = {
  light: { bg: "#ffffff", line: "#d9d9d9", ink: "#191919", soft: "#666666", free: "#ececec", other: "#b4b4b4", blue: "#257de0", wash: "#e8f2fe", orange: "#f47230", warm: "#fef0e8" },
  dark: { bg: "#191919", line: "#474747", ink: "#efefef", soft: "#9c9c9c", free: "#333333", other: "#6b6b6b", blue: "#338ced", wash: "#1b2b3e", orange: "#e76624", warm: "#3a251a" },
};

// ns per allocation, in the order of NAMES: the middle result of five `cargo bench` runs.
const NAMES = ["FastAlloc", "mimalloc", "jemalloc", "system"];
const TITLES = ["Allocate + free, 64 B", "Build, then drop 100k", "Random replace, ≤ 1 KiB", "Random replace, ≤ 64 KiB", "8 threads, random replace", "Producer / consumer", "8 threads trading buffers", "Large buffers, ≤ 4 MiB", "Growing to 16 MiB (µs)"];
const BENCH = {
  macos: { title: "macOS, Apple M1 Pro", system: "macOS malloc", rows: [[7.8, 7.4, 11.7, 31.6], [8.2, 13.8, 25.5, 25.0], [19.0, 18.4, 25.4, 100.1], [21.5, 32.8, 61.5, 85.5], [3.9, 4.2, 5.1, 31.9], [9.5, 12.8, 16.5, 14.8], [5.2, 24.6, 5.7, 33.4], [86.0, 437, 222.5, 124.5], [48.1, 48.7, 102.0, 55.9]] },
  linux: { title: "Linux (ARM64, in Docker), Apple M1 Pro", system: "glibc malloc", rows: [[6.6, 12.8, 9.4, 10.9], [9.9, 20.4, 21.8, 43.9], [23.4, 27.4, 26.9, 54.9], [26.7, 40.9, 87.3, 92.4], [5.2, 5.6, 5.8, 8.8], [24.0, 19.8, 41.5, 60.8], [8.9, 27.9, 9.3, 53.2], [103.8, 337, 255, 327], [33.2, 285.1, 294.8, 20.2]] },
};

const esc = (s) => String(s).replace(/&/g, "&amp;").replace(/</g, "&lt;");
const mono = `font-family="ui-monospace, SFMono-Regular, Menlo, Consolas, monospace"`;

/** Drawing helpers bound to a theme. */
function pen(t) {
  const text = (x, y, s, { size = 14, fill = t.ink, weight = 400, anchor = "start", code = false } = {}) =>
    `<text x="${x}" y="${y}" font-size="${size}" fill="${fill}" font-weight="${weight}" text-anchor="${anchor}" ${code ? mono : ""}>${esc(s)}</text>`;
  const rect = (x, y, w, h, fill, { r = 4, stroke = "none" } = {}) =>
    `<rect x="${x}" y="${y}" width="${w}" height="${h}" rx="${r}" fill="${fill}" stroke="${stroke}" stroke-width="1.5"/>`;
  const arrow = (d, color = t.soft) =>
    `<path d="${d}" fill="none" stroke="${color}" stroke-width="2" stroke-linecap="round" marker-end="url(#${color === t.blue ? "blue" : color === t.orange ? "orange" : "soft"})"/>`;
  /** A box with a title and smaller lines under it. */
  const card = (x, y, w, h, title, lines = [], { fill = t.bg, stroke = t.line } = {}) =>
    rect(x, y, w, h, fill, { r: 10, stroke }) +
    text(x + w / 2, y + 27, title, { size: 15, weight: 600, anchor: "middle" }) +
    lines.map((l, i) => text(x + w / 2, y + 48 + i * 18, l, { size: 13, fill: t.soft, anchor: "middle" })).join("");
  return { text, rect, arrow, card };
}

function svg(t, height, label, body) {
  const head = (id, color) =>
    `<marker id="${id}" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="5.5" markerHeight="5.5" orient="auto-start-reverse"><path d="M0 0L10 5L0 10z" fill="${color}"/></marker>`;
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${W} ${height}" width="${W}" height="${height}" role="img" aria-label="${esc(label)}" font-family="system-ui, -apple-system, 'Segoe UI', sans-serif">
<defs>${head("soft", t.soft)}${head("blue", t.blue)}${head("orange", t.orange)}</defs>
<rect x="0.75" y="0.75" width="${W - 1.5}" height="${height - 1.5}" rx="14" fill="${t.bg}" stroke="${t.line}"/>
${body}
</svg>
`;
}

function banner(t) {
  const { text, rect, arrow } = pen(t);
  let s = text(W / 2, 92, "heapstash", { size: 64, weight: 700, anchor: "middle" });
  s += text(W / 2, 128, "A fast memory allocator for Rust, built from scratch", { size: 19, fill: t.soft, anchor: "middle" });
  // Memory as a row of blocks, with the free ones linked into a list.
  const widths = [70, 54, 90, 40, 76, 60, 104, 48, 82, 56];
  const free = new Set([1, 4, 6, 8]);
  let x = (W - widths.reduce((a, b) => a + b + 4, -4)) / 2;
  const middles = [];
  widths.forEach((w, i) => {
    s += rect(x, 192, w, 36, free.has(i) ? t.free : t.blue, { r: 6 });
    if (free.has(i)) middles.push(x + w / 2);
    x += w + 4;
  });
  for (let i = 0; i + 1 < middles.length; i++) {
    const [a, b] = [middles[i] + 5, middles[i + 1] - 5];
    s += arrow(`M${a} 188C${a + 12} 156 ${b - 12} 156 ${b} 186`);
  }
  return svg(t, 256, "heapstash: a fast memory allocator for Rust, built from scratch", s);
}

/** The exact steps printed by `cargo run --example demo`. */
function freeList(t) {
  const { text, rect, arrow } = pen(t);
  const steps = [
    ["Start", "One big free block", [], [[0, 1024]]],
    ["Allocate A, B, C", "Each is split off the front", [["A", 0], ["B", 112], ["C", 224]], [[336, 1024]]],
    ["Free A", "A joins the list", [["B", 112], ["C", 224]], [[0, 112], [336, 1024]]],
    ["Free C", "C merges with the space after it", [["B", 112]], [[0, 112], [224, 1024]]],
    ["Free B", "B merges with both sides", [], [[0, 1024]]],
  ];
  const X = 290, scale = 550 / 1024, row = 84;
  let s = text(32, 42, "How a free list works", { size: 20, weight: 600 });
  s += rect(X, 29, 14, 14, t.blue, { r: 3 }) + text(X + 21, 41, "In use", { size: 13, fill: t.soft });
  s += rect(X + 84, 29, 14, 14, t.free, { r: 3, stroke: t.line }) + text(X + 105, 41, "Free", { size: 13, fill: t.soft });
  s += arrow(`M${X + 156} 36H${X + 186}`, t.orange) + text(X + 196, 41, "Link to the next free block", { size: 13, fill: t.soft });
  steps.forEach(([name, note, used, free], i) => {
    const y = 84 + i * row;
    s += text(32, y + 16, `${i + 1}. ${name}`, { size: 15, weight: 600 }) + text(32, y + 36, note, { size: 13, fill: t.soft });
    for (const [label, at] of used) {
      s += rect(X + at * scale, y, 112 * scale - 2, 36, t.blue);
      s += text(X + (at + 56) * scale - 1, y + 23, label, { weight: 600, fill: "#ffffff", anchor: "middle" });
    }
    for (const [from, to] of free) {
      s += rect(X + from * scale, y, (to - from) * scale - 2, 36, t.free);
      s += text(X + ((from + to) / 2) * scale - 1, y + 23, to - from, { size: 13, anchor: "middle" });
    }
    if (free.length === 2) {
      const [a, b] = [X + 56 * scale, X + (free[1][0] + 60) * scale];
      s += arrow(`M${a} ${y - 3}C${a + 20} ${y - 26} ${b - 20} ${y - 26} ${b} ${y - 5}`, t.orange);
    }
  });
  const y = 84 + 5 * row - 20;
  s += text(X, y, "0", { size: 12, fill: t.soft }) + text(X + 550, y, "1,024 bytes", { size: 12, fill: t.soft, anchor: "end" });
  return svg(t, y + 24, "A 1,024-byte memory region as blocks A, B and C are allocated and freed, with neighbouring free blocks merging", s);
}

function request(t) {
  const { text, rect, arrow, card } = pen(t);
  const blue = { fill: t.wash, stroke: t.blue }, warm = { fill: t.warm, stroke: t.orange };
  let s = text(32, 42, "Where your memory comes from", { size: 20, weight: 600 });
  s += card(330, 66, 220, 64, "Your code", ["Vec, String, Box, HashMap…"]);
  s += arrow("M330 98H210V164") + text(198, 150, "256 KiB or less", { size: 13, anchor: "end" });
  s += arrow("M550 98H710V164") + text(722, 150, "Over 256 KiB", { size: 13 });
  s += card(40, 170, 480, 86, "1. This thread's own free list", ["Take the first block of the right size.", "No locks and no atomic operations. This is the usual case."], blue);
  s += arrow("M280 256V290") + text(292, 279, "List empty", { size: 13, fill: t.soft });
  s += card(40, 296, 480, 86, "2. Blocks already freed", ["Reuse blocks this thread freed for other threads,", "then collect its own blocks that other threads gave back."]);
  s += arrow("M280 382V416") + text(292, 405, "Still none", { size: 13, fill: t.soft });
  s += card(40, 422, 480, 68, "3. A new page", ["Cut a fresh page into equal blocks."]);
  s += arrow("M520 456H574") + card(580, 422, 260, 68, "Shared cache", ["Kept briefly for reuse"], warm);
  s += arrow("M710 238V416");
  s += card(580, 170, 260, 68, "Its own mapping", ["No size classes involved"]);
  s += arrow("M710 490V524") + text(722, 513, "Cache has no match", { size: 13, fill: t.soft });
  s += card(580, 530, 260, 64, "Operating system", ["mmap"]);
  s += rect(40, 541, 14, 14, t.wash, { r: 3, stroke: t.blue }) + text(62, 553, "Fastest: private to the thread", { size: 13, fill: t.soft });
  s += rect(40, 567, 14, 14, t.warm, { r: 3, stroke: t.orange }) + text(62, 579, "Shared between threads, behind a short lock", { size: 13, fill: t.soft });
  return svg(t, 622, "How a request is served: the thread's own free list first, then freed blocks, then a new page, then the shared cache, then the operating system", s);
}

function layout(t) {
  const { text, rect, arrow } = pen(t);
  const X = 32, full = W - 64;
  const zoom = (x1, x2, y1, y2) => `<path d="M${x1} ${y1}L${X} ${y2}H${X + full}L${x2} ${y1}z" fill="${t.blue}" opacity="0.1"/>`;
  let s = text(X, 42, "Inside a segment", { size: 20, weight: 600 });
  s += text(X, 80, "Segment: 4 MiB", { size: 15, weight: 600 }) + text(X + full, 80, "128 pages of 32 KiB (fewer, larger ones for blocks over 4 KiB)", { size: 13, fill: t.soft, anchor: "end" });
  const step = full / 64;
  for (let i = 0; i < 128; i++) {
    const on = i === 74;
    s += rect(X + (i % 64) * step, 92 + (i >> 6) * 26, step - 2, 24, on ? t.blue : i === 0 ? t.orange : t.free, { r: 3 });
  }
  const px = X + 10 * step;
  s += zoom(px, px + step - 2, 143, 210);
  s += text(X, 200, "Page: 32 KiB", { size: 15, weight: 600 }) + text(X + full, 200, "Every block in a page is the same size", { size: 13, fill: t.soft, anchor: "end" });
  const used = [0, 1, 3, 4, 6, 8, 9], w = full / 12;
  for (let i = 0; i < 12; i++) s += rect(X + i * w, 212, w - 2, 40, used.includes(i) ? t.blue : t.free);
  const mid = (i) => X + i * w + w / 2;
  for (const [a, b] of [[2, 5], [5, 7], [7, 10], [10, 11]]) {
    s += arrow(`M${mid(a) + 6} 256C${mid(a) + 20} 288 ${mid(b) - 20} 288 ${mid(b) - 6} 257`, t.orange);
  }
  s += text(X, 318, "A free block stores the link to the next one inside itself, so the list takes no extra memory.", { size: 14 });
  const key = (x, color, label) => rect(x, 340, 14, 14, color, { r: 3, stroke: color === t.free ? t.line : "none" }) + text(x + 21, 352, label, { size: 13, fill: t.soft });
  s += key(X, t.blue, "In use") + key(X + 90, t.free, "Free") + key(X + 168, t.orange, "First page, which also holds the bookkeeping");
  return svg(t, 378, "A 4 MiB segment divided into pages, and one page divided into equal blocks linked into a free list", s);
}

function threads(t) {
  const { text, rect, arrow, card } = pen(t);
  let s = text(32, 42, "When one thread frees another thread's memory", { size: 20, weight: 600 });
  s += rect(32, 66, 330, 262, "none", { r: 12, stroke: t.line }) + text(52, 94, "Thread A", { size: 16, weight: 600 });
  s += rect(518, 66, 330, 262, "none", { r: 12, stroke: t.line }) + text(538, 94, "Thread B", { size: 16, weight: 600 });
  s += card(52, 112, 290, 68, "A's pages", ["A allocates a block here"], { fill: t.wash, stroke: t.blue });
  s += card(52, 240, 290, 68, "A's return stack", ["Lock-free: blocks coming home"], { fill: t.warm, stroke: t.orange });
  s += card(538, 112, 290, 68, "B is done with the block", ["B frees it"]);
  s += card(538, 240, 290, 68, "B's stash", ["B reuses these blocks itself"], { fill: t.wash, stroke: t.blue });
  s += arrow("M342 146H532", t.blue) + text(440, 136, "1. A sends it to B", { size: 13, anchor: "middle" });
  s += arrow("M683 180V234", t.blue) + text(695, 212, "2. Kept close by", { size: 13 });
  s += arrow("M538 274H348", t.orange) + text(440, 264, "3. Stash full:", { size: 13, anchor: "middle" }) + text(440, 294, "sent back", { size: 13, anchor: "middle" });
  s += arrow("M197 240V186", t.orange) + text(209, 217, "4. Collected by A", { size: 13 });
  s += text(32, 358, "Blocks over 1 KiB skip the stash and go straight back to their owner.", { size: 13, fill: t.soft });
  return svg(t, 382, "Thread B keeps blocks it freed for thread A in a stash and reuses them; when the stash is full they return to A through a lock-free stack", s);
}

function bench(t, { title, system, rows }) {
  const { text, rect } = pen(t);
  const cols = 3, pw = 264, ph = 142, bar = 116;
  let s = text(32, 42, title, { size: 20, weight: 600 });
  s += text(W - 32, 42, "Shorter bar = faster", { size: 18, weight: 700, anchor: "end" });
  s += text(32, 64, "Time in nanoseconds per allocation, except where marked µs. Each chart has its own scale.", { size: 13, fill: t.soft });
  rows.forEach((row, i) => {
    const x = 32 + (i % cols) * (pw + 12), y = 100 + Math.floor(i / cols) * ph, max = Math.max(...row), best = Math.min(...row);
    s += text(x, y, TITLES[i], { size: 14, weight: 600 });
    row.forEach((v, j) => {
      const by = y + 14 + j * 24, w = Math.max((v / max) * bar, 5), mine = j === 0;
      const name = j === 3 ? system : NAMES[j];
      s += text(x + 92, by + 12, name, { size: 12, fill: mine ? t.ink : t.soft, weight: mine ? 600 : 400, anchor: "end" });
      s += `<path d="M${x + 100} ${by}h${(w - 4).toFixed(1)}q4 0 4 4v8q0 4 -4 4h-${(w - 4).toFixed(1)}z" fill="${mine ? t.blue : t.other}"/>`;
      const value = v >= 100 ? String(Math.round(v)) : v.toFixed(1);
      s += text(x + 106 + w, by + 12, value, { size: 12, weight: mine ? 600 : 400 });
      if (v === best) s += text(x + 112 + w + value.length * 7, by + 12, "✓ fastest", { size: 12, weight: 600 });
    });
  });
  return svg(t, 100 + 3 * ph, `Benchmark results on ${title}: FastAlloc, mimalloc, jemalloc and ${system}`, s);
}

const IMAGES = { banner, "free-list": freeList, request, segment: layout, threads, "bench-macos": (t) => bench(t, BENCH.macos), "bench-linux": (t) => bench(t, BENCH.linux) };
for (const [name, draw] of Object.entries(IMAGES)) {
  for (const [mode, theme] of Object.entries(THEMES)) writeFileSync(new URL(`${name}-${mode}.svg`, OUT), draw(theme));
}
