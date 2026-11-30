// Ghostty reference driver for the parity oracle (see tests/parity/README.md).
//
//   node driver.mjs <ghostty-vt.wasm>
//
// Runs Ghostty's own VT core, compiled to WebAssembly by the `ghostty-web`
// npm package, as a reference terminal. The wasm is fetched and checked by
// scripts/parity-oracle.sh; nothing of it is vendored or linked into noa.
//
// Line protocol on stdin/stdout, one case at a time:
//   in:  `<cols> <rows> <input as hex>`
//   out: one `R <cell> <cell> ...` line per row of the active screen, then
//        `P <every reply the terminal wrote, as hex>`, then `E`.
// A cell is `<codepoints>/<fg>/<bg>/<flags>/<width>`: codepoints are hex
// joined with `+` (`0` for a never-written cell), fg/bg are `rrggbb` as the
// core resolved them, flags is the core's style bit set, width the cell's
// column width (0 for the spacer behind a wide character).
// On a failure it prints `X <message>` instead of the case and continues.
//
// Colours come back resolved to RGB, so the terminal is configured with
// sentinel colours that no SGR sequence in the corpus produces: the default
// foreground and background and the 16 base palette entries. The Rust side
// (src/ghostty.rs) maps them back to `default` and palette indices.

import fs from 'node:fs';
import readline from 'node:readline';

// Keep in lockstep with src/ghostty.rs.
const FG_DEFAULT = 0x0c0d0e;
const BG_DEFAULT = 0x0e0d0c;
const PALETTE_BASE = 0x0a0b00; // entry n is PALETTE_BASE + n + 1
const CELL_SIZE = 16;

const wasmPath = process.argv[2];
if (!wasmPath) {
  process.stderr.write('usage: node driver.mjs <ghostty-vt.wasm>\n');
  process.exit(2);
}

// Every case gets a fresh instance: terminals created one after another in
// the same instance were seen to share state (cells of an earlier case showed
// up in a later one), and one case must never depend on the previous.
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

function newTerminal(cols, rows) {
  // ghostty_terminal_config_t: scrollback limit, fg, bg, cursor colour,
  // then 16 palette entries, all u32 (0 = keep the built-in default).
  const size = 4 * (4 + 16);
  const cfg = x.ghostty_wasm_alloc_u8_array(size);
  const view = new DataView(memory.buffer);
  const fields = [1000, FG_DEFAULT, BG_DEFAULT, 0];
  for (let n = 0; n < 16; n++) fields.push(PALETTE_BASE + n + 1);
  fields.forEach((value, i) => view.setUint32(cfg + 4 * i, value, true));
  const term = x.ghostty_terminal_new_with_config(cols, rows, cfg);
  x.ghostty_wasm_free_u8_array(cfg, size);
  if (!term) throw new Error('ghostty_terminal_new_with_config failed');
  return term;
}

function write(term, bytes) {
  if (bytes.length === 0) return;
  const ptr = x.ghostty_wasm_alloc_u8_array(bytes.length);
  new Uint8Array(memory.buffer, ptr, bytes.length).set(bytes);
  x.ghostty_terminal_write(term, ptr, bytes.length);
  x.ghostty_wasm_free_u8_array(ptr, bytes.length);
}

function readReplies(term) {
  const out = [];
  const cap = 4096;
  const buf = x.ghostty_wasm_alloc_u8_array(cap);
  try {
    while (x.ghostty_terminal_has_response(term)) {
      const len = x.ghostty_terminal_read_response(term, buf, cap);
      if (len <= 0) break;
      out.push(...new Uint8Array(memory.buffer, buf, len));
    }
  } finally {
    x.ghostty_wasm_free_u8_array(buf, cap);
  }
  return out;
}

function grapheme(term, row, col) {
  const cap = 32;
  const buf = x.ghostty_wasm_alloc_u8_array(cap * 4);
  try {
    const len = x.ghostty_render_state_get_grapheme(term, row, col, buf, cap);
    if (len < 0) throw new Error(`grapheme lookup failed at ${row},${col}`);
    return Array.from(new Uint32Array(memory.buffer, buf, len));
  } finally {
    x.ghostty_wasm_free_u8_array(buf, cap * 4);
  }
}

function runCase(cols, rows, input) {
  const term = newTerminal(cols, rows);
  try {
    write(term, input);
    // Replies are collected after the whole input, like the noa side
    // (Terminal::take_pending_writes) and the xterm child.
    const replies = readReplies(term);
    x.ghostty_render_state_update(term);
    const count = cols * rows;
    const buf = x.ghostty_wasm_alloc_u8_array(count * CELL_SIZE);
    const lines = [];
    try {
      if (x.ghostty_render_state_get_viewport(term, buf, count) < 0) {
        throw new Error('ghostty_render_state_get_viewport failed');
      }
      const u8 = new Uint8Array(memory.buffer, buf, count * CELL_SIZE).slice();
      const view = new DataView(u8.buffer);
      for (let row = 0; row < rows; row++) {
        const cells = [];
        for (let col = 0; col < cols; col++) {
          const at = (row * cols + col) * CELL_SIZE;
          const codepoint = view.getUint32(at, true);
          const extra = u8[at + 14];
          const cps = extra > 0 ? grapheme(term, row, col) : [codepoint];
          cells.push(
            [cps.map((cp) => cp.toString(16)).join('+'), rgb(u8, at + 4), rgb(u8, at + 7), u8[at + 10], u8[at + 11]].join('/'),
          );
        }
        lines.push(`R ${cells.join(' ')}`);
      }
    } finally {
      x.ghostty_wasm_free_u8_array(buf, count * CELL_SIZE);
    }
    lines.push(`P ${hex(replies)}`);
    lines.push('E');
    return lines.join('\n');
  } finally {
    x.ghostty_terminal_free(term);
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
