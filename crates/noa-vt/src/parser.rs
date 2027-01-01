//! The byte-driven DEC ANSI parser DFA.
//!
//! Ported from the semantics of Ghostty's `terminal/Parser.zig` +
//! `parse_table.zig` (itself the vt100.net / Paul Williams state machine).
//! `advance` is fed one byte at a time and emits zero or more [`Action`]s via
//! a sink closure (a byte can produce an exit action + a transition action).
//!
//! UTF-8 scalars for the `Print` path are decoded inline in the ground state
//! (Ghostty keeps a dedicated UTF-8 fast path in `stream.zig`); escape/CSI/OSC
//! control bytes are 7-bit ASCII.

use crate::action::{Action, OscTerminator};
use crate::csi::{Csi, DcsPayload, Esc, Intermediates, MAX_PARAMS, Params, Separators};
use crate::state::State;

/// Ghostty 1.4.0's OSC limits (`osc.Parser.MAX_BUF` / `MAX_ALLOCATING_BUF`),
/// counted after the `N;` that starts the payload: 2 KiB for most OSCs, and
/// 8 MiB for those that carry bulk data ([`ALLOCATING_OSCS`]). An OSC over
/// its limit is discarded whole. The buffer grows on demand.
const MAX_OSC_BYTES: usize = 2048;
pub(crate) const MAX_ALLOCATING_OSC_BYTES: usize = 8 * (1 << 20);
/// The OSCs Ghostty gives the larger limit: clipboard (52), Kitty text
/// sizing (66), drag and drop (72), notifications (99), Kitty clipboard
/// (5522) and program status (7501); and program resume (7577), whose
/// 64-argument reports outgrow 2 KiB.
const ALLOCATING_OSCS: [&[u8]; 7] = [b"52", b"66", b"72", b"99", b"5522", b"7501", b"7577"];
const OSCS_NO_REPAINT_RESTORES: [&[u8]; 3] = [b"52;", b"1337;", b"5522;"];
/// DCS now carries SIXEL image data in addition to small query protocols.
/// Overflow still drops the unterminated payload, but the cap must be large
/// enough for ordinary CLI-generated images.
pub(crate) const MAX_DCS_BYTES: usize = 8 * (1 << 20); // 8 MiB
/// Ghostty 1.4.0's Kitty-graphics cap (`apc.Protocol.defaultMaxBytes`):
/// payloads carry whole base64 images, so the data after the first `;` may
/// reach 65 MiB. Overflow discards the APC unrun and unanswered, as Ghostty
/// does.
pub(crate) const MAX_APC_BYTES: usize = 65 * (1 << 20);
/// Cap on the control keys before the first `;`. Ghostty never stores them
/// (each value goes through an 11-byte buffer); a full key set is a few
/// hundred bytes, so a longer control section is discarded like an
/// over-limit payload.
pub(crate) const MAX_APC_CONTROL_BYTES: usize = 4096;
/// Ghostty 1.4.0's Glyph Protocol cap (`apc.Protocol.defaultMaxBytes`) on the
/// data after `25a1;`: one base64 glyph outline.
pub(crate) const MAX_GLYPH_APC_BYTES: usize = 1 << 20;

/// The from-scratch VT parser. Cheap to construct; holds only small buffers.
pub struct Parser {
    state: State,
    params: Params,
    sep_colon: Separators,
    intermediates: Intermediates,
    private: u8,
    osc: Vec<u8>,
    osc_overflow: bool,
    /// The buffer length the OSC may reach, set once its first `;` is in.
    osc_limit: Option<usize>,
    /// The OSC being captured ended with BEL.
    osc_bel: bool,
    dcs: Vec<u8>,
    dcs_overflow: bool,
    apc: Vec<u8>,
    apc_overflow: bool,
    /// Index in `apc` just past the first `;`, where the payload starts.
    apc_data_start: Option<usize>,
    /// The CSI parameter in flight has digits. A parameter opened by a
    /// separator and never given one (the trailing `;` of `CSI 1 ; m`) is
    /// dropped at dispatch, as Ghostty v1.3.1 does: `CSI 1 ; m` is bold,
    /// not bold then reset.
    param_digits: bool,
    utf8_acc: u32,
    utf8_rem: u8,
    utf8_min: u32,
    /// UTF-8 continuation bytes still expected inside a string payload
    /// (OSC/DCS/APC/SOS/PM). While nonzero, byte `0x9c` is payload data —
    /// a continuation byte (e.g. the third byte of `作`/`検`) — not 8-bit ST.
    /// Without this, a Japanese OSC title terminates mid-scalar and its tail
    /// prints into the grid at the cursor.
    string_utf8_rem: u8,
    strings_no_repaint_restores: u64,
    discarded_strings_no_repaint_restores: u64,
    escape_ended_a_string_no_repaint_restores: bool,
}

impl Default for Parser {
    fn default() -> Self {
        Self::new()
    }
}

impl Parser {
    pub fn new() -> Self {
        Self {
            state: State::Ground,
            params: Params::default(),
            sep_colon: Separators::default(),
            intermediates: Intermediates::default(),
            private: 0,
            osc: Vec::new(),
            osc_overflow: false,
            osc_limit: None,
            osc_bel: false,
            dcs: Vec::new(),
            dcs_overflow: false,
            apc: Vec::new(),
            apc_overflow: false,
            apc_data_start: None,
            param_digits: false,
            utf8_acc: 0,
            utf8_rem: 0,
            utf8_min: 0,
            string_utf8_rem: 0,
            strings_no_repaint_restores: 0,
            discarded_strings_no_repaint_restores: 0,
            escape_ended_a_string_no_repaint_restores: false,
        }
    }

    /// The current DFA state (primarily for tests / introspection).
    pub fn state(&self) -> State {
        self.state
    }

    /// Test-only: heap capacity currently held by the OSC accumulation buffer.
    #[cfg(test)]
    pub(crate) fn osc_buffer_capacity(&self) -> usize {
        self.osc.capacity()
    }

    /// True when the next byte takes the plain ground path (no UTF-8
    /// continuation pending), i.e. a printable-ASCII byte maps 1:1 onto
    /// `Action::Print`. Lets `Stream::feed` batch runs of plain text past
    /// the per-byte DFA dispatch.
    pub fn in_ground_plain(&self) -> bool {
        self.state == State::Ground && self.utf8_rem == 0
    }

    /// Reconstruct the bytes that have been consumed without completing a
    /// parser action. Replaying this suffix after a terminal snapshot lets a
    /// fresh parser meet the next live byte at the same DFA boundary.
    ///
    /// An overflowed string cannot be reconstructed faithfully because its
    /// discarded payload affects the eventual dispatch. Callers must wait for
    /// that string to terminate instead of attaching at that boundary.
    pub(crate) fn pending_bytes(&self) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        match self.state {
            State::Ground => {
                append_pending_utf8(&mut bytes, self.utf8_acc, self.utf8_rem, self.utf8_min)
            }
            State::Escape => bytes.push(0x1b),
            State::EscapeIntermediate => {
                bytes.push(0x1b);
                bytes.extend_from_slice(self.intermediates.as_slice());
            }
            State::CsiEntry => bytes.extend_from_slice(b"\x1b["),
            State::CsiParam | State::CsiIntermediate => {
                bytes.extend_from_slice(b"\x1b[");
                if self.private != 0 {
                    bytes.push(self.private);
                }
                for (index, param) in self.params.as_slice().iter().enumerate() {
                    if index > 0 {
                        bytes.push(if self.sep_colon.is_colon(index - 1) {
                            b':'
                        } else {
                            b';'
                        });
                    }
                    bytes.extend_from_slice(param.to_string().as_bytes());
                }
                if self.state == State::CsiIntermediate {
                    bytes.extend_from_slice(self.intermediates.as_slice());
                }
            }
            State::CsiIgnore => bytes.extend_from_slice(b"\x1b[??"),
            State::DcsPassthrough | State::DcsEscape => {
                if self.dcs_overflow {
                    return None;
                }
                bytes.extend_from_slice(b"\x1bP");
                bytes.extend_from_slice(&self.dcs);
                if self.state == State::DcsEscape {
                    bytes.push(0x1b);
                }
            }
            State::OscString => {
                if self.osc_overflow {
                    return None;
                }
                bytes.extend_from_slice(b"\x1b]");
                bytes.extend_from_slice(&self.osc);
            }
            State::SosPmApcString => {
                bytes.extend_from_slice(b"\x1bX");
                append_string_utf8_lead(&mut bytes, self.string_utf8_rem);
            }
            State::ApcString | State::ApcEscape => {
                if self.apc_overflow {
                    return None;
                }
                bytes.extend_from_slice(b"\x1b_");
                bytes.extend_from_slice(&self.apc);
                if !captures_apc(&self.apc) {
                    // Any other APC keeps only the bytes that told it apart.
                    // After them, an ASCII byte (not kept) resets the UTF-8
                    // state they may have opened, and a lead byte restores
                    // the real one.
                    bytes.push(b'X');
                    append_string_utf8_lead(&mut bytes, self.string_utf8_rem);
                }
                if self.state == State::ApcEscape {
                    bytes.push(0x1b);
                }
            }
        }
        Some(bytes)
    }

    pub(crate) fn strings_no_repaint_restores(&self) -> u64 {
        self.strings_no_repaint_restores
    }

    pub(crate) fn ends_of_strings_no_repaint_restores(&self) -> u64 {
        self.strings_no_repaint_restores() + self.discarded_strings_no_repaint_restores
    }

    pub(crate) fn may_be_inside_a_string_no_repaint_restores(&self) -> bool {
        match self.state {
            State::Escape
            | State::DcsPassthrough
            | State::DcsEscape
            | State::ApcString
            | State::ApcEscape => true,
            State::OscString => {
                !self.osc_overflow
                    && OSCS_NO_REPAINT_RESTORES
                        .iter()
                        .any(|start| start.starts_with(&self.osc) || self.osc.starts_with(start))
            }
            _ => false,
        }
    }

    pub(crate) fn may_be_inside_the_st_of_a_string_no_repaint_restores(&self) -> bool {
        match self.state {
            State::Escape => self.escape_ended_a_string_no_repaint_restores,
            State::DcsEscape | State::ApcEscape => true,
            _ => false,
        }
    }

    /// Feed one byte, emitting any resulting actions through `sink`.
    pub fn advance<F: FnMut(Action)>(&mut self, b: u8, sink: &mut F) {
        if self.state == State::DcsEscape {
            self.st_dcs_escape(b, sink);
            return;
        }
        if self.state == State::DcsPassthrough && b == 0x1b {
            self.state = State::DcsEscape;
            return;
        }
        if self.state == State::ApcEscape {
            self.st_apc_escape(b, sink);
            return;
        }
        if self.state == State::ApcString && b == 0x1b {
            self.state = State::ApcEscape;
            return;
        }

        // (1) A UTF-8 multibyte sequence in progress (ground path only).
        if self.utf8_rem > 0 {
            if (0x80..=0xbf).contains(&b) {
                self.utf8_acc = (self.utf8_acc << 6) | ((b & 0x3f) as u32);
                self.utf8_rem -= 1;
                if self.utf8_rem == 0 {
                    let ch = if self.utf8_acc >= self.utf8_min {
                        char::from_u32(self.utf8_acc).unwrap_or('\u{FFFD}')
                    } else {
                        '\u{FFFD}'
                    };
                    sink(Action::Print(ch));
                }
                return;
            }
            // Invalid continuation: emit U+FFFD, then reprocess `b` normally.
            self.utf8_rem = 0;
            sink(Action::Print('\u{FFFD}'));
        }

        // (2) Recognized C1 controls. Some programs still emit 8-bit
        // CSI/OSC/DCS/APC forms; treating those bytes as malformed UTF-8
        // leaves the rest of the control sequence printed as garbage.
        if self.c1_control(b, sink) {
            return;
        }

        // (3) "Anywhere" transitions.
        match b {
            0x18 | 0x1a => {
                let discards_a_string_no_repaint_restores = match self.state {
                    State::DcsPassthrough | State::ApcString => true,
                    State::OscString => is_an_osc_no_repaint_restores(&self.osc),
                    _ => false,
                };
                self.discarded_strings_no_repaint_restores +=
                    u64::from(discards_a_string_no_repaint_restores);
                sink(Action::Execute(b));
                self.state = State::Ground;
                return;
            }
            0x1b => {
                self.goto(State::Escape, sink);
                return;
            }
            _ => {}
        }

        // (4) Per-state handling.
        match self.state {
            State::Ground => self.st_ground(b, sink),
            State::Escape => self.st_escape(b, sink),
            State::EscapeIntermediate => self.st_escape_intermediate(b, sink),
            State::CsiEntry => self.st_csi_entry(b, sink),
            State::CsiParam => self.st_csi_param(b, sink),
            State::CsiIntermediate => self.st_csi_intermediate(b, sink),
            State::CsiIgnore => self.st_csi_ignore(b, sink),
            State::DcsPassthrough => self.st_dcs(b, sink),
            State::DcsEscape => unreachable!("handled before anywhere transitions"),
            State::OscString => self.st_osc(b, sink),
            State::ApcString => self.st_apc(b, sink),
            State::ApcEscape => unreachable!("handled before anywhere transitions"),
            // SOS / PM string payloads are ignored by the state model, but
            // UTF-8 tracking must still run so a payload continuation 0x9c
            // is not mistaken for the terminating 8-bit ST.
            State::SosPmApcString => self.track_string_utf8(b),
        }
    }

    /// Track UTF-8 sequence progress within a string payload (OSC/DCS/APC/
    /// SOS/PM): while `string_utf8_rem > 0` the next 0x80..=0xbf bytes are
    /// continuations of an in-flight scalar, so 0x9c among them is data, not
    /// 8-bit ST. Payloads are accumulated as raw bytes; this only counts.
    fn track_string_utf8(&mut self, b: u8) {
        if self.string_utf8_rem > 0 && (0x80..=0xbf).contains(&b) {
            self.string_utf8_rem -= 1;
            return;
        }
        self.string_utf8_rem = match b {
            0xc2..=0xdf => 1,
            0xe0..=0xef => 2,
            0xf0..=0xf4 => 3,
            _ => 0,
        };
    }

    // ── state handlers ─────────────────────────────────────────────

    fn st_ground<F: FnMut(Action)>(&mut self, b: u8, sink: &mut F) {
        match b {
            0x00..=0x17 | 0x19 | 0x1c..=0x1f => sink(Action::Execute(b)),
            0x20..=0x7e => sink(Action::Print(b as char)),
            0x7f => {}                     // DEL ignored in ground
            _ => self.utf8_begin(b, sink), // 0x80..=0xff
        }
    }

    fn utf8_begin<F: FnMut(Action)>(&mut self, b: u8, sink: &mut F) {
        let (len, init, min): (u8, u32, u32) = if (0xf0..=0xf4).contains(&b) {
            (4, (b & 0x07) as u32, 0x10000)
        } else if (0xe0..=0xef).contains(&b) {
            (3, (b & 0x0f) as u32, 0x800)
        } else if (0xc2..=0xdf).contains(&b) {
            (2, (b & 0x1f) as u32, 0x80)
        } else {
            // 0x80..=0xc1 (stray continuation / overlong lead), 0xf5..=0xff
            sink(Action::Print('\u{FFFD}'));
            return;
        };
        self.utf8_acc = init;
        self.utf8_rem = len - 1;
        self.utf8_min = min;
    }

    fn st_escape<F: FnMut(Action)>(&mut self, b: u8, sink: &mut F) {
        match b {
            0x00..=0x17 | 0x19 | 0x1c..=0x1f => sink(Action::Execute(b)),
            0x20..=0x2f => {
                self.collect(b);
                self.state = State::EscapeIntermediate;
            }
            0x50 => self.goto(State::DcsPassthrough, sink), // 'P' DCS
            0x58 | 0x5e => {
                // 'X' SOS / '^' PM (discarded)
                self.state = State::SosPmApcString;
                self.string_utf8_rem = 0;
            }
            0x5f => self.goto(State::ApcString, sink), // '_' APC (captured)
            0x5b => self.goto(State::CsiEntry, sink),  // '[' CSI
            0x5d => self.goto(State::OscString, sink), // ']' OSC
            0x30..=0x4f | 0x51..=0x57 | 0x59 | 0x5a | 0x5c | 0x60..=0x7e => {
                self.esc_dispatch(b, sink);
                self.state = State::Ground;
            }
            _ => {} // 0x7f
        }
    }

    fn st_escape_intermediate<F: FnMut(Action)>(&mut self, b: u8, sink: &mut F) {
        match b {
            0x00..=0x17 | 0x19 | 0x1c..=0x1f => sink(Action::Execute(b)),
            0x20..=0x2f => self.collect(b),
            0x30..=0x7e => {
                self.esc_dispatch(b, sink);
                self.state = State::Ground;
            }
            _ => {}
        }
    }

    fn st_csi_entry<F: FnMut(Action)>(&mut self, b: u8, sink: &mut F) {
        match b {
            0x00..=0x17 | 0x19 | 0x1c..=0x1f => sink(Action::Execute(b)),
            0x20..=0x2f => {
                self.collect(b);
                self.state = State::CsiIntermediate;
            }
            0x30..=0x39 => {
                self.param_digit(b);
                self.state = State::CsiParam;
            }
            0x3a => {
                self.param_sep(true);
                self.state = State::CsiParam;
            }
            0x3b => {
                self.param_sep(false);
                self.state = State::CsiParam;
            }
            0x3c..=0x3f => {
                self.private = b;
                self.state = State::CsiParam;
            }
            0x40..=0x7e => {
                self.csi_dispatch(b, sink);
                self.state = State::Ground;
            }
            _ => {}
        }
    }

    fn st_csi_param<F: FnMut(Action)>(&mut self, b: u8, sink: &mut F) {
        match b {
            0x00..=0x17 | 0x19 | 0x1c..=0x1f => sink(Action::Execute(b)),
            0x30..=0x39 => self.param_digit(b),
            0x3a => self.param_sep(true),
            0x3b => self.param_sep(false),
            0x3c..=0x3f => self.state = State::CsiIgnore,
            0x20..=0x2f => {
                self.collect(b);
                self.state = State::CsiIntermediate;
            }
            0x40..=0x7e => {
                self.csi_dispatch(b, sink);
                self.state = State::Ground;
            }
            _ => {}
        }
    }

    fn st_csi_intermediate<F: FnMut(Action)>(&mut self, b: u8, sink: &mut F) {
        match b {
            0x00..=0x17 | 0x19 | 0x1c..=0x1f => sink(Action::Execute(b)),
            0x20..=0x2f => self.collect(b),
            0x30..=0x3f => self.state = State::CsiIgnore,
            0x40..=0x7e => {
                self.csi_dispatch(b, sink);
                self.state = State::Ground;
            }
            _ => {}
        }
    }

    fn st_csi_ignore<F: FnMut(Action)>(&mut self, b: u8, sink: &mut F) {
        match b {
            0x00..=0x17 | 0x19 | 0x1c..=0x1f => sink(Action::Execute(b)),
            0x40..=0x7e => self.state = State::Ground,
            _ => {}
        }
    }

    fn st_osc<F: FnMut(Action)>(&mut self, b: u8, sink: &mut F) {
        match b {
            0x07 => {
                // BEL terminates OSC
                self.osc_bel = true;
                self.goto(State::Ground, sink);
            }
            // 8-bit ST — only outside a payload UTF-8 sequence, where 0x9c
            // is a continuation byte.
            0x9c if self.string_utf8_rem == 0 => self.goto(State::Ground, sink),
            0x20..=0x7e | 0x80..=0xff => {
                self.track_string_utf8(b);
                if self.osc_overflow {
                    return;
                }
                // Before the first `;` only the number has arrived, which is
                // never near the smaller limit.
                if self.osc.len() < self.osc_limit.unwrap_or(MAX_OSC_BYTES) {
                    self.osc.push(b);
                    if b == b';' && self.osc_limit.is_none() {
                        let number = &self.osc[..self.osc.len() - 1];
                        let max = if ALLOCATING_OSCS.contains(&number) {
                            MAX_ALLOCATING_OSC_BYTES
                        } else {
                            MAX_OSC_BYTES
                        };
                        self.osc_limit = Some(self.osc.len() + max);
                    }
                } else {
                    // Free, don't clear: the buffer may be at its 8 MiB cap
                    // and nothing accumulates until the runaway OSC
                    // terminates, so clearing would pin the capacity for the
                    // parser's life.
                    self.osc = Vec::new();
                    self.osc_overflow = true;
                }
            }
            _ => {} // other C0 + DEL ignored
        }
    }

    fn st_dcs<F: FnMut(Action)>(&mut self, b: u8, sink: &mut F) {
        match b {
            0x9c if self.string_utf8_rem == 0 => self.finish_dcs(sink),
            0x20..=0x7e | 0x80..=0xff => {
                self.track_string_utf8(b);
                if self.dcs_overflow {
                    return;
                }
                if self.dcs.len() < MAX_DCS_BYTES {
                    self.dcs.push(b);
                } else {
                    self.dcs.clear();
                    self.dcs_overflow = true;
                }
            }
            _ => {}
        }
    }

    fn st_dcs_escape<F: FnMut(Action)>(&mut self, b: u8, sink: &mut F) {
        if b == b'\\' {
            self.finish_dcs(sink);
        } else {
            self.discarded_strings_no_repaint_restores += 1;
            self.dcs.clear();
            self.dcs_overflow = false;
            self.goto(State::Escape, sink);
            self.advance(b, sink);
        }
    }

    fn st_apc<F: FnMut(Action)>(&mut self, b: u8, sink: &mut F) {
        match b {
            0x9c if self.string_utf8_rem == 0 => self.finish_apc(sink), // 8-bit ST
            0x20..=0x7e | 0x80..=0xff => {
                self.track_string_utf8(b);
                // Only Kitty graphics (`G`) and the Glyph Protocol (`25a1;`)
                // are captured; any other APC keeps just the bytes that told
                // it apart, so the stream drops it.
                if !self.apc_overflow && captures_apc(&self.apc) {
                    let max = if self.apc.first() == Some(&b'G') {
                        MAX_APC_BYTES
                    } else {
                        MAX_GLYPH_APC_BYTES
                    };
                    let room = match self.apc_data_start {
                        Some(start) => max - (self.apc.len() - start),
                        None => MAX_APC_CONTROL_BYTES.saturating_sub(self.apc.len()),
                    };
                    if room > 0 {
                        if self.apc.len() == self.apc.capacity() {
                            // Double, but never past what the cap still
                            // admits: plain doubling would reach 128 MiB.
                            self.apc.reserve_exact(self.apc.len().max(64).min(room));
                        }
                        self.apc.push(b);
                        if b == b';' && self.apc_data_start.is_none() {
                            self.apc_data_start = Some(self.apc.len());
                        }
                    } else {
                        // Free, don't clear, as for OSC: the buffer may be at
                        // its 65 MiB cap.
                        self.apc = Vec::new();
                        self.apc_overflow = true;
                    }
                }
            }
            _ => {} // other C0 + DEL ignored
        }
    }

    fn st_apc_escape<F: FnMut(Action)>(&mut self, b: u8, sink: &mut F) {
        if b == b'\\' {
            self.finish_apc(sink);
        } else {
            // Not an ST: abandon the APC and reprocess the byte from Escape.
            self.discarded_strings_no_repaint_restores += 1;
            self.apc = Vec::new();
            self.apc_overflow = false;
            self.apc_data_start = None;
            self.goto(State::Escape, sink);
            self.advance(b, sink);
        }
    }

    // ── primitive actions ──────────────────────────────────────────

    fn c1_control<F: FnMut(Action)>(&mut self, b: u8, sink: &mut F) -> bool {
        if self.state == State::Ground || !(0x80..=0x9f).contains(&b) {
            return false;
        }
        match self.state {
            State::DcsPassthrough => return false,
            State::ApcString => {
                if b == 0x9c || self.string_utf8_rem > 0 {
                    return false; // ST, or a payload UTF-8 continuation byte
                }
                // ECMA-48 / Ghostty 1.4.0: any other C1 aborts the APC, which
                // is discarded unrun; an introducer then starts its own
                // sequence.
                self.discarded_strings_no_repaint_restores += 1;
                self.apc = Vec::new();
                self.apc_overflow = false;
                self.apc_data_start = None;
                self.state = State::Ground;
                if !matches!(b, 0x90 | 0x98 | 0x9b | 0x9d | 0x9e | 0x9f) {
                    return true;
                }
            }
            // 0x9c inside a payload UTF-8 sequence is a continuation byte,
            // not 8-bit ST — fall through to the string accumulator.
            State::OscString if b != 0x9c || self.string_utf8_rem > 0 => return false,
            State::SosPmApcString => {
                if self.string_utf8_rem > 0 {
                    return false; // payload UTF-8 continuation, not a C1
                }
                if b == 0x9c {
                    self.state = State::Ground;
                }
                return true;
            }
            _ => {}
        }

        match b {
            0x90 => self.goto(State::DcsPassthrough, sink), // DCS
            0x98 | 0x9e => {
                // SOS / PM
                self.state = State::SosPmApcString;
                self.string_utf8_rem = 0;
            }
            0x9b => self.goto(State::CsiEntry, sink), // CSI
            0x9c => {
                if self.state == State::OscString {
                    self.goto(State::Ground, sink);
                } else {
                    self.state = State::Ground; // ST outside a string: ignore.
                }
            }
            0x9d => self.goto(State::OscString, sink), // OSC
            0x9f => self.goto(State::ApcString, sink), // APC
            _ => return false,
        }
        true
    }

    fn collect(&mut self, b: u8) {
        self.intermediates.push(b);
    }

    fn param_digit(&mut self, b: u8) {
        let d = (b - 0x30) as u16;
        if self.params.is_empty() {
            self.params.push(0);
        }
        if let Some(last) = self.params.last_mut() {
            *last = last.saturating_mul(10).saturating_add(d);
        }
        self.param_digits = true;
    }

    /// Batch-consume a run of CSI parameter bytes (digits / `;` / `:`) while
    /// in [`State::CsiParam`], bypassing the per-byte `advance` dispatch (the
    /// C1/anywhere/state matches cost more than the digit accumulation
    /// itself). Returns how many bytes were consumed; the first unconsumed
    /// byte (final byte, intermediate, C0, …) still goes through `advance`,
    /// so observable semantics are exactly the per-byte path's
    /// ([`Parser::param_digit`] / [`Parser::param_sep`]).
    pub(crate) fn scan_csi_params(&mut self, bytes: &[u8]) -> usize {
        debug_assert_eq!(self.state, State::CsiParam);
        let mut i = 0;
        while let Some(&b) = bytes.get(i) {
            match b {
                0x30..=0x39 => self.param_digit(b),
                0x3a => self.param_sep(true),
                0x3b => self.param_sep(false),
                _ => break,
            }
            i += 1;
            if self.state == State::CsiIgnore {
                break;
            }
        }
        i
    }

    /// Consume the leading run of printable ASCII in a string payload (APC
    /// data, DCS, OSC) in one step, returning its length; `0` leaves the next
    /// byte to [`Self::advance`]. Printable ASCII has no special meaning in
    /// these states, so this is the per-byte handlers' effect in bulk. It
    /// stops short of each cap and declines anything still decided byte by
    /// byte (an APC's control section, an OSC before its first `;`), so the
    /// byte that overflows or classifies a string still goes through the DFA.
    pub(crate) fn scan_string_payload(&mut self, bytes: &[u8]) -> usize {
        if self.utf8_rem != 0 || self.string_utf8_rem != 0 {
            return 0;
        }
        match self.state {
            State::ApcString => {
                if self.apc_overflow || !captures_apc(&self.apc) {
                    return printable_ascii_run(bytes);
                }
                let Some(start) = self.apc_data_start else {
                    return 0;
                };
                let max = if self.apc.first() == Some(&b'G') {
                    MAX_APC_BYTES
                } else {
                    MAX_GLYPH_APC_BYTES
                };
                let room = max - (self.apc.len() - start);
                let run = printable_ascii_run(bytes).min(room);
                let mut rest = &bytes[..run];
                while !rest.is_empty() {
                    // The same growth steps as `st_apc`, so a payload ends at
                    // the capacity the per-byte path would give it.
                    if self.apc.len() == self.apc.capacity() {
                        let room = max - (self.apc.len() - start);
                        self.apc.reserve_exact(self.apc.len().max(64).min(room));
                    }
                    let free = self.apc.capacity() - self.apc.len();
                    let (now, later) = rest.split_at(free.min(rest.len()));
                    self.apc.extend_from_slice(now);
                    rest = later;
                }
                run
            }
            State::DcsPassthrough => {
                if self.dcs_overflow {
                    return printable_ascii_run(bytes);
                }
                let run = printable_ascii_run(bytes).min(MAX_DCS_BYTES - self.dcs.len());
                self.dcs.extend_from_slice(&bytes[..run]);
                run
            }
            State::OscString => {
                if self.osc_overflow {
                    return printable_ascii_run(bytes);
                }
                let Some(limit) = self.osc_limit else {
                    return 0;
                };
                let run = printable_ascii_run(bytes).min(limit.saturating_sub(self.osc.len()));
                self.osc.extend_from_slice(&bytes[..run]);
                run
            }
            _ => 0,
        }
    }

    fn param_sep(&mut self, colon: bool) {
        if self.params.is_empty() {
            self.params.push(0);
        }
        self.param_digits = false;
        if self.params.len() < MAX_PARAMS {
            self.params.push(0);
            self.sep_colon.push(colon);
        } else {
            self.state = State::CsiIgnore;
        }
    }

    fn clear(&mut self) {
        self.params.clear();
        self.sep_colon.clear();
        self.intermediates.clear();
        self.private = 0;
        self.param_digits = false;
    }

    fn csi_dispatch<F: FnMut(Action)>(&mut self, final_byte: u8, sink: &mut F) {
        // A trailing separator does not open a parameter (Ghostty v1.3.1);
        // its colon flag stays, as there.
        if !self.param_digits && self.params.len() > 1 {
            self.params.pop();
        }
        sink(Action::CsiDispatch(Csi::from_parts(
            self.params,
            self.sep_colon,
            self.intermediates,
            self.private,
            final_byte,
        )));
    }

    fn esc_dispatch<F: FnMut(Action)>(&mut self, final_byte: u8, sink: &mut F) {
        sink(Action::EscDispatch(Esc::from_parts(
            self.intermediates,
            final_byte,
        )));
    }

    fn finish_dcs<F: FnMut(Action)>(&mut self, sink: &mut F) {
        if !self.dcs_overflow {
            self.strings_no_repaint_restores += 1;
            let data = std::mem::take(&mut self.dcs);
            sink(Action::DcsDispatch(DcsPayload { data }));
        } else {
            self.discarded_strings_no_repaint_restores += 1;
            self.dcs.clear();
            self.dcs_overflow = false;
        }
        self.state = State::Ground;
    }

    fn finish_apc<F: FnMut(Action)>(&mut self, sink: &mut F) {
        if !self.apc_overflow {
            self.strings_no_repaint_restores += 1;
            let data = std::mem::take(&mut self.apc);
            sink(Action::ApcDispatch { data });
        } else {
            self.discarded_strings_no_repaint_restores += 1;
            self.apc = Vec::new();
            self.apc_overflow = false;
        }
        self.apc_data_start = None;
        self.state = State::Ground;
    }

    /// Transition to `new`, running the source state's exit action and the
    /// target state's entry action (OSC end/start, `clear` on escape/CSI entry).
    fn goto<F: FnMut(Action)>(&mut self, new: State, sink: &mut F) {
        let strings_before = self.strings_no_repaint_restores;
        if self.state == State::OscString {
            let terminator = if std::mem::take(&mut self.osc_bel) {
                OscTerminator::Bel
            } else {
                OscTerminator::St
            };
            if !self.osc_overflow {
                let data = std::mem::take(&mut self.osc);
                if is_an_osc_no_repaint_restores(&data) {
                    self.strings_no_repaint_restores += 1;
                }
                sink(Action::OscDispatch(data, terminator));
            } else {
                self.osc.clear();
                self.osc_overflow = false;
            }
        }
        self.state = new;
        // Payload UTF-8 tracking never survives a state change.
        self.string_utf8_rem = 0;
        match new {
            State::Escape => {
                self.clear();
                self.escape_ended_a_string_no_repaint_restores =
                    self.strings_no_repaint_restores != strings_before;
            }
            State::CsiEntry => self.clear(),
            // The buffer always arrives here at capacity 0 (drained by
            // `mem::take` in `finish_dcs`/`finish_apc`, or freed on
            // overflow), so `Vec::with_capacity` — not `clear()` — is what
            // actually pre-sizes it. Shell integration sends OSC 133/7/2 on
            // effectively every prompt, so this avoids re-growing from
            // scratch each time without pinning capacity after a huge OSC52
            // (that still drains via `mem::take`, never `clear()`).
            State::OscString => {
                self.osc = Vec::with_capacity(64);
                self.osc_overflow = false;
                self.osc_limit = None;
            }
            State::DcsPassthrough => {
                self.dcs = Vec::with_capacity(64);
                self.dcs_overflow = false;
            }
            State::ApcString => {
                self.apc = Vec::with_capacity(64);
                self.apc_overflow = false;
                self.apc_data_start = None;
            }
            _ => {}
        }
    }
}

fn is_an_osc_no_repaint_restores(data: &[u8]) -> bool {
    OSCS_NO_REPAINT_RESTORES
        .iter()
        .any(|start| data.starts_with(start))
}

fn append_pending_utf8(bytes: &mut Vec<u8>, accumulator: u32, remaining: u8, minimum: u32) {
    if remaining == 0 {
        return;
    }
    let total = match minimum {
        0x80 => 2,
        0x800 => 3,
        0x10000 => 4,
        _ => return,
    };
    let consumed = total - 1 - usize::from(remaining);
    let lead_mask = match total {
        2 => 0xc0,
        3 => 0xe0,
        4 => 0xf0,
        _ => unreachable!(),
    };
    bytes.push(lead_mask | ((accumulator >> (consumed * 6)) as u8));
    for index in (0..consumed).rev() {
        bytes.push(0x80 | ((accumulator >> (index * 6)) as u8 & 0x3f));
    }
}

/// Whether an APC that has buffered `apc` so far is still one the parser
/// keeps: Kitty graphics (`G`), or the Glyph Protocol while `apc` is a
/// prefix of `25a1;` or starts with it.
/// The length of the leading run of bytes in `0x20..=0x7e`.
fn printable_ascii_run(bytes: &[u8]) -> usize {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGH: u64 = ONES * 0x80;
    let (words, rest) = bytes.as_chunks::<8>();
    let mut run = 0;
    for &word in words {
        let chunk = u64::from_le_bytes(word);
        // A lane's high bit is set if that byte is below 0x20, is DEL, or is
        // non-ASCII; the lowest set lane is the first byte to stop at.
        let below_space = chunk.wrapping_sub(ONES * 0x20) & !chunk;
        let del = chunk ^ (ONES * 0x7f);
        let is_del = del.wrapping_sub(ONES) & !del;
        let stop = (below_space | is_del | chunk) & HIGH;
        if stop != 0 {
            return run + (stop.trailing_zeros() / 8) as usize;
        }
        run += 8;
    }
    run + rest
        .iter()
        .position(|b| !(0x20..=0x7e).contains(b))
        .unwrap_or(rest.len())
}

fn captures_apc(apc: &[u8]) -> bool {
    let glyph = crate::glyph_protocol::APC_PREFIX;
    match apc.first() {
        None | Some(b'G') => true,
        Some(_) => glyph.starts_with(apc) || apc.starts_with(glyph),
    }
}

fn append_string_utf8_lead(bytes: &mut Vec<u8>, remaining: u8) {
    bytes.extend_from_slice(match remaining {
        1 => &[0xc2],
        2 => &[0xe0],
        3 => &[0xf0],
        _ => &[],
    });
}
