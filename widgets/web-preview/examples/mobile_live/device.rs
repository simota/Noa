//! A stand-in for an Android emulator: the console, an adbd that speaks the protocol of
//! https://android.googlesource.com/platform/packages/modules/adb/+/refs/heads/main/protocol.txt
//! to a real adb, and the few programs of the device that the Mobile Preview runs.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const CONSOLE_PORT: u16 = 5554;
pub const NAME: &str = "Bench";
pub const SCREEN: (usize, usize) = (1080, 2400);
/// Where the stamp is: the middle of the screen, so that a comparison of two pictures
/// reads half of one before it finds a change, and all of it when there is none.
pub const STAMP: usize = SCREEN.0 * (SCREEN.1 / 2) * 4;

const HOME: &str = "NOA_BENCH_DEVICE";
const MOST_DATA: usize = 1024 * 1024;
const CHUNK: usize = 256 * 1024;
const VERSION: u32 = 0x0100_0001;
const BANNER: &str = "device::ro.product.name=bench;ro.product.model=bench;ro.product.device=bench;features=shell_v2,cmd,stat_v2,ls_v2";

pub fn now() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |now| now.as_nanos())
}

fn home() -> PathBuf {
    std::env::var_os(HOME).expect(HOME).into()
}

fn setting(name: &str) -> u64 {
    let text = fs::read_to_string(home().join(name)).unwrap_or_default();
    text.trim().parse().unwrap_or(0)
}

fn note(name: &str, line: &str) {
    let file = OpenOptions::new()
        .append(true)
        .create(true)
        .open(home().join(name));
    let _ = file.and_then(|mut file| file.write_all(format!("{line}\n").as_bytes()));
}

/// Runs one program of the device, if this process was started as one.
pub fn run_as_a_program(name: &str, words: &[String]) -> bool {
    match name {
        "screencap" => screencap(),
        "input" => {
            work(Duration::from_millis(setting("input_ms")));
            note("inputs", &format!("{} {}", now(), words.join(" ")));
        }
        "wm" if words == ["density"] => println!("Physical density: 420"),
        "wm" => println!("Physical size: {}x{}", SCREEN.0, SCREEN.1),
        "getprop" => println!("1"),
        "uiautomator" => {
            thread::sleep(Duration::from_millis(setting("dump_ms")));
            println!(
                r#"<hierarchy rotation="0"><node index="0" class="android.widget.Button" text="save" bounds="[0,0][500,500]" /></hierarchy>"#
            );
        }
        _ => return false,
    }
    true
}

/// Takes the time of a program. A device that does one thing at a time is the worst case
/// for taking pictures beside the input, and one that does all at once the best.
fn work(time: Duration) {
    let turn = fs::File::create(home().join("turn")).unwrap();
    if setting("one_at_a_time") == 1 {
        turn.lock().unwrap();
    }
    thread::sleep(time);
}

fn screencap() {
    let began = Instant::now();
    let composed = now();
    note("captures", &composed.to_string());
    let inputs = fs::read(home().join("inputs")).unwrap_or_default();
    let count = inputs.iter().filter(|byte| **byte == b'\n').count() as u64;
    let tick = match setting("tick_ms") {
        0 => 0,
        every => (composed / 1_000_000) as u64 / every * every,
    };
    let mut out = [SCREEN.0 as u32, SCREEN.1 as u32, 1, 1]
        .map(u32::to_le_bytes)
        .concat();
    let pixels = SCREEN.0 * SCREEN.1;
    out.extend(
        (0..pixels as u32)
            .flat_map(|at| (at.wrapping_mul(2_654_435_761) | 0xff00_0000).to_le_bytes()),
    );
    out[16 + STAMP..][..16].copy_from_slice(&[count, tick].map(u64::to_le_bytes).concat());
    work(Duration::from_millis(setting("screencap_ms")).saturating_sub(began.elapsed()));
    let _ = io::stdout().write_all(&out);
}

pub fn serve(home: &Path) -> io::Result<()> {
    let bin = home.join("bin");
    fs::create_dir_all(&bin)?;
    for program in ["screencap", "input", "wm", "getprop", "uiautomator"] {
        let _ = std::os::unix::fs::symlink(std::env::current_exe()?, bin.join(program));
    }
    let console = TcpListener::bind(("127.0.0.1", CONSOLE_PORT))?;
    let adbd = TcpListener::bind(("127.0.0.1", CONSOLE_PORT + 1))?;
    thread::spawn(move || {
        for client in console.incoming().flatten() {
            thread::spawn(move || converse(client));
        }
    });
    println!("ready");
    for client in adbd.incoming() {
        let (client, home) = (client?, home.to_owned());
        thread::spawn(move || talk(client, &home));
    }
    Ok(())
}

fn converse(mut client: TcpStream) -> io::Result<()> {
    client.write_all(b"Android Console: Authentication required\r\nOK\r\n")?;
    client.write_all(b"Android Console: type 'help'\r\nOK\r\n")?;
    for line in BufReader::new(client.try_clone()?).lines() {
        match line?.trim() {
            "quit" => break,
            "avd name" => client.write_all(format!("{NAME}\r\nOK\r\n").as_bytes())?,
            _ => client.write_all(b"OK\r\n")?,
        }
    }
    Ok(())
}

struct Stream {
    stdin: Mutex<Option<ChildStdin>>,
    unread: Mutex<Vec<u8>>,
    may_write: Mutex<bool>,
    changed: Condvar,
    is_framed: bool,
    group: i32,
}

type Wire = Arc<Mutex<TcpStream>>;

fn send(wire: &Wire, command: &[u8; 4], first: u32, second: u32, data: &[u8]) -> io::Result<()> {
    let word = u32::from_le_bytes(*command);
    let head = [word, first, second, data.len() as u32, 0, !word];
    let mut wire = wire.lock().unwrap();
    wire.write_all(&head.map(u32::to_le_bytes).concat())?;
    wire.write_all(data)
}

fn talk(mut client: TcpStream, home: &Path) -> io::Result<()> {
    client.set_nodelay(true)?;
    let wire: Wire = Arc::new(Mutex::new(client.try_clone()?));
    let mut streams: HashMap<u32, Arc<Stream>> = HashMap::new();
    let mut last = 0;
    loop {
        let mut head = [0; 24];
        client.read_exact(&mut head)?;
        let word = |at: usize| u32::from_le_bytes(head[at * 4..][..4].try_into().unwrap());
        let (theirs, ours) = (word(1), word(2));
        let mut data = vec![0; word(3) as usize];
        client.read_exact(&mut data)?;
        match &head[..4] {
            b"CNXN" => send(&wire, b"CNXN", VERSION, MOST_DATA as u32, BANNER.as_bytes())?,
            b"OPEN" => {
                last += 1;
                let service = String::from_utf8_lossy(&data);
                match open(service.trim_end_matches('\0'), home, &wire, last, theirs) {
                    Some(stream) => {
                        streams.insert(last, stream);
                    }
                    None => send(&wire, b"CLSE", 0, theirs, &[])?,
                }
            }
            b"OKAY" => {
                if let Some(stream) = streams.get(&ours) {
                    *stream.may_write.lock().unwrap() = true;
                    stream.changed.notify_all();
                }
            }
            b"WRTE" => {
                if let Some(stream) = streams.get(&ours) {
                    send(&wire, b"OKAY", ours, theirs, &[])?;
                    stream.take_in(&data);
                }
            }
            b"CLSE" => {
                if let Some(stream) = streams.remove(&ours) {
                    stream.stdin.lock().unwrap().take();
                    stream.may_write.lock().unwrap().clone_from(&true);
                    stream.changed.notify_all();
                    // SAFETY: a signal to the process group that `open` made.
                    unsafe { libc::kill(-stream.group, libc::SIGHUP) };
                }
            }
            _ => {}
        }
    }
}

impl Stream {
    fn take_in(&self, data: &[u8]) {
        let mut stdin = self.stdin.lock().unwrap();
        if !self.is_framed {
            stdin.as_mut().map(|stdin| stdin.write_all(data));
            return;
        }
        let mut unread = self.unread.lock().unwrap();
        unread.extend(data);
        while let Some(length) = unread.get(1..5) {
            let end = 5 + u32::from_le_bytes(length.try_into().unwrap()) as usize;
            if unread.len() < end {
                return;
            }
            match unread[0] {
                0 => {
                    let written = stdin.as_mut().map(|stdin| stdin.write_all(&unread[5..end]));
                    drop(written);
                }
                4 => drop(stdin.take()),
                _ => {}
            }
            unread.drain(..end);
        }
    }

    fn write(&self, wire: &Wire, ours: u32, theirs: u32, data: &[u8]) -> io::Result<()> {
        let mut may_write = self.may_write.lock().unwrap();
        while !*may_write {
            may_write = self.changed.wait(may_write).unwrap();
        }
        *may_write = false;
        drop(may_write);
        send(wire, b"WRTE", ours, theirs, data)
    }
}

fn open(service: &str, home: &Path, wire: &Wire, ours: u32, theirs: u32) -> Option<Arc<Stream>> {
    let (kind, script) = service.split_once(':')?;
    let is_framed = kind.starts_with("shell,v2");
    if !is_framed && kind != "exec" && !kind.starts_with("shell") {
        return None;
    }
    let path = format!("{}:/usr/bin:/bin", home.join("bin").display());
    let mut shell = Command::new("/bin/sh");
    shell.env("PATH", path).env(HOME, home).process_group(0);
    shell
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if !script.is_empty() {
        let merged = format!("exec 2>&1; {script}");
        shell.args(["-c", if is_framed { script } else { &merged }]);
    }
    let mut child = shell.spawn().ok()?;
    let stream = Arc::new(Stream {
        stdin: Mutex::new(child.stdin.take()),
        unread: Mutex::default(),
        may_write: Mutex::new(true),
        changed: Condvar::new(),
        is_framed,
        group: child.id() as i32,
    });
    send(wire, b"OKAY", ours, theirs, &[]).ok()?;
    let pump = |mut from: Box<dyn Read + Send>, id: u8| {
        let (stream, wire) = (stream.clone(), wire.clone());
        thread::spawn(move || {
            let mut chunk = vec![id; 5 + CHUNK];
            while let Ok(read @ 1..) = from.read(&mut chunk[5..]) {
                chunk[1..5].copy_from_slice(&(read as u32).to_le_bytes());
                let from = if stream.is_framed { 0 } else { 5 };
                if stream
                    .write(&wire, ours, theirs, &chunk[from..5 + read])
                    .is_err()
                {
                    break;
                }
            }
        })
    };
    let out = pump(Box::new(child.stdout.take()?), 1);
    let err = pump(Box::new(child.stderr.take()?), 2);
    let (ending, wire) = (stream.clone(), wire.clone());
    thread::spawn(move || {
        let _ = (out.join(), err.join());
        let code = child
            .wait()
            .ok()
            .and_then(|status| status.code())
            .unwrap_or(1);
        if ending.is_framed {
            let _ = ending.write(&wire, ours, theirs, &[3, 1, 0, 0, 0, code as u8]);
        }
        let _ = send(&wire, b"CLSE", ours, theirs, &[]);
    });
    Some(stream)
}
