//! The camera screen's layout as the game opens it.
//!
//! The game copies each UI layout into memory and opens it through its memory
//! device by name, `memory:$<address>,<size>,0:`, with its stream open
//! function OPEN_BY_NAME (rcx = name, edx = mode). The mod's code in front of
//! that function looks at each such name; when it points at the camera's
//! layout (an RBF0 file with MV_Phone_Camera at 0x118), the mod hands the game
//! the name of its own copy instead, made by `make` from the game's bytes.
//! This happens on every opening of the camera, before the screen is built.

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn VirtualAlloc(address: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
    fn VirtualProtect(address: *mut c_void, size: usize, protect: u32, old: *mut u32) -> i32;
}

const OPEN_BY_NAME: usize = 0x197_2d70;
/// push rsi; push rdi; push rbx; sub rsp, 0x20; mov ebx, edx; mov rdi, rcx
const OPEN_BYTES: [u8; 12] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x89, 0xd3, 0x48, 0x89, 0xcf];
const NAME_AT: usize = 0x118;
const NAME: &[u8] = b"MV_Phone_Camera";

/// Makes the layout the game is to use from the game's own bytes (None = the game's own).
pub type Maker = fn(&[u8]) -> Option<Vec<u8>>;
static MAKER: Mutex<Option<Maker>> = Mutex::new(None);
/// How many times the camera layout was handed over, and how many times it was seen.
pub static SWAPPED: AtomicUsize = AtomicUsize::new(0);
pub static SEEN: AtomicUsize = AtomicUsize::new(0);
/// The copies handed to the game, kept for good (the game reads them by address
/// while it builds the screen): the last few, by content.
static KEPT: Mutex<Vec<(Vec<u8>, Vec<u8>)>> = Mutex::new(Vec::new());

/// Research (probe = 1, research builds): a layout file put beside the mod replaces the camera's.
pub static TEST_FILE: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
pub fn test_file() -> Option<Vec<u8>> {
    std::fs::read(TEST_FILE.get()?).ok().filter(|d| d.starts_with(b"RBF0"))
}

pub fn set_maker(maker: Maker) {
    if let Ok(mut m) = MAKER.lock() {
        *m = Some(maker);
    }
}

/// "memory:$<hex>,<dec>,<dec>:..." -> (address, size)
fn memory_name(name: &[u8]) -> Option<(usize, usize)> {
    let rest = name.strip_prefix(b"memory:$")?;
    let comma = rest.iter().position(|&c| c == b',')?;
    let at = usize::from_str_radix(std::str::from_utf8(&rest[..comma]).ok()?, 16).ok()?;
    let rest = &rest[comma + 1..];
    let end = rest.iter().position(|&c| c == b',' || c == b':')?;
    let size = std::str::from_utf8(&rest[..end]).ok()?.parse::<usize>().ok()?;
    Some((at, size))
}

/// Called before each stream open by name; returns the name to open.
extern "C" fn filter(name: *const u8) -> *const u8 {
    if name.is_null() {
        return name;
    }
    let mut head = [0u8; 64];
    if !super::read(name as usize, &mut head) {
        return name;
    }
    let len = head.iter().position(|&c| c == 0).unwrap_or(64);
    let Some((at, size)) = memory_name(&head[..len]) else { return name };
    if !(NAME_AT + NAME.len()..=1 << 20).contains(&size) {
        return name;
    }
    let mut start = [0u8; NAME_AT + 16];
    if !super::read(at, &mut start) || &start[..4] != b"RBF0" || &start[NAME_AT..NAME_AT + NAME.len()] != NAME {
        return name;
    }
    SEEN.fetch_add(1, Ordering::Relaxed);
    let mut game = vec![0u8; size];
    if !super::read(at, &mut game) {
        return name;
    }
    let Some(maker) = MAKER.lock().ok().and_then(|m| *m) else { return name };
    let Some(made) = maker(&game) else { return name };
    let Ok(mut kept) = KEPT.lock() else { return name };
    let index = match kept.iter().position(|(data, _)| *data == made) {
        Some(i) => i,
        None => {
            let mut text = format!("memory:${:016X},{},0:", made.as_ptr() as usize, made.len()).into_bytes();
            text.push(0);
            if kept.len() >= 16 {
                // Old copies are leaked rather than freed: the game may still hold one.
                let (data, text) = kept.remove(0);
                std::mem::forget(data);
                std::mem::forget(text);
            }
            kept.push((made, text));
            kept.len() - 1
        }
    };
    SWAPPED.fetch_add(1, Ordering::Relaxed);
    kept[index].1.as_ptr()
}

/// A 4 KiB executable block within 2 GiB below `near`.
fn alloc_near(near: usize) -> Option<*mut u8> {
    for k in 1..0x7000usize {
        let want = (near & !0xffff).checked_sub(k * 0x1_0000)?;
        // SAFETY: asking for a block at a free address; null when it is taken.
        let got = unsafe { VirtualAlloc(want as *mut c_void, 4096, 0x3000, 0x40) };
        if !got.is_null() {
            return Some(got.cast());
        }
    }
    None
}

pub fn install(base: usize) -> Result<(), String> {
    hook_entry(base + OPEN_BY_NAME, &OPEN_BYTES, filter as extern "C" fn(*const u8) -> *const u8 as usize, After::SetRcx)
        .map_err(|e| format!("the game's file opening code: {e}"))
}

/// What the game function does after the callback in front of it.
#[derive(Clone, Copy, PartialEq)]
pub enum After {
    /// Runs as it would have.
    Continue,
    /// Runs with the callback's result as its rcx.
    SetRcx,
    /// Returns at once (without running) when the callback's result has its low byte set.
    MaySkip,
}

/// Puts a call to `callback(rcx, rdx, r8, r9)` in front of the game function
/// at `at`, whose first bytes (whole instructions, none relative to rip) are
/// `code`; see `After` for what follows it.
pub fn hook_entry(at: usize, code: &[u8], callback: usize, after: After) -> Result<(), String> {
    let mut now = vec![0u8; code.len()];
    if code.len() < 5 || !super::read(at, &mut now) || now != code {
        return Err("not as expected".into());
    }
    let stub = alloc_near(at).ok_or("no memory near the game's code")?;
    let mut s: Vec<u8> = Vec::with_capacity(96);
    s.extend([0x51, 0x52, 0x41, 0x50, 0x41, 0x51, 0x41, 0x52, 0x41, 0x53]); // push rcx rdx r8 r9 r10 r11
    s.extend([0x48, 0x83, 0xec, 0x28]); // sub rsp, 0x28
    s.extend([0x48, 0xb8]); // mov rax, callback
    s.extend((callback as u64).to_le_bytes());
    s.extend([0xff, 0xd0]); // call rax
    if after == After::SetRcx {
        s.extend([0x48, 0x89, 0x44, 0x24, 0x50]); // mov [rsp + 0x50], rax  (the saved rcx)
    }
    s.extend([0x48, 0x83, 0xc4, 0x28]); // add rsp, 0x28
    s.extend([0x41, 0x5b, 0x41, 0x5a, 0x41, 0x59, 0x41, 0x58, 0x5a, 0x59]); // pop r11 r10 r9 r8 rdx rcx
    if after == After::MaySkip {
        s.extend([0x84, 0xc0, 0x74, 0x01, 0xc3]); // test al, al; jz +1; ret
    }
    s.extend(code);
    s.extend([0xff, 0x25, 0, 0, 0, 0]);
    s.extend(((at + code.len()) as u64).to_le_bytes());
    // SAFETY: the fresh 4 KiB block, filled before anything jumps to it.
    unsafe { std::ptr::copy_nonoverlapping(s.as_ptr(), stub, s.len()) };
    let rel = i32::try_from(stub as i64 - (at as i64 + 5)).map_err(|_| "the code block is too far away")?;
    let mut jump = vec![0x90u8; code.len()];
    jump[0] = 0xe9;
    jump[1..5].copy_from_slice(&rel.to_le_bytes());
    let mut old = 0u32;
    // SAFETY: the checked game code, made writable for the copy and put back.
    unsafe {
        if VirtualProtect(at as *mut c_void, jump.len(), 0x40, &mut old) == 0 {
            return Err("cannot change the game's code".into());
        }
        std::ptr::copy_nonoverlapping(jump.as_ptr(), at as *mut u8, jump.len());
        VirtualProtect(at as *mut c_void, jump.len(), old, &mut old);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_memory_names() {
        assert_eq!(memory_name(b"memory:$0000001D0404A000,15944,0:"), Some((0x1d_0404_a000, 15944)));
        assert_eq!(memory_name(b"memory:$0000001D01F72000,5463,0:str:00074(1063869)"), Some((0x1d_01f7_2000, 5463)));
        assert_eq!(memory_name(b"platform:/x.rbf"), None);
    }
}
