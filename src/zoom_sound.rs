//! The phone camera's zoom sound (ini zoom_sound).
//!
//! The camera script plays it with the native _AUDIO_SOUNDBANK_SOUND_PLAY
//! (args: the sound's handle, its settings, an index, and its name hash
//! ZOOM_SOUND) when the game's own zoom step changes, which with the mod's
//! steps happens at odd times. The mod's code in front of that native:
//! - 0: leaves it alone;
//! - 1: drops the zoom sound while the phone camera is up (mute);
//! - 2: drops the game's own and plays it itself, once for each zoom change the
//!   mod makes, with the handle and settings the script last used, stopping it
//!   first so two never sound over each other.

use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU8, AtomicUsize, Ordering};

/// _AUDIO_SOUNDBANK_SOUND_PLAY's handler.
const SOUND_PLAY: usize = 0x4bf_2140;
/// push rsi; sub rsp, 0x30; cmp dword ptr [rcx + 0x10], 0; mov rsi, rcx
const SOUND_PLAY_BYTES: [u8; 12] = [0x56, 0x48, 0x83, 0xec, 0x30, 0x83, 0x79, 0x10, 0x00, 0x48, 0x89, 0xce];
/// _AUDIO_SOUNDBANK_SOUND_STOP's handler (handle, 0).
const SOUND_STOP: usize = 0x4bf_2340;
/// push rsi; push rdi; sub rsp, 0x28; cmp dword ptr [rcx + 0x10], 0
const SOUND_STOP_BYTES: [u8; 10] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x83, 0x79, 0x10, 0x00];
/// The camera's zoom sound (name hash).
const ZOOM_SOUND: u32 = 0xf007_c90c;
/// How long after the camera's last update it still counts as up.
const UP_FOR_MS: u64 = 500;

pub static MODE: AtomicU8 = AtomicU8::new(0);
static BASE: AtomicUsize = AtomicUsize::new(0);
/// The bytes of the sound's settings the game reads.
const PARAMS: usize = 0x50;

/// What the script last played the zoom sound with. The settings sit at +8,
/// so that, like the script's, they start 8 bytes past a 16-byte boundary (the
/// game reads 16 bytes at +0x28 of them as one aligned block).
#[repr(C, align(16))]
struct Kept {
    bytes: [u8; PARAMS + 8],
    handle: u64,
    ready: bool,
}
static KEPT: Mutex<Kept> = Mutex::new(Kept { bytes: [0; PARAMS + 8], handle: 0, ready: false });
/// Zoom changes asked to sound, and those played.
static ASKED: AtomicU32 = AtomicU32::new(0);
static PLAYED: AtomicU32 = AtomicU32::new(0);
/// For the log: sounds the mod played, and the game's it dropped, since the camera opened.
static SOUNDED: AtomicU32 = AtomicU32::new(0);
static DROPPED: AtomicU32 = AtomicU32::new(0);

thread_local! {
    /// The mod's own play, let through its own filter.
    static OWN: Cell<bool> = const { Cell::new(false) };
}

pub fn install(base: usize) -> Result<(), String> {
    let mut code = [0u8; 10];
    if !super::read(base + SOUND_STOP, &mut code) || code != SOUND_STOP_BYTES {
        return Err("the game's sound stopping code is not as expected".into());
    }
    super::layout_file::hook_entry(base + SOUND_PLAY, &SOUND_PLAY_BYTES, filter as extern "C" fn(usize) -> u8 as usize, super::layout_file::After::MaySkip)
        .map_err(|e| format!("the game's sound playing code: {e}"))?;
    BASE.store(base, Ordering::Release);
    Ok(())
}

fn camera_up() -> bool {
    let seen = super::SEEN_MS.load(Ordering::Relaxed);
    seen != 0 && super::now_ms().saturating_sub(seen) < UP_FOR_MS
}

/// Before each play: 1 = drop it. The native's arguments: the sound's handle,
/// a pointer to its settings (PARAMS bytes, in the script's memory), the
/// script's index for it, and the sound's name hash.
extern "C" fn filter(context: usize) -> u8 {
    let mode = MODE.load(Ordering::Relaxed);
    if mode == 0 || OWN.with(Cell::get) || !camera_up() {
        return 0;
    }
    let mut at = [0u8; 8];
    let mut args = [0u8; 32];
    if !super::read(context, &mut at) || !super::read(usize::from_le_bytes(at), &mut args) {
        return 0;
    }
    let word = |i: usize| u64::from_le_bytes(args[i * 8..i * 8 + 8].try_into().unwrap_or_default());
    if word(3) as u32 != ZOOM_SOUND {
        return 0;
    }
    if mode == 2 {
        // Kept for the mod's own plays: the handle and a copy of the settings.
        let mut params = [0u8; PARAMS];
        if super::read(word(1) as usize, &mut params)
            && let Ok(mut kept) = KEPT.lock()
        {
            kept.handle = word(0);
            kept.bytes[8..8 + PARAMS].copy_from_slice(&params);
            let first_seen = !kept.ready;
            kept.ready = true;
            if first_seen && PLAYED.load(Ordering::Relaxed) == ASKED.load(Ordering::Relaxed) {
                // The mod had nothing to play its own with yet: this one sounds.
                return 0;
            }
        }
    }
    DROPPED.fetch_add(1, Ordering::Relaxed);
    1
}

/// A zoom change the mod made (mode 2 sounds it).
pub fn ask() {
    if MODE.load(Ordering::Relaxed) == 2 {
        ASKED.fetch_add(1, Ordering::Relaxed);
    }
}

/// On the game's thread while the camera is up: plays what was asked.
pub fn tick() {
    let asked = ASKED.load(Ordering::Relaxed);
    if PLAYED.swap(asked, Ordering::Relaxed) == asked || MODE.load(Ordering::Relaxed) != 2 {
        return;
    }
    let base = BASE.load(Ordering::Acquire);
    let Ok(kept) = KEPT.try_lock() else { return };
    if base == 0 || !kept.ready {
        return;
    }
    let settings = kept.bytes[8..].as_ptr() as u64;
    let native = |at: usize, second: u64| {
        let mut args = [kept.handle, second, 0, u64::from(ZOOM_SOUND)];
        let mut call = super::NativeCall { args: args.as_mut_ptr(), ret: std::ptr::null_mut(), count: 4, rest: [0; 0xe4] };
        // SAFETY: the game's native handlers (checked bytes) with a call context
        // laid out as they read it: the handle the script itself played, and a
        // copy of the settings it played it with (laid out and aligned as its own).
        unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(*mut super::NativeCall)>(at)(&mut call) };
    };
    OWN.with(|o| o.set(true));
    native(base + SOUND_STOP, 0);
    native(base + SOUND_PLAY, settings);
    OWN.with(|o| o.set(false));
    SOUNDED.fetch_add(1, Ordering::Relaxed);
}

/// The camera closed: the script's sounds may be gone with it. Returns what
/// happened to the zoom sound while it was open, for the log (None: nothing).
pub fn forget() -> Option<String> {
    if let Ok(mut kept) = KEPT.lock() {
        kept.ready = false;
    }
    let (sounded, dropped) = (SOUNDED.swap(0, Ordering::Relaxed), DROPPED.swap(0, Ordering::Relaxed));
    (sounded + dropped > 0).then(|| format!("zoom sound: played {sounded} times by the mod, the game's own dropped {dropped} times"))
}
