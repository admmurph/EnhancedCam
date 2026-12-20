//! Research only (probe = 1): log calls of any game function.
//!
//! `hook ADDR LEN [max=N] [dump=HEX]`: LEN bytes at ADDR (whole instructions, none
//! rip-relative: check first) are moved into a stub that saves the argument
//! registers, logs them, runs the moved bytes and jumps back. Each logged call:
//! rcx rdx r8 r9 and the 5th/6th stack arguments, the return address (rva), and
//! `dump` bytes at each argument that points at readable memory, with any text
//! that a pointer inside those bytes leads to. `hooklog` reads the log,
//! `unhook` puts the bytes back (the stub stays, unused).

use super::read;
use std::ffi::c_void;
use std::fmt::Write as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn VirtualAlloc(address: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
    fn VirtualProtect(address: *mut c_void, size: usize, protect: u32, old: *mut u32) -> i32;
    fn GetCurrentThreadId() -> u32;
}

struct Hook {
    at: usize,
    original: Vec<u8>,
}

static HOOK: Mutex<Option<Hook>> = Mutex::new(None);
static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
static CALLS: AtomicUsize = AtomicUsize::new(0);
static MAX: AtomicUsize = AtomicUsize::new(50);
static DUMP: AtomicUsize = AtomicUsize::new(0x60);
static BASE: AtomicUsize = AtomicUsize::new(0);
/// Also logged with each call: LEN bytes at this address (0 = none), as text where printable.
static PEEK_AT: AtomicUsize = AtomicUsize::new(0);
static PEEK_LEN: AtomicUsize = AtomicUsize::new(0);

fn text_at(at: usize) -> Option<String> {
    let mut b = [0u8; 96];
    if !read(at, &mut b) {
        return None;
    }
    let end = b.iter().position(|&c| c == 0)?;
    (end >= 4 && b[..end].iter().all(|&c| (32..127).contains(&c))).then(|| String::from_utf8_lossy(&b[..end]).into_owned())
}

fn dump(out: &mut String, name: &str, at: u64) {
    let n = DUMP.load(Ordering::Relaxed);
    let mut b = vec![0u8; n];
    if at < 0x10000 || !read(at as usize, &mut b) {
        return;
    }
    let _ = write!(out, "\n  [{name}] ");
    for c in &b {
        let _ = write!(out, "{c:02x}");
    }
    if let Some(t) = text_at(at as usize) {
        let _ = write!(out, " \"{t}\"");
    }
    for (i, q) in b.as_chunks::<8>().0.iter().enumerate() {
        let p = u64::from_le_bytes(*q);
        if p > 0x10000
            && let Some(t) = text_at(p as usize)
        {
            let _ = write!(out, "\n    +{:#x} -> \"{t}\"", i * 8);
        }
    }
}

/// Called by the stub with the saved registers: rax r11 r10 r9 r8 rdx rcx, return address, caller's stack.
extern "C" fn logger(saved: *const u64) {
    let n = CALLS.fetch_add(1, Ordering::Relaxed);
    if n >= MAX.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: the stub passes its own stack block, 14 words of which are always there.
    let r = unsafe { std::slice::from_raw_parts(saved, 14) };
    let base = BASE.load(Ordering::Relaxed) as u64;
    let ret = r[7].wrapping_sub(base);
    // SAFETY: plain call.
    let thread = unsafe { GetCurrentThreadId() };
    let mut out = format!(
        "#{n} thread {thread} ret {ret:#x} rcx {:#x} rdx {:#x} r8 {:#x} r9 {:#x} a5 {:#x} a6 {:#x}",
        r[6], r[5], r[4], r[3], r[12], r[13]
    );
    for (name, v) in [("rcx", r[6]), ("rdx", r[5]), ("r8", r[4]), ("r9", r[3])] {
        dump(&mut out, name, v);
    }
    let (peek, len) = (PEEK_AT.load(Ordering::Relaxed), PEEK_LEN.load(Ordering::Relaxed));
    let mut b = vec![0u8; len];
    if len > 0 && read(peek, &mut b) {
        let shown: String = b.iter().map(|&c| if (32..127).contains(&c) { c as char } else { '.' }).collect();
        let _ = write!(out, "\n  peek {}", shown);
    }
    if let Ok(mut l) = LOG.lock() {
        l.push(out);
    }
}

fn patch(at: usize, bytes: &[u8]) -> bool {
    let mut old = 0u32;
    // SAFETY: game code, made writable for the copy and put back.
    unsafe {
        if VirtualProtect(at as *mut c_void, bytes.len(), 0x40, &mut old) == 0 {
            return false;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len());
        VirtualProtect(at as *mut c_void, bytes.len(), old, &mut old);
    }
    true
}

/// A 4 KiB executable block within 2 GiB below `near` (for 5-byte jumps), else anywhere.
fn alloc_near(near: usize) -> (*mut c_void, bool) {
    for k in 1..0x7000usize {
        let Some(want) = (near & !0xffff).checked_sub(k * 0x1_0000) else { break };
        // SAFETY: asking for a block at a free address; null when it is taken.
        let got = unsafe { VirtualAlloc(want as *mut c_void, 4096, 0x3000, 0x40) };
        if !got.is_null() {
            return (got, true);
        }
    }
    // SAFETY: plain allocation.
    (unsafe { VirtualAlloc(std::ptr::null_mut(), 4096, 0x3000, 0x40) }, false)
}

pub fn peek(at: usize, len: usize) {
    PEEK_AT.store(at, Ordering::Relaxed);
    PEEK_LEN.store(len.min(0x4000), Ordering::Relaxed);
}

pub fn hook(base: usize, at: usize, len: usize, max: usize, dump: usize) -> Result<String, String> {
    if !(5..=40).contains(&len) {
        return Err("LEN must be 5..40 whole instructions".into());
    }
    unhook();
    BASE.store(base, Ordering::Relaxed);
    MAX.store(max, Ordering::Relaxed);
    DUMP.store(dump.clamp(8, 0x400) & !7, Ordering::Relaxed);
    CALLS.store(0, Ordering::Relaxed);
    if let Ok(mut l) = LOG.lock() {
        l.clear();
    }
    let mut original = vec![0u8; len];
    if !read(at, &mut original) {
        return Err("cannot read there".into());
    }
    let mut s: Vec<u8> = Vec::with_capacity(160);
    s.extend([0x51, 0x52, 0x41, 0x50, 0x41, 0x51, 0x41, 0x52, 0x41, 0x53, 0x50]);
    s.extend([0x48, 0x81, 0xec, 0x80, 0, 0, 0]);
    for i in 0..6u8 {
        s.extend([0xf3, 0x0f, 0x7f, 0x44 | (i << 3), 0x24, 0x20 + 16 * i]);
    }
    s.extend([0x48, 0x8d, 0x8c, 0x24, 0x80, 0, 0, 0]);
    s.extend([0x48, 0xb8]);
    s.extend((logger as extern "C" fn(*const u64) as usize as u64).to_le_bytes());
    s.extend([0xff, 0xd0]);
    for i in 0..6u8 {
        s.extend([0xf3, 0x0f, 0x6f, 0x44 | (i << 3), 0x24, 0x20 + 16 * i]);
    }
    s.extend([0x48, 0x81, 0xc4, 0x80, 0, 0, 0]);
    s.extend([0x58, 0x41, 0x5b, 0x41, 0x5a, 0x41, 0x59, 0x41, 0x58, 0x5a, 0x59]);
    s.extend(&original);
    s.extend([0xff, 0x25, 0, 0, 0, 0]);
    s.extend(((at + len) as u64).to_le_bytes());
    let (stub, near) = alloc_near(at);
    if stub.is_null() {
        return Err("no memory for the stub".into());
    }
    let rel = (stub as i64) - (at as i64 + 5);
    let short = near && i32::try_from(rel).is_ok();
    if !short && len < 14 {
        return Err("no memory near the code for a 5-byte jump; LEN must be 14+".into());
    }
    // SAFETY: 4096 bytes, the stub is far smaller.
    unsafe { std::ptr::copy_nonoverlapping(s.as_ptr(), stub.cast::<u8>(), s.len()) };
    let mut jump = vec![0x90u8; len];
    if short {
        jump[0] = 0xe9;
        jump[1..5].copy_from_slice(&(rel as i32).to_le_bytes());
    } else {
        jump[..6].copy_from_slice(&[0xff, 0x25, 0, 0, 0, 0]);
        jump[6..14].copy_from_slice(&(stub as u64).to_le_bytes());
    }
    if !patch(at, &jump) {
        return Err("cannot change the code".into());
    }
    if let Ok(mut h) = HOOK.lock() {
        *h = Some(Hook { at, original });
    }
    Ok(format!("hooked {at:#x} ({len} bytes) -> stub {stub:p}"))
}

pub fn unhook() {
    if let Ok(mut h) = HOOK.lock()
        && let Some(old) = h.take()
    {
        patch(old.at, &old.original);
    }
}

pub fn report() -> String {
    let mut out = format!("calls {}", CALLS.load(Ordering::Relaxed));
    if let Ok(l) = LOG.lock() {
        for e in l.iter() {
            out.push('\n');
            out.push_str(e);
        }
    }
    out
}
