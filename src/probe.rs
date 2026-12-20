//! Diagnostics for research on the running game (probe = 1 in [EnhancedCam]; off by default).
//!
//! A named pipe, \\.\pipe\EnhancedCam-probe, takes one command per line and
//! answers "<byte count>\n<text>". Everything runs inside the game's process,
//! so scans of the game's memory take a fraction of a second. Commands:
//!
//!   ping | state | regions [all=1]
//!   read A N | f32 A N | f64 A N | u32 A N | u64 A N
//!   write A HEX | wf32 A V.. | wf64 A V.. | wu32 A HEX.. | wu64 A HEX..
//!   find f32|f64|u32|u64 V.. [tol=T] [lo=A] [hi=A] [max=N] [all=1]
//!   narrow V [new=1] [max=N]     u32s equal to V (hex), kept and narrowed call by call
//!   pat [align=N] [lo=A] [hi=A] [max=N] [all=1] TOKENS..   (one token per 4 bytes:
//!       1.5 or f:1.5 float, u:3d4ccccd hex, r:LO:HI float range, * anything)
//!   sample A N SECS [ms=1]       changes of N floats at A, timed
//!   freeze A f32|u32 V [if=A:HEX] | freezes | unfreeze [A]   (rewritten every ms)
//!   watch A N [secs=10] [reads=0] | hits | unwatch   (code touching A..A+N, with stacks)
//!   call ADDR [A1..A4] [| ADDR ..]   (game functions, run on the game's thread)
//!   alloc N                      (a zeroed buffer of N (hex) bytes, never freed)
//!   hook ADDR|RVA LEN [max=N] [dump=HEX] | hooklog | unhook   (log calls of a game function)
//!   press BUTTON[,BUTTON..] MS | hold BUTTON[,..] | release
//!       buttons: l1 l2 l3 r1 r2 r3 square triangle circle cross up down left right start select
//!
//! Addresses are hex (0x optional); RVAs in answers are from the game's base.

#![allow(clippy::chunks_exact_to_as_chunks, clippy::manual_is_multiple_of)]

use super::{MemoryInfo, PAGE_GUARD, query, read, scan, write};
use std::ffi::c_void;
use std::fmt::Write as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateNamedPipeW(name: *const u16, open: u32, mode: u32, instances: u32, out: u32, inp: u32, timeout: u32, security: *const c_void) -> *mut c_void;
    fn ConnectNamedPipe(pipe: *mut c_void, overlapped: *mut c_void) -> i32;
    fn DisconnectNamedPipe(pipe: *mut c_void) -> i32;
    fn ReadFile(file: *mut c_void, buffer: *mut u8, size: u32, read: *mut u32, overlapped: *mut c_void) -> i32;
    fn WriteFile(file: *mut c_void, buffer: *const u8, size: u32, written: *mut u32, overlapped: *mut c_void) -> i32;
    fn FlushFileBuffers(file: *mut c_void) -> i32;
    fn GetLastError() -> u32;
    fn GetCurrentThreadId() -> u32;
    fn VirtualProtect(address: *mut c_void, size: usize, protect: u32, old: *mut u32) -> i32;
    fn AddVectoredExceptionHandler(first: u32, handler: unsafe extern "system" fn(*mut super::ExceptionPointers) -> i32) -> *mut c_void;
}

const PIPE_NAME: &str = r"\\.\pipe\EnhancedCam-probe";
const PAGE: usize = 0x1000;

/// What the main loop shares with the probe (for `state`).
pub static FRAME_OWN: AtomicUsize = AtomicUsize::new(0);
pub static FRAME_RECORD: AtomicUsize = AtomicUsize::new(0);
pub static CAMERA_OPEN: AtomicBool = AtomicBool::new(false);
/// Shape shown, as w << 16 | h.
pub static SHAPE_NOW: AtomicU32 = AtomicU32::new(0);

static BASE: AtomicUsize = AtomicUsize::new(0);

/// Starts the probe: exception handler, pipe and freezer threads (buttons and
/// calls go through the input hook live.rs puts in).
pub fn start(base: usize) -> Result<(), String> {
    BASE.store(base, Ordering::Relaxed);
    // SAFETY: our handler only looks at guard and single-step exceptions it caused.
    unsafe { AddVectoredExceptionHandler(1, watch_handler) };
    STARTED.store(true, Ordering::Relaxed);
    std::thread::Builder::new().name("EnhancedCam probe".to_owned()).spawn(serve).map_err(|e| e.to_string())?;
    std::thread::Builder::new().name("EnhancedCam freeze".to_owned()).spawn(freezer).map_err(|e| e.to_string())?;
    if super::live::hooked() { Ok(()) } else { Err("no input hook: no button injection or calls".into()) }
}

// ------------------------------------------------------------------ pipe

fn serve() {
    let name: Vec<u16> = PIPE_NAME.encode_utf16().chain(Some(0)).collect();
    loop {
        // PIPE_ACCESS_DUPLEX, byte mode, wait, reject remote clients.
        // SAFETY: a null-terminated name; the handle is used only in this thread.
        let pipe = unsafe { CreateNamedPipeW(name.as_ptr(), 3, 8, 1, 1 << 20, 1 << 16, 0, std::ptr::null()) };
        if pipe as isize == -1 {
            std::thread::sleep(Duration::from_secs(2));
            continue;
        }
        // SAFETY: the pipe just made; ERROR_PIPE_CONNECTED (535) means a client came first.
        let connected = unsafe { ConnectNamedPipe(pipe, std::ptr::null_mut()) } != 0 || unsafe { GetLastError() } == 535;
        if connected {
            let mut pending = Vec::new();
            let mut buffer = [0u8; 4096];
            'client: loop {
                let mut got = 0u32;
                // SAFETY: our buffer and its size.
                if unsafe { ReadFile(pipe, buffer.as_mut_ptr(), buffer.len() as u32, &mut got, std::ptr::null_mut()) } == 0 || got == 0 {
                    break;
                }
                pending.extend_from_slice(&buffer[..got as usize]);
                while let Some(end) = pending.iter().position(|&b| b == b'\n') {
                    let line: Vec<u8> = pending.drain(..=end).collect();
                    let text = String::from_utf8_lossy(&line).trim().to_owned();
                    let answer = std::panic::catch_unwind(|| command(&text)).unwrap_or_else(|_| "error: the command panicked".to_owned());
                    let mut out = format!("{}\n", answer.len()).into_bytes();
                    out.extend_from_slice(answer.as_bytes());
                    let mut put = 0u32;
                    // SAFETY: our bytes and their length.
                    if unsafe { WriteFile(pipe, out.as_ptr(), out.len() as u32, &mut put, std::ptr::null_mut()) } == 0 {
                        break 'client;
                    }
                }
            }
            // SAFETY: our pipe.
            unsafe {
                FlushFileBuffers(pipe);
                DisconnectNamedPipe(pipe);
            }
        }
        // SAFETY: our pipe, not used again.
        unsafe { super::CloseHandle(pipe) };
    }
}

struct Args<'a> {
    words: Vec<&'a str>,
    named: Vec<(&'a str, &'a str)>,
}

impl<'a> Args<'a> {
    fn new(text: &'a str) -> Args<'a> {
        let mut words = Vec::new();
        let mut named = Vec::new();
        for w in text.split_whitespace() {
            match w.split_once('=') {
                Some((k, v)) => named.push((k, v)),
                None => words.push(w),
            }
        }
        Args { words, named }
    }
    fn get(&self, key: &str) -> Option<&'a str> {
        self.named.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
    }
    fn addr(&self, key: &str, default: usize) -> Result<usize, String> {
        self.get(key).map_or(Ok(default), hex)
    }
    fn num(&self, key: &str, default: f64) -> Result<f64, String> {
        self.get(key).map_or(Ok(default), |v| v.parse().map_err(|_| format!("{key} must be a number")))
    }
    fn word(&self, i: usize) -> Result<&'a str, String> {
        self.words.get(i).copied().ok_or_else(|| "missing argument".to_owned())
    }
}

fn hex(text: &str) -> Result<usize, String> {
    usize::from_str_radix(text.trim_start_matches("0x").trim_start_matches("0X"), 16).map_err(|_| format!("not a hex number: {text}"))
}

fn command(line: &str) -> String {
    let args = Args::new(line);
    let Some(&name) = args.words.first() else { return "error: empty".to_owned() };
    let result = match name {
        "ping" => Ok(format!("pong EnhancedCam {} base={:#x}", env!("CARGO_PKG_VERSION"), BASE.load(Ordering::Relaxed))),
        "state" => Ok(state()),
        "regions" => Ok(regions(args.get("all") == Some("1")).iter().map(|r| format!("{:#x} {:#x} {:#x} {:#x}\n", r.base, r.size, r.protect, r.kind)).collect()),
        "read" | "f32" | "f64" | "u32" | "u64" => cmd_read(name, &args),
        "write" | "wf32" | "wf64" | "wu32" | "wu64" => cmd_write(name, &args),
        "find" => cmd_find(&args),
        "narrow" => cmd_narrow(&args),
        "pat" => cmd_pat(&args),
        "sample" => cmd_sample(&args),
        "freeze" => cmd_freeze(&args),
        "freezes" => Ok(FREEZES.lock().map(|f| f.iter().map(|z| format!("{:#x} {}\n", z.at, bytes_hex(&z.value))).collect()).unwrap_or_default()),
        "unfreeze" => {
            if let Ok(mut f) = FREEZES.lock() {
                match args.words.get(1) {
                    Some(a) => {
                        let a = hex(a).unwrap_or(0);
                        f.retain(|z| z.at != a);
                    }
                    None => f.clear(),
                }
            }
            Ok("ok".to_owned())
        }
        "watch" => cmd_watch(&args),
        "hits" => Ok(hits()),
        "unwatch" => {
            unwatch();
            Ok("ok".to_owned())
        }
        "press" | "hold" | "release" => cmd_press(name, &args),
        "call" => cmd_call(line),
        "alloc" => cmd_alloc(&args),
        "hook" => (|| {
            let base = BASE.load(Ordering::Relaxed);
            let at = hex(args.word(1)?)?;
            let at = if at < 0x1000_0000 { base + at } else { at };
            let len = args.word(2)?.parse::<usize>().map_err(|_| "LEN is a decimal byte count".to_string())?;
            super::hooklog::hook(base, at, len, args.num("max", 50.0)? as usize, hex(args.get("dump").unwrap_or("60"))?)
        })(),
        "hooklog" => Ok(super::hooklog::report()),
        "layoutfile" => Ok(format!("seen {} swapped {}", super::layout_file::SEEN.load(Ordering::Relaxed), super::layout_file::SWAPPED.load(Ordering::Relaxed))),
        "peek" => (|| {
            let base = BASE.load(Ordering::Relaxed);
            let at = hex(args.word(1)?)?;
            super::hooklog::peek(if at < 0x1000_0000 { base + at } else { at }, hex(args.word(2)?)?);
            Ok("ok".to_owned())
        })(),
        "unhook" => {
            super::hooklog::unhook();
            Ok("ok".to_owned())
        }
        _ => Err(format!("unknown command {name}")),
    };
    result.unwrap_or_else(|e| format!("error: {e}"))
}

fn state() -> String {
    let shape = SHAPE_NOW.load(Ordering::Relaxed);
    format!(
        "base={:#x} camera_open={} shape={}:{} layout_copy={:#x} layout_record={:#x} pad_hook={} watching={} game_thread={}",
        BASE.load(Ordering::Relaxed),
        CAMERA_OPEN.load(Ordering::Relaxed),
        shape >> 16,
        shape & 0xffff,
        FRAME_OWN.load(Ordering::Relaxed),
        FRAME_RECORD.load(Ordering::Relaxed),
        super::live::hooked(),
        WATCH_ON.load(Ordering::Relaxed),
        GAME_THREAD.load(Ordering::Relaxed),
    )
}

fn bytes_hex(b: &[u8]) -> String {
    b.iter().fold(String::new(), |mut s, x| {
        let _ = write!(s, "{x:02x}");
        s
    })
}

fn cmd_read(kind: &str, args: &Args) -> Result<String, String> {
    let at = hex(args.word(1)?)?;
    let n: usize = args.words.get(2).map_or(Ok(1), |v| v.parse().map_err(|_| "count must be a number".to_owned()))?;
    let size = match kind {
        "read" => 1,
        "f32" | "u32" => 4,
        _ => 8,
    };
    if n * size > 1 << 20 {
        return Err("too much at once (1 MB)".into());
    }
    let mut b = vec![0u8; n * size];
    if !read(at, &mut b) {
        return Err("cannot read there".into());
    }
    Ok(match kind {
        "read" => bytes_hex(&b),
        "f32" => b.chunks_exact(4).map(|c| format!("{} ", f32::from_le_bytes(c.try_into().unwrap_or_default()))).collect(),
        "f64" => b.chunks_exact(8).map(|c| format!("{} ", f64::from_le_bytes(c.try_into().unwrap_or_default()))).collect(),
        "u32" => b.chunks_exact(4).map(|c| format!("{:x} ", u32::from_le_bytes(c.try_into().unwrap_or_default()))).collect(),
        _ => b.chunks_exact(8).map(|c| format!("{:x} ", u64::from_le_bytes(c.try_into().unwrap_or_default()))).collect(),
    })
}

fn parse_hex_bytes(text: &str) -> Result<Vec<u8>, String> {
    if text.len() % 2 != 0 {
        return Err("hex bytes need an even length".into());
    }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).map_err(|_| "bad hex".to_owned())).collect()
}

fn encode(kind: &str, values: &[&str]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    for v in values {
        match kind {
            "wf32" | "f32" => out.extend_from_slice(&v.parse::<f32>().map_err(|_| format!("not a number: {v}"))?.to_le_bytes()),
            "wf64" | "f64" => out.extend_from_slice(&v.parse::<f64>().map_err(|_| format!("not a number: {v}"))?.to_le_bytes()),
            "wu32" | "u32" => out.extend_from_slice(&(hex(v)? as u32).to_le_bytes()),
            "wu64" | "u64" => out.extend_from_slice(&(hex(v)? as u64).to_le_bytes()),
            _ => out.extend(parse_hex_bytes(v)?),
        }
    }
    Ok(out)
}

fn cmd_write(kind: &str, args: &Args) -> Result<String, String> {
    let at = hex(args.word(1)?)?;
    let data = encode(kind, &args.words[2..])?;
    if data.is_empty() {
        return Err("nothing to write".into());
    }
    if write(at, &data) { Ok(format!("ok {} bytes", data.len())) } else { Err("cannot write there".into()) }
}

// ------------------------------------------------------------------ scans

/// Readable data memory: committed, read-write (not guard, no-cache or
/// write-combined), private or mapped; with `all`, image memory too.
fn regions(all: bool) -> Vec<MemoryInfo> {
    let mut out = Vec::new();
    let mut address = 0x1_0000usize;
    while address < 0x7fff_ffff_0000 {
        let Some(info) = query(address) else { break };
        let rw = matches!(info.protect & 0xff, 0x04 | 0x08 | 0x40 | 0x80) && info.protect & 0x700 == 0;
        let kind_ok = info.kind == 0x2_0000 || info.kind == 0x4_0000 || (all && info.kind == super::MEM_IMAGE);
        if info.state == super::MEM_COMMIT && rw && kind_ok {
            out.push(info);
        }
        address = info.base.saturating_add(info.size);
    }
    out
}

/// Calls look(address, bytes) over the memory to search: only pages in RAM
/// unless `all` (reading paged-out memory brings it back in).
fn each_chunk(args: &Args, mut look: impl FnMut(usize, &[u8]) -> bool) -> Result<(), String> {
    let lo = args.addr("lo", 0)?;
    let hi = args.addr("hi", usize::MAX)?;
    let all = args.get("all") == Some("1");
    let mut list: Vec<(usize, usize)> = Vec::new();
    for r in regions(false) {
        let (a, b) = (r.base.max(lo), (r.base + r.size).min(hi));
        if a < b {
            list.push((a & !(PAGE - 1), (b - (a & !(PAGE - 1)) + PAGE - 1) & !(PAGE - 1)));
        }
    }
    let mut stop = false;
    if all {
        let mut buffer = vec![0u8; 4 << 20];
        for (base, size) in list {
            let mut at = 0;
            while at < size && !stop {
                let n = (4usize << 20).min(size - at);
                if read(base + at, &mut buffer[..n]) {
                    stop = !look(base + at, &buffer[..n]);
                }
                at += n;
            }
        }
    } else {
        scan(&list, |at, chunk| {
            if !stop {
                stop = !look(at, chunk);
            }
        });
    }
    Ok(())
}

/// The candidates `narrow` keeps (sorted addresses).
static NARROW: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

/// Addresses holding the u32 V now; with earlier candidates (and no new=1), only
/// those that held the earlier values too.
fn cmd_narrow(args: &Args) -> Result<String, String> {
    let want = hex(args.word(1)?)? as u32;
    let fresh = args.num("new", 0.0)? != 0.0;
    let max = args.num("max", 50.0)? as usize;
    let started = Instant::now();
    let mut now: Vec<usize> = Vec::new();
    each_chunk(args, |at, chunk| {
        for (i, c) in chunk.chunks_exact(4).enumerate() {
            if u32::from_le_bytes([c[0], c[1], c[2], c[3]]) == want {
                now.push(at + i * 4);
            }
        }
        true
    })?;
    now.sort_unstable();
    let mut kept = NARROW.lock().map_err(|_| "narrow list poisoned".to_string())?;
    if fresh || kept.is_empty() {
        *kept = now;
    } else {
        let old = std::mem::take(&mut *kept);
        *kept = old.into_iter().filter(|a| now.binary_search(a).is_ok()).collect();
    }
    let mut out = format!("{} candidates in {:.2} s", kept.len(), started.elapsed().as_secs_f64());
    for a in kept.iter().take(max) {
        let _ = write!(out, "\n{a:#x}");
    }
    Ok(out)
}

fn cmd_find(args: &Args) -> Result<String, String> {
    let kind = args.word(1)?;
    let values = &args.words[2..];
    if values.is_empty() {
        return Err("no values".into());
    }
    let max = args.num("max", 2000.0)? as usize;
    let tol = args.num("tol", 0.0)?;
    let started = Instant::now();
    let mut hits: Vec<(usize, usize)> = Vec::new();
    let mut total = 0usize;
    match kind {
        "f32" | "u32" => {
            let want: Vec<u32> = if kind == "f32" {
                values.iter().map(|v| v.parse::<f32>().map(f32::to_bits).map_err(|_| format!("not a number: {v}"))).collect::<Result<_, _>>()?
            } else {
                values.iter().map(|v| hex(v).map(|x| x as u32)).collect::<Result<_, _>>()?
            };
            let floats: Vec<f32> = want.iter().map(|&b| f32::from_bits(b)).collect();
            let fuzzy = kind == "f32" && tol > 0.0;
            let tol = tol as f32;
            each_chunk(args, |at, chunk| {
                for (i, c) in chunk.chunks_exact(4).enumerate() {
                    let w = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                    let hit = if fuzzy {
                        let f = f32::from_bits(w);
                        floats.iter().position(|&v| (f - v).abs() <= tol)
                    } else {
                        want.iter().position(|&v| v == w)
                    };
                    if let Some(k) = hit {
                        total += 1;
                        if hits.len() < max {
                            hits.push((at + i * 4, k));
                        }
                    }
                }
                true
            })?;
        }
        "f64" | "u64" => {
            let want: Vec<u64> = if kind == "f64" {
                values.iter().map(|v| v.parse::<f64>().map(f64::to_bits).map_err(|_| format!("not a number: {v}"))).collect::<Result<_, _>>()?
            } else {
                values.iter().map(|v| hex(v).map(|x| x as u64)).collect::<Result<_, _>>()?
            };
            let floats: Vec<f64> = want.iter().map(|&b| f64::from_bits(b)).collect();
            let fuzzy = kind == "f64" && tol > 0.0;
            each_chunk(args, |at, chunk| {
                // Every 4-byte step: doubles in packed structs are not always 8-aligned.
                let mut i = 0;
                while i + 8 <= chunk.len() {
                    let w = u64::from_le_bytes(chunk[i..i + 8].try_into().unwrap_or_default());
                    let hit = if fuzzy {
                        let f = f64::from_bits(w);
                        floats.iter().position(|&v| (f - v).abs() <= tol)
                    } else {
                        want.iter().position(|&v| v == w)
                    };
                    if let Some(k) = hit {
                        total += 1;
                        if hits.len() < max {
                            hits.push((at + i, k));
                        }
                    }
                    i += 4;
                }
                true
            })?;
        }
        _ => return Err("kind is f32, f64, u32 or u64".into()),
    }
    let mut out = format!("{total} hits in {:.2} s\n", started.elapsed().as_secs_f32());
    for (a, k) in hits {
        let _ = writeln!(out, "{a:#x} {k}");
    }
    Ok(out)
}

enum Token {
    Exact(u32),
    Range(f32, f32),
    Any,
}

fn cmd_pat(args: &Args) -> Result<String, String> {
    let align = args.num("align", 4.0)? as usize;
    if align == 0 || align % 4 != 0 {
        return Err("align must be a multiple of 4".into());
    }
    let max = args.num("max", 500.0)? as usize;
    let mut tokens = Vec::new();
    for t in &args.words[1..] {
        tokens.push(if *t == "*" {
            Token::Any
        } else if let Some(h) = t.strip_prefix("u:") {
            Token::Exact(hex(h)? as u32)
        } else if let Some(r) = t.strip_prefix("r:") {
            let (a, b) = r.split_once(':').ok_or("r:LO:HI")?;
            Token::Range(a.parse().map_err(|_| "bad range")?, b.parse().map_err(|_| "bad range")?)
        } else {
            let f = t.strip_prefix("f:").unwrap_or(t);
            Token::Exact(f.parse::<f32>().map_err(|_| format!("bad token {t}"))?.to_bits())
        });
    }
    let anchor = tokens.iter().position(|t| matches!(t, Token::Exact(_))).ok_or("the pattern needs one exact value")?;
    let Token::Exact(anchor_value) = tokens[anchor] else { return Err("no anchor".into()) };
    let len = tokens.len() * 4;
    let started = Instant::now();
    let mut found: Vec<(usize, Vec<u32>)> = Vec::new();
    let mut total = 0usize;
    each_chunk(args, |at, chunk| {
        let mut i = anchor * 4;
        while i + 4 <= chunk.len() {
            let w = u32::from_le_bytes(chunk[i..i + 4].try_into().unwrap_or_default());
            let start = i - anchor * 4;
            if w == anchor_value && (at + start) % align == 0 && start + len <= chunk.len() {
                let words: Vec<u32> = chunk[start..start + len].chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap_or_default())).collect();
                let ok = tokens.iter().zip(&words).all(|(t, &w)| match t {
                    Token::Any => true,
                    Token::Exact(v) => *v == w,
                    Token::Range(a, b) => {
                        let f = f32::from_bits(w);
                        f >= *a && f <= *b
                    }
                });
                if ok {
                    total += 1;
                    if found.len() < max {
                        found.push((at + start, words));
                    }
                }
            }
            i += 4;
        }
        true
    })?;
    let mut out = format!("{total} hits in {:.2} s\n", started.elapsed().as_secs_f32());
    for (a, words) in found {
        let _ = write!(out, "{a:#x}");
        for (t, w) in tokens.iter().zip(words) {
            match t {
                Token::Exact(_) => {}
                _ => {
                    let _ = write!(out, " {}", f32::from_bits(w));
                }
            }
        }
        out.push('\n');
    }
    Ok(out)
}

fn cmd_sample(args: &Args) -> Result<String, String> {
    let at = hex(args.word(1)?)?;
    let n: usize = args.word(2)?.parse().map_err(|_| "count")?;
    let secs: f64 = args.word(3)?.parse().map_err(|_| "seconds")?;
    let step = Duration::from_micros((args.num("ms", 1.0)? * 1000.0) as u64);
    if n == 0 || n > 256 || secs > 60.0 {
        return Err("1..256 floats, at most 60 s".into());
    }
    let started = Instant::now();
    let mut last = vec![0u8; n * 4];
    let mut now = vec![0u8; n * 4];
    let mut out = String::new();
    let mut first = true;
    let mut lines = 0;
    while started.elapsed().as_secs_f64() < secs && lines < 2000 {
        if read(at, &mut now) && (first || now != last) {
            let _ = write!(out, "{:.1} ms:", started.elapsed().as_secs_f64() * 1000.0);
            for (i, c) in now.chunks_exact(4).enumerate() {
                if first || c != &last[i * 4..i * 4 + 4] {
                    let _ = write!(out, " [{}]{}", i, f32::from_le_bytes(c.try_into().unwrap_or_default()));
                }
            }
            out.push('\n');
            lines += 1;
            first = false;
            std::mem::swap(&mut last, &mut now);
        }
        std::thread::sleep(step);
    }
    Ok(out)
}

// ------------------------------------------------------------------ freeze

struct Freeze {
    at: usize,
    value: Vec<u8>,
    /// Written only while this address holds these bytes.
    guard: Option<(usize, Vec<u8>)>,
}

static FREEZES: Mutex<Vec<Freeze>> = Mutex::new(Vec::new());

fn cmd_freeze(args: &Args) -> Result<String, String> {
    let at = hex(args.word(1)?)?;
    let kind = args.word(2)?;
    let value = encode(kind, &args.words[3..])?;
    let guard = match args.get("if") {
        Some(g) => {
            let (a, h) = g.split_once(':').ok_or("if=ADDR:HEXBYTES")?;
            Some((hex(a)?, parse_hex_bytes(h)?))
        }
        None => None,
    };
    let mut f = FREEZES.lock().map_err(|_| "busy")?;
    f.retain(|z| z.at != at);
    f.push(Freeze { at, value, guard });
    Ok(format!("ok, {} frozen", f.len()))
}

fn freezer() {
    let mut buffer = Vec::new();
    loop {
        std::thread::sleep(Duration::from_millis(1));
        let Ok(f) = FREEZES.lock() else { continue };
        for z in f.iter() {
            if let Some((a, want)) = &z.guard {
                buffer.resize(want.len(), 0);
                if !read(*a, &mut buffer) || buffer != *want {
                    continue;
                }
            }
            buffer.resize(z.value.len(), 0);
            if read(z.at, &mut buffer) && buffer != z.value {
                write(z.at, &z.value);
            }
        }
    }
}

// ------------------------------------------------------------------ watch

static WATCH_ON: AtomicBool = AtomicBool::new(false);
static WATCH_LO: AtomicUsize = AtomicUsize::new(0);
static WATCH_HI: AtomicUsize = AtomicUsize::new(0);
static WATCH_PAGES_LO: AtomicUsize = AtomicUsize::new(0);
static WATCH_PAGES_HI: AtomicUsize = AtomicUsize::new(0);
static WATCH_PROTECT: AtomicU32 = AtomicU32::new(0);
static WATCH_READS: AtomicBool = AtomicBool::new(false);
static WATCH_UNTIL: AtomicU64 = AtomicU64::new(0);
static WATCH_START: AtomicU64 = AtomicU64::new(0);
static WATCH_EVENTS: AtomicU64 = AtomicU64::new(0);

const HIT_SLOTS: usize = 256;
const HIT_DEPTH: usize = 16;
/// Per hit: [ms, kind | thread << 8, rip, address, value after, stack rvas..]
const HIT_WORDS: usize = 5 + HIT_DEPTH;
static HITS_USED: AtomicUsize = AtomicUsize::new(0);
static HITS: [[AtomicU64; HIT_WORDS]; HIT_SLOTS] = [const { [const { AtomicU64::new(0) }; HIT_WORDS] }; HIT_SLOTS];

thread_local! {
    /// The page this thread is stepping over (guard is put back after one instruction),
    /// and the hit slot whose value is read then (+1; 0 = none).
    static STEPPING: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}

fn now_ms() -> u64 {
    super::now_ms()
}

fn cmd_watch(args: &Args) -> Result<String, String> {
    let at = hex(args.word(1)?)?;
    let n: usize = args.word(2)?.parse().map_err(|_| "size")?;
    let secs = args.num("secs", 10.0)?.clamp(0.1, 120.0);
    unwatch();
    let info = query(at).ok_or("no memory there")?;
    if info.state != super::MEM_COMMIT || info.protect & PAGE_GUARD != 0 {
        return Err("not committed, or already guarded".into());
    }
    let pages_lo = at & !(PAGE - 1);
    let pages_hi = (at + n.max(1) + PAGE - 1) & !(PAGE - 1);
    if pages_hi - pages_lo > 64 * PAGE || pages_hi > info.base + info.size {
        return Err("at most 64 pages, all in one region".into());
    }
    WATCH_LO.store(at, Ordering::SeqCst);
    WATCH_HI.store(at + n.max(1), Ordering::SeqCst);
    WATCH_PAGES_LO.store(pages_lo, Ordering::SeqCst);
    WATCH_PAGES_HI.store(pages_hi, Ordering::SeqCst);
    WATCH_PROTECT.store(info.protect, Ordering::SeqCst);
    WATCH_READS.store(args.get("reads") == Some("1"), Ordering::SeqCst);
    HITS_USED.store(0, Ordering::SeqCst);
    WATCH_EVENTS.store(0, Ordering::SeqCst);
    WATCH_START.store(now_ms(), Ordering::SeqCst);
    WATCH_UNTIL.store(now_ms() + (secs * 1000.0) as u64, Ordering::SeqCst);
    WATCH_ON.store(true, Ordering::SeqCst);
    guard_pages(true);
    let stopper = secs;
    let _ = std::thread::Builder::new().name("EnhancedCam watch".to_owned()).spawn(move || {
        std::thread::sleep(Duration::from_secs_f64(stopper));
        if now_ms() >= WATCH_UNTIL.load(Ordering::SeqCst) {
            unwatch();
        }
    });
    Ok(format!("watching {:#x}..{:#x} ({} pages) for {secs} s", at, at + n, (pages_hi - pages_lo) / PAGE))
}

fn guard_pages(on: bool) {
    let (lo, hi) = (WATCH_PAGES_LO.load(Ordering::SeqCst), WATCH_PAGES_HI.load(Ordering::SeqCst));
    if lo == 0 {
        return;
    }
    let protect = WATCH_PROTECT.load(Ordering::SeqCst);
    let mut old = 0u32;
    // SAFETY: committed pages checked when the watch started.
    unsafe { VirtualProtect(lo as *mut c_void, hi - lo, if on { protect | PAGE_GUARD } else { protect }, &mut old) };
}

fn unwatch() {
    if WATCH_ON.swap(false, Ordering::SeqCst) {
        guard_pages(false);
        // A thread mid-step may have put a guard back: take it off again.
        std::thread::sleep(Duration::from_millis(30));
        guard_pages(false);
    }
}

fn hits() -> String {
    let used = HITS_USED.load(Ordering::SeqCst).min(HIT_SLOTS);
    let base = BASE.load(Ordering::Relaxed) as u64;
    let mut out = format!("{} hits logged (page touches seen: {}), watching={}\n", used, WATCH_EVENTS.load(Ordering::SeqCst), WATCH_ON.load(Ordering::SeqCst));
    for slot in HITS.iter().take(used) {
        let w: Vec<u64> = slot.iter().map(|v| v.load(Ordering::SeqCst)).collect();
        let rip = w[2];
        let rip_text = if rip >= base && rip < base + 0x0c00_0000 { format!("rva {:#x}", rip - base) } else { format!("abs {rip:#x}") };
        let kind = match w[1] & 0xff {
            0 => "read",
            1 => "write",
            _ => "exec",
        };
        let _ = write!(out, "{} ms {} thread {} at {} addr {:#x} value {:#018x} f32 {} | stack", w[0], kind, w[1] >> 8, rip_text, w[3], w[4], f32::from_bits(w[4] as u32));
        for &s in w[5..].iter().take_while(|&&s| s != 0) {
            let _ = write!(out, " {s:x}");
        }
        out.push('\n');
    }
    out
}

unsafe extern "system" fn watch_handler(pointers: *mut super::ExceptionPointers) -> i32 {
    const GUARD_HIT: u32 = 0x8000_0001;
    const SINGLE_STEP: u32 = 0x8000_0004;
    const GO_ON: i32 = -1;
    const NOT_OURS: i32 = 0;
    const EFLAGS: usize = 0x44;
    const TRAP: u32 = 0x100;
    // SAFETY: the system passes valid pointers; offsets are those of
    // EXCEPTION_RECORD and the x64 CONTEXT.
    unsafe {
        let record = (*pointers).record;
        let context = (*pointers).context as *mut u8;
        let code = (record as *const u32).read();
        if code == SINGLE_STEP {
            let (page, slot) = STEPPING.with(|s| s.get());
            if page == 0 {
                return NOT_OURS;
            }
            STEPPING.with(|s| s.set((0, 0)));
            if slot != 0 {
                let addr = HITS[slot - 1][3].load(Ordering::Relaxed);
                let mut b = [0u8; 8];
                // The written value: the page has no guard until put back below.
                if read(addr as usize, &mut b) {
                    HITS[slot - 1][4].store(u64::from_le_bytes(b), Ordering::Relaxed);
                }
            }
            if WATCH_ON.load(Ordering::Relaxed) {
                let mut old = 0u32;
                VirtualProtect(page as *mut c_void, PAGE, WATCH_PROTECT.load(Ordering::Relaxed) | PAGE_GUARD, &mut old);
            }
            let flags = (context.add(EFLAGS) as *mut u32).read();
            (context.add(EFLAGS) as *mut u32).write(flags & !TRAP);
            return GO_ON;
        }
        if code != GUARD_HIT || (record.add(0x18) as *const u32).read() < 2 {
            return NOT_OURS;
        }
        let kind = (record.add(0x20) as *const u64).read();
        let address = (record.add(0x28) as *const usize).read();
        let (lo, hi) = (WATCH_PAGES_LO.load(Ordering::Relaxed), WATCH_PAGES_HI.load(Ordering::Relaxed));
        if address < lo || address >= hi {
            return NOT_OURS;
        }
        // Ours (the guard is gone now): note it if wanted, step one instruction, put the guard back.
        WATCH_EVENTS.fetch_add(1, Ordering::Relaxed);
        let mut slot_plus = 0;
        let wanted = address >= WATCH_LO.load(Ordering::Relaxed) && address < WATCH_HI.load(Ordering::Relaxed) && (kind == 1 || WATCH_READS.load(Ordering::Relaxed));
        if WATCH_ON.load(Ordering::Relaxed) && wanted {
            let slot = HITS_USED.fetch_add(1, Ordering::Relaxed);
            if slot < HIT_SLOTS {
                let out = &HITS[slot];
                let rip = (context.add(0xf8) as *const u64).read();
                let rsp = (context.add(0x98) as *const usize).read();
                let base = BASE.load(Ordering::Relaxed);
                out[0].store(now_ms().saturating_sub(WATCH_START.load(Ordering::Relaxed)), Ordering::Relaxed);
                out[1].store(kind.min(2) | (u64::from(GetCurrentThreadId()) << 8), Ordering::Relaxed);
                out[2].store(rip, Ordering::Relaxed);
                out[3].store(address as u64, Ordering::Relaxed);
                out[4].store(0, Ordering::Relaxed);
                let stack_top: usize;
                std::arch::asm!("mov {}, gs:[8]", out(reg) stack_top);
                let mut n = 5;
                let mut at = rsp;
                while n < HIT_WORDS && at + 8 <= stack_top && at < rsp + 0x2000 {
                    let v = (at as *const usize).read();
                    if v > base && v < base + 0x0c00_0000 {
                        out[n].store((v - base) as u64, Ordering::Relaxed);
                        n += 1;
                    }
                    at += 8;
                }
                while n < HIT_WORDS {
                    out[n].store(0, Ordering::Relaxed);
                    n += 1;
                }
                slot_plus = slot + 1;
            }
        }
        if now_ms() > WATCH_UNTIL.load(Ordering::Relaxed) {
            WATCH_ON.store(false, Ordering::Relaxed);
        }
        STEPPING.with(|s| s.set((address & !(PAGE - 1), slot_plus)));
        let flags = (context.add(EFLAGS) as *mut u32).read();
        (context.add(EFLAGS) as *mut u32).write(flags | TRAP);
        GO_ON
    }
}

// ------------------------------------------------------------------ buttons

/// Input devices: the game's update of one (hooked in live.rs) reads the pad
/// and sets its button mask at +0x30 (RAGE order); the controls read that
/// mask later in the frame. Injected buttons are added after the update.
const DEVICE_TABLE: usize = 0xa94_3df8;
const DEVICE_INLINE: usize = 0xa94_3e18;
const DEVICE_SIZE: usize = 0x498;
const DEVICE_MASK: usize = 0x30;
/// Which device the pad in use reads.
const PAD_DEVICE_INDEX: usize = 0x250;
const BUTTONS: [(&str, u32); 16] = [
    ("l2", 0x1),
    ("r2", 0x2),
    ("l1", 0x4),
    ("r1", 0x8),
    ("triangle", 0x10),
    ("circle", 0x20),
    ("cross", 0x40),
    ("square", 0x80),
    ("select", 0x100),
    ("l3", 0x200),
    ("r3", 0x400),
    ("start", 0x800),
    ("up", 0x1000),
    ("right", 0x2000),
    ("down", 0x4000),
    ("left", 0x8000),
];

static STARTED: AtomicBool = AtomicBool::new(false);
static INJECT: AtomicU32 = AtomicU32::new(0);
static INJECT_UNTIL: AtomicU64 = AtomicU64::new(0);

/// The device the pad in use reads.
fn device_in_use(base: usize) -> Option<usize> {
    let index = super::u32_at(base + super::PAD_IN_USE)? as usize;
    if index >= 4 {
        return None;
    }
    let device = super::u32_at(base + super::PADS + index * super::PAD_SIZE + PAD_DEVICE_INDEX)? as usize;
    if device >= 4 {
        return None;
    }
    let listed = super::u64_at(base + DEVICE_TABLE + device * 8)?;
    Some(if listed != 0 { listed } else { base + DEVICE_INLINE + device * DEVICE_SIZE })
}

/// Game functions queued by `call`, run on the game's thread inside the
/// input update: (batch id, [(address, four arguments)]).
type CallBatch = (u64, Vec<(usize, [usize; 4])>);
static CALLS: Mutex<Vec<CallBatch>> = Mutex::new(Vec::new());
static CALL_RESULTS: Mutex<Vec<(u64, String)>> = Mutex::new(Vec::new());
static CALL_NEXT: AtomicU64 = AtomicU64::new(1);
static GAME_THREAD: AtomicU32 = AtomicU32::new(0);

/// `call ADDR [a1..a4] [| ADDR ...]`: runs game functions (an address under
/// 0x1000_0000 is taken as an offset in the game) one after another on the
/// game's thread, in one input update, and answers their results.
/// A zeroed buffer that is never freed (research: e.g. a bigger layout).
fn cmd_alloc(args: &Args) -> Result<String, String> {
    let n = hex(args.word(1)?)?.clamp(1, 1 << 24);
    Ok(format!("{:#x}", Box::leak(vec![0u8; n].into_boxed_slice()).as_ptr() as usize))
}

fn cmd_call(line: &str) -> Result<String, String> {
    let base = BASE.load(Ordering::Relaxed);
    if !super::live::hooked() {
        return Err("no input hook: calls cannot run".into());
    }
    let mut batch = Vec::new();
    for part in line.trim_start().trim_start_matches("call").split('|') {
        let words: Vec<&str> = part.split_whitespace().collect();
        let Some(first) = words.first() else { continue };
        let mut at = hex(first)?;
        if at < 0x1000_0000 {
            at += base;
        }
        if query(at).is_none_or(|i| i.protect & 0xf0 == 0) {
            return Err(format!("{at:#x} is not code"));
        }
        let mut args = [0usize; 4];
        for (i, w) in words.iter().skip(1).take(4).enumerate() {
            args[i] = hex(w)?;
        }
        batch.push((at, args));
    }
    if batch.is_empty() {
        return Err("call ADDR [args] [| ADDR [args]]".into());
    }
    let id = CALL_NEXT.fetch_add(1, Ordering::Relaxed);
    CALLS.lock().map_err(|_| "busy")?.push((id, batch));
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(5));
        if let Ok(mut r) = CALL_RESULTS.lock()
            && let Some(i) = r.iter().position(|(rid, _)| *rid == id)
        {
            return Ok(r.swap_remove(i).1);
        }
    }
    if let Ok(mut c) = CALLS.lock() {
        c.retain(|(cid, _)| *cid != id);
    }
    Err("the game did not run it within 3 s".into())
}

fn run_calls() {
    let Ok(mut pending) = CALLS.try_lock() else { return };
    if pending.is_empty() {
        return;
    }
    let batches = std::mem::take(&mut *pending);
    drop(pending);
    for (id, batch) in batches {
        let mut out = String::new();
        for (at, a) in batch {
            // SAFETY: a research command: the caller named a game function
            // and its arguments; it runs where the game's own code runs.
            let r = unsafe { std::mem::transmute::<usize, extern "C" fn(usize, usize, usize, usize) -> usize>(at)(a[0], a[1], a[2], a[3]) };
            let _ = writeln!(out, "{at:#x} -> {r:#x}");
        }
        if let Ok(mut r) = CALL_RESULTS.lock() {
            r.push((id, out));
        }
    }
}

/// Runs after each input-device update, on the game's thread (called by the
/// hook in live.rs while the probe is on): queued calls and injected buttons.
pub fn after_device_update(device: *mut u8) {
    if !STARTED.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: plain Win32 call.
    GAME_THREAD.store(unsafe { GetCurrentThreadId() }, Ordering::Relaxed);
    run_calls();
    let mask = INJECT.load(Ordering::Relaxed);
    if mask != 0 {
        if now_ms() > INJECT_UNTIL.load(Ordering::Relaxed) {
            INJECT.store(0, Ordering::Relaxed);
        } else if device_in_use(BASE.load(Ordering::Relaxed)) == Some(device as usize) {
            // SAFETY: the device the game just updated; the mask is a field of it.
            unsafe {
                let at = device.add(DEVICE_MASK) as *mut u32;
                at.write(at.read() | mask);
            }
        }
    }
}

fn cmd_press(name: &str, args: &Args) -> Result<String, String> {
    if !super::live::hooked() {
        return Err("button injection is not in".into());
    }
    if name == "release" {
        INJECT.store(0, Ordering::SeqCst);
        return Ok("ok".into());
    }
    let mut mask = 0u32;
    for b in args.word(1)?.split(',') {
        mask |= BUTTONS.iter().find(|(n, _)| *n == b).ok_or_else(|| format!("unknown button {b}"))?.1;
    }
    let ms = if name == "hold" { 10 * 60 * 1000 } else { args.words.get(2).map_or(Ok(100), |v| v.parse::<u64>().map_err(|_| "ms"))? };
    INJECT_UNTIL.store(now_ms() + ms, Ordering::SeqCst);
    INJECT.store(mask, Ordering::SeqCst);
    if name == "press" {
        // Answer once the press is over, so scripts can go step by step.
        std::thread::sleep(Duration::from_millis(ms + 20));
    }
    Ok("ok".into())
}
