//! Fixed before/after benchmark for height-only growth, with raw JSONL samples.
//!
//! cargo run --release --locked -p noa-grid --example bench_height_resize -- [samples]
//! See docs/reports/height-only-resize/contract.md. Only resize is timed.

use std::hint::black_box;
use std::time::Instant;

use noa_core::GridSize;
use noa_grid::Terminal;
use noa_grid::search::SearchSnapshot;
use noa_vt::Stream;

const COLS: u16 = 120;
const ROWS: u16 = 40;
const LIMIT: usize = 64 * 1024 * 1024;

// Supplemental diagnosis of descheduling on a shared host. Wall time remains
// the acceptance metric. Both reads are outside the timed resize interval.
fn thread_cpu_ns() -> Option<u128> {
    #[cfg(target_os = "linux")]
    {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: time points to a valid writable timespec for this call.
        if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) } == 0 {
            return Some(time.tv_sec as u128 * 1_000_000_000 + time.tv_nsec as u128);
        }
    }
    None
}

fn filled(history: usize, shared: bool) -> (Terminal, Option<SearchSnapshot>) {
    let mut terminal = Terminal::new(GridSize::new(COLS, ROWS));
    terminal.scrollback_compression = false;
    terminal.set_scrollback_limit_bytes(LIMIT);
    let mut payload = Vec::new();
    for line in 0..history + usize::from(ROWS) - 1 {
        payload.extend_from_slice(
            format!(
                "\x1b[3{}mline {line:08} compiling source\x1b[0m\r\n",
                line % 8
            )
            .as_bytes(),
        );
    }
    let mut stream = Stream::new();
    for chunk in payload.chunks(64 * 1024) {
        stream.feed(chunk, &mut terminal);
    }
    terminal.trim_memory();
    assert_eq!(terminal.scrollback_len(), history);
    assert_eq!(terminal.primary.cursor.y, ROWS - 1);
    let snapshot = shared.then(|| terminal.primary.search_snapshot());
    (terminal, snapshot)
}

// Outside the timed region: validate the complete text, not just a visible row.
fn digest(terminal: &mut Terminal) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let text = terminal.primary.scrollback_text().unwrap();
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

fn main() {
    let samples = std::env::args()
        .nth(1)
        .map(|s| s.parse::<usize>().expect("sample count"))
        .unwrap_or(31);
    assert!(samples > 0);
    println!(
        "{{\"kind\":\"config\",\"cols\":{COLS},\"rows\":{ROWS},\"limit_bytes\":{LIMIT},\"warmups\":3,\"samples\":{samples},\"compression\":false,\"packing\":\"settled\"}}"
    );
    for (history, growth, shared) in [
        (100_000, 1, false),
        (0, 1, false),
        (1, 1, false),
        (1_000, 1, false),
        (100_000, 40, false),
        (100_000, 1, true),
    ] {
        let mut times = Vec::with_capacity(samples);
        let mut expected_digest = None;
        for iteration in 0..samples + 3 {
            let (mut terminal, snapshot) = filled(history, shared);
            let cpu_before = thread_cpu_ns();
            let start = Instant::now();
            terminal.resize(black_box(GridSize::new(COLS, ROWS + growth)));
            let elapsed_ns = start.elapsed().as_nanos();
            let cpu_ns = cpu_before
                .zip(thread_cpu_ns())
                .map(|(before, after)| after - before)
                .map_or_else(|| "null".into(), |value| value.to_string());
            let pulled = history.min(usize::from(growth));
            assert_eq!(terminal.scrollback_len(), history - pulled);
            assert_eq!(terminal.primary.cursor.y, ROWS - 1 + pulled as u16);
            let result_digest = digest(&mut terminal);
            if let Some(expected) = expected_digest {
                assert_eq!(result_digest, expected);
            } else {
                expected_digest = Some(result_digest);
            }
            black_box(snapshot);
            if iteration >= 3 {
                let sample = iteration - 3;
                times.push(elapsed_ns);
                println!(
                    "{{\"kind\":\"sample\",\"history\":{history},\"growth\":{growth},\"shared\":{shared},\"sample\":{sample},\"elapsed_ns\":{elapsed_ns},\"thread_cpu_ns\":{cpu_ns},\"digest\":\"{result_digest:016x}\"}}"
                );
            }
        }
        times.sort_unstable();
        println!(
            "{{\"kind\":\"summary\",\"history\":{history},\"growth\":{growth},\"shared\":{shared},\"n\":{samples},\"min_ns\":{},\"median_ns\":{},\"p95_ns\":{},\"max_ns\":{}}}",
            times[0],
            times[samples / 2],
            times[(samples - 1) * 95 / 100],
            times[samples - 1]
        );
    }
}
