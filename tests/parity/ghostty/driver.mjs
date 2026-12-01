// Ghostty reference driver for the parity oracle (see tests/parity/README.md).
//
//   node driver.mjs <ghostty-vt.wasm>
//
// Runs Ghostty's own VT core as a reference terminal: the `@wterm/ghostty`
// npm package compiles the released Ghostty v1.3.1 source (`Terminal`,
// `Screen`, the stream parser) to WebAssembly behind a small export layer.
// The wasm is fetched and checked by scripts/parity-oracle.sh; nothing of it
// is vendored or linked into noa.
//
// Line protocol on stdin/stdout, one case at a time:
//   in:  `<cols> <rows> <input as hex>`
//   out: one `R <cell> <cell> ...` line per row of the active screen, then
//        `C <cursor row> <cursor column>` (0-based, screen-absolute), then
//        `W <wrap flags of each row, one digit each>` (bit 0: the row
//        wrapped into the next, bit 1: it continues the previous), then
//        `P <every reply the terminal wrote, as hex>`, then `E`.
// A cell is `<codepoints>/<fg>/<bg>/<flags>/<width>/<ul style>/<ul colour>`:
// codepoints are hex joined with `+` (`0` for a never-written cell), fg/bg
// are `rrggbb` as the core resolved them, flags is the export layer's style
// bit set, width the cell's column width (0 for the spacer behind a wide
// character), the underline style is the core's enum (0 none, 1 single,
// 2 double, 3 curly, 4 dotted, 5 dashed) and the underline colour is
// `rrggbb`, or `-` when the cell has none set.
// On a failure it prints `X <message>` instead of the case and continues.
//
// Colours come back resolved to RGB (and a default colour as zero with its
// "explicit" bit clear), so the terminal is configured with sentinel
// colours that no SGR sequence in the corpus produces for the 16 base
// palette entries, which the Rust side (src/ghostty.rs) maps back to
// palette indices.

import fs from 'node:fs';
import readline from 'node:readline';

// Keep in lockstep with src/ghostty.rs.
const FG_DEFAULT = 0x0c0d0e;
const BG_DEFAULT = 0x0e0d0c;
const CURSOR = 0x0d0c0e;
const PALETTE_BASE = 0x0a0b00; // entry n is PALETTE_BASE + n + 1
const CELL_SIZE = 20; // get_viewport_v2

const wasmPath = process.argv[2];
if (!wasmPath) {
  process.stderr.write('usage: node driver.mjs <ghostty-vt.wasm>\n');
  process.exit(2);
}

// Every case gets a fresh instance, so one case can never depend on the
// previous one through state the export layer keeps outside the terminal
// (for example reused, uncleared wasm memory).
const module = await WebAssembly.compile(fs.readFileSync(wasmPath));
const quiet = process.env.NOA_PARITY_GHOSTTY_LOG !== '1';
let memory;
let x;

async function freshInstance() {
  const instance = await WebAssembly.instantiate(module, {
    env: {
      log: (ptr, len) => {
        if (quiet) return;
        const text = new TextDecoder().decode(new Uint8Array(memory.buffer, ptr, len));
        process.stderr.write(`ghostty: ${text}\n`);
      },
    },
  });
  x = instance.exports;
  memory = x.memory;
}

const hex = (bytes) => Buffer.from(bytes).toString('hex');
const rgb = (u8, at) => ((u8[at] << 16) | (u8[at + 1] << 8) | u8[at + 2]).toString(16).padStart(6, '0');

function alloc(len) {
  const ptr = x.alloc_buffer(len);
  if (!ptr) throw new Error(`alloc_buffer(${len}) failed`);
  return ptr;
}

function newTerminal(cols, rows) {
  // init(cols, rows, scrollback, default fg, default bg, image storage limit)
  const term = x.init(cols, rows, 1000, FG_DEFAULT, BG_DEFAULT, 0);
  if (!term) throw new Error('init failed');
  // set_theme_colors: fg, bg, cursor, then the 16 base palette entries.
  const colors = [FG_DEFAULT, BG_DEFAULT, CURSOR];
  for (let n = 0; n < 16; n++) colors.push(PALETTE_BASE + n + 1);
  const ptr = alloc(colors.length * 4);
  const view = new DataView(memory.buffer);
  colors.forEach((value, i) => view.setUint32(ptr + 4 * i, value, true));
  x.set_theme_colors(term, ptr, 1);
  x.free_buffer(ptr, colors.length * 4);
  return term;
}

function write(term, bytes) {
  if (bytes.length === 0) return;
  const ptr = alloc(bytes.length);
  new Uint8Array(memory.buffer, ptr, bytes.length).set(bytes);
  x.write(term, ptr, bytes.length);
  x.free_buffer(ptr, bytes.length);
}

function readReplies(term) {
  const out = [];
  const cap = 4096;
  const buf = alloc(cap);
  try {
    for (;;) {
      const len = x.read_response(term, buf, cap);
      if (len <= 0) break;
      out.push(...new Uint8Array(memory.buffer, buf, len));
    }
  } finally {
    x.free_buffer(buf, cap);
  }
  return out;
}

function grapheme(term, row, col) {
  const cap = 256;
  const buf = alloc(cap);
  try {
    const len = x.get_viewport_grapheme(term, row, col, buf, cap);
    if (len < 0) throw new Error(`grapheme lookup failed at ${row},${col}`);
    return Array.from(Buffer.from(new Uint8Array(memory.buffer, buf, len)).toString('utf8')).map((c) =>
      c.codePointAt(0),
    );
  } finally {
    x.free_buffer(buf, cap);
  }
}

function runCase(cols, rows, input) {
  const term = newTerminal(cols, rows);
  try {
    write(term, input);
    // Replies are collected after the whole input, like the noa side
    // (Terminal::take_pending_writes) and the xterm child.
    const replies = readReplies(term);
    x.update(term);
    const count = cols * rows;
    const buf = alloc(count * CELL_SIZE);
    const lines = [];
    try {
      if (x.get_viewport_v2(term, buf) < 0) throw new Error('get_viewport_v2 failed');
      const u8 = new Uint8Array(memory.buffer, buf, count * CELL_SIZE).slice();
      const view = new DataView(u8.buffer);
      for (let row = 0; row < rows; row++) {
        const cells = [];
        for (let col = 0; col < cols; col++) {
          const at = (row * cols + col) * CELL_SIZE;
          const codepoint = view.getUint32(at, true);
          const colorFlags = u8[at + 12];
          const hasGrapheme = (u8[at + 13] & 1) !== 0;
          let cps = [codepoint];
          if (hasGrapheme) {
            const text = grapheme(term, row, col);
            if (text.length > 0) cps = text;
          }
          cells.push(
            [
              cps.map((cp) => cp.toString(16)).join('+'),
              colorFlags & 1 ? rgb(u8, at + 4) : '-',
              colorFlags & 2 ? rgb(u8, at + 7) : '-',
              u8[at + 10],
              u8[at + 11],
              u8[at + 16],
              colorFlags & 4 ? rgb(u8, at + 17) : '-',
            ].join('/'),
          );
        }
        lines.push(`R ${cells.join(' ')}`);
      }
    } finally {
      x.free_buffer(buf, count * CELL_SIZE);
    }
    const wraps = [];
    for (let row = 0; row < rows; row++) wraps.push(Math.max(0, x.get_row_wraps(term, row)) & 3);
    lines.push(`C ${x.get_cursor_row(term)} ${x.get_cursor_col(term)}`);
    lines.push(`W ${wraps.join('')}`);
    lines.push(`P ${hex(replies)}`);
    lines.push('E');
    return lines.join('\n');
  } finally {
    x.deinit(term);
  }
}

const rl = readline.createInterface({ input: process.stdin, terminal: false });
for await (const line of rl) {
  if (line.trim() === '') continue;
  let out;
  try {
    const [cols, rows, data = ''] = line.split(' ');
    const c = Number(cols);
    const r = Number(rows);
    if (!(c > 0 && r > 0) || !/^([0-9a-f]{2})*$/.test(data)) throw new Error(`bad request \`${line}\``);
    await freshInstance();
    out = runCase(c, r, Buffer.from(data, 'hex'));
  } catch (err) {
    out = `X ${String(err && err.message ? err.message : err).replace(/\n/g, ' ')}`;
  }
  process.stdout.write(`${out}\n`);
}
