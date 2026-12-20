//! Switching the frame of the open camera screen (game 1.0.2.1).
//!
//! The camera screen is a fwui element tree built from the camera layout when
//! the camera opens. Its root grid GRD_Camera has three columns (side bar,
//! picture, side bar) and the picture panel PAN_Camera_Center a fixed size;
//! the corners, the grid lines and the focus brackets are laid out inside the
//! panel. To switch the frame while the camera is open, the column widths and
//! the panel's size are set, and the grid is re-laid out by the game's own
//! code (invalidate + queue), on the game's thread: the input-device update,
//! hooked here, runs there once a frame.
//!
//! The hook also carries the research probe's injected buttons and calls.

use super::{MEM_COMMIT, query, read, scan, u32_at, u64_at, write};
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn VirtualProtect(address: *mut c_void, size: usize, protect: u32, old: *mut u32) -> i32;
    fn VirtualAlloc(address: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
}

/// The input device's vtable and its update (slot 2).
const DEVICE_VTABLE: usize = 0x65f_1cc0;
const DEVICE_UPDATE_SLOT: usize = 2;
const DEVICE_UPDATE: usize = 0x7a_4150;
/// Queues an element with its document for the next layout pass: (element, flags).
const QUEUE_ELEMENT: usize = 0x76_c100;
/// Marks an element's measure dirty, and its parents'.
const INVALIDATE_MEASURE: usize = 0xcd_ceb0;

/// The camera blur's clear-area shapes (width / height): 9:16, 4:5, 1:1, 3:4,
/// 4:3, 5:4; the phone camera uses the 1:1 entry. The screen effects read it
/// every frame, so changing it moves the blur at once.
const BLUR_ASPECTS: usize = 0x630_0eac;
const BLUR_SQUARE: usize = BLUR_ASPECTS + 2 * 4;

/// fwui element fields.
const ELEMENT_NAME: usize = 0x134;
const ELEMENT_PARENT: usize = 0x70;
/// 1.0 in elements laid out by the screen (a field of the layout block).
const ELEMENT_LAID_OUT: usize = 0x108;
/// The explicit size: (-1, width, height).
const ELEMENT_SIZE: usize = 0x44;
/// GRD_Camera: the computed column widths (pointer to 3 floats) and the two
/// column definition collections (+0x10 owner, +0x18 the definitions:
/// {size, min, max, type 1 = pixels / 2 = star} x 3).
const GRID_WIDTHS: usize = 0x1c8;
const GRID_DEFINITIONS: [usize; 2] = [0xe8, 0xf0];

/// joaat of the element names.
const NAME_GRID: u32 = joaat(b"GRD_Camera");
const NAME_CENTER: u32 = joaat(b"PAN_Camera_Center");
/// The small corner marks in the middle of the picture (520 x 292).
const NAME_BRACKETS: u32 = joaat(b"PRE_Focus_Brackets");

/// Where the game's heaps are in the title's address space.
const HEAP_LO: usize = 0x1_0000_0000;
const HEAP_HI: usize = 0x2_0000_0000;

const CANVAS_W: f32 = 3840.0;

pub const fn joaat(name: &[u8]) -> u32 {
    let mut h: u32 = 0;
    let mut i = 0;
    while i < name.len() {
        h = h.wrapping_add(name[i] as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);

/// The camera screen's grid and picture panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Screen {
    pub grid: usize,
    pub center: usize,
    /// The focus brackets in the picture panel (0 = not found).
    pub brackets: usize,
}

/// What `prepare` finds: the screen and its side bars' colour multipliers.
pub type Prepared = Option<(Screen, Vec<usize>)>;

/// A frame waiting for the game's thread.
struct Request {
    screen: Screen,
    width: f32,
    height: f32,
    /// The focus brackets' size.
    brackets: (f32, f32),
    /// The side bars' colour multipliers to change: (addresses, alpha now, new alpha).
    tint: (Vec<usize>, f32, f32),
}
static PENDING: Mutex<Option<Request>> = Mutex::new(None);
/// Frames done (count) and refused (count: the screen was not there any more).
pub static DONE: AtomicU32 = AtomicU32::new(0);
pub static REFUSED: AtomicU32 = AtomicU32::new(0);
/// When the game's thread last ran the hook (ms, GetTickCount64).
pub static LAST_RUN_MS: AtomicU64 = AtomicU64::new(0);

/// Puts the hook into the input device's update.
pub fn install(base: usize) -> Result<(), String> {
    BASE.store(base, Ordering::Relaxed);
    let slot = base + DEVICE_VTABLE + DEVICE_UPDATE_SLOT * 8;
    if u64_at(slot) != Some(base + DEVICE_UPDATE) {
        return Err("the input device's update is not where this mod expects".into());
    }
    TRAMPOLINE.store(base + DEVICE_UPDATE, Ordering::SeqCst);
    let mut old = 0u32;
    // SAFETY: the vtable slot checked above; an aligned 8-byte store.
    unsafe {
        if VirtualProtect(slot as *mut c_void, 8, 0x04, &mut old) == 0 {
            TRAMPOLINE.store(0, Ordering::SeqCst);
            return Err("cannot unprotect the input device's vtable".into());
        }
        let hook = device_hook as extern "C" fn(*mut u8, usize) -> usize as usize;
        (*(slot as *const AtomicUsize)).store(hook, Ordering::SeqCst);
        VirtualProtect(slot as *mut c_void, 8, old, &mut old);
    }
    Ok(())
}

/// Sets the clear area of the camera blur (1.0 = the game's square). False when
/// the table is not as expected (then nothing is changed).
pub fn set_blur_aspect(aspect: f32) -> bool {
    static SET: AtomicU32 = AtomicU32::new(0x3f80_0000);
    let base = BASE.load(Ordering::Relaxed);
    if base == 0 {
        return false;
    }
    let at = base + BLUR_SQUARE;
    if SET.load(Ordering::Relaxed) == aspect.to_bits() {
        return true;
    }
    let mut table = [0u8; 24];
    if !read(base + BLUR_ASPECTS, &mut table) {
        return false;
    }
    let expected = [0.5625f32, 0.8, f32::from_bits(SET.load(Ordering::Relaxed)), 0.75, 4.0 / 3.0, 1.25];
    let ok = table.as_chunks::<4>().0.iter().zip(expected).all(|(b, e)| (f32::from_le_bytes(*b) - e).abs() < 1e-5);
    if !ok {
        return false;
    }
    let mut old = 0u32;
    // SAFETY: one aligned float of the game's read-only data, checked above;
    // made writable for the store and put back.
    unsafe {
        if VirtualProtect(at as *mut c_void, 4, 0x04, &mut old) == 0 {
            return false;
        }
        (*(at as *const AtomicU32)).store(aspect.to_bits(), Ordering::Relaxed);
        VirtualProtect(at as *mut c_void, 4, old, &mut old);
    }
    SET.store(aspect.to_bits(), Ordering::Relaxed);
    true
}

pub fn hooked() -> bool {
    TRAMPOLINE.load(Ordering::Relaxed) != 0
}

extern "C" fn device_hook(device: *mut u8, flag: usize) -> usize {
    let original = TRAMPOLINE.load(Ordering::Relaxed);
    // SAFETY: the game's own update, which was in this vtable slot.
    let result = unsafe { std::mem::transmute::<usize, extern "C" fn(*mut u8, usize) -> usize>(original)(device, flag) };
    LAST_RUN_MS.store(super::now_ms(), Ordering::Relaxed);
    #[cfg(feature = "research")]
    super::probe::after_device_update(device);
    run_pending();
    result
}

/// Asks the game's thread to switch the open screen's frame (and the side
/// bars' tint, from `alpha_now` to `alpha`, at `tints` from `prepare`).
pub fn request(screen: Screen, (width, height): (f32, f32), brackets: (f32, f32), tints: Vec<usize>, alpha_now: f32, alpha: f32) {
    if let Ok(mut p) = PENDING.lock() {
        *p = Some(Request { screen, width, height, brackets, tint: (tints, alpha_now, alpha) });
    }
}

/// The side bars' opacity for a layout tint (percent), as the game makes it.
pub fn tint_alpha(tint: u8) -> f32 {
    (u32::from(tint) * 255 / 100) as f32 / 255.0
}

/// The open screen, and the colour multipliers {1, 1, 1, alpha} of its side
/// bars: the fills the screen is drawn from (bounds in twips, 2160 px high)
/// and the current draw records (scale 0.05). Off the game's thread.
pub fn prepare(alpha_now: f32) -> Prepared {
    let regions = heap_regions();
    let mut centers = Vec::new();
    let mut brackets = Vec::new();
    let mut tints = Vec::new();
    let one = 1.0f32.to_le_bytes();
    scan(&regions, |at, chunk| {
        let f = |o: usize| f32::from_le_bytes([chunk[o], chunk[o + 1], chunk[o + 2], chunk[o + 3]]);
        for o in (0..chunk.len().saturating_sub(0x30)).step_by(4) {
            if u32::from_le_bytes([chunk[o], chunk[o + 1], chunk[o + 2], chunk[o + 3]]) == NAME_CENTER {
                centers.push(at + o - ELEMENT_NAME);
            }
            if u32::from_le_bytes([chunk[o], chunk[o + 1], chunk[o + 2], chunk[o + 3]]) == NAME_BRACKETS {
                brackets.push(at + o - ELEMENT_NAME);
            }
            if chunk[o..o + 4] == one && chunk[o + 4..o + 8] == one && chunk[o + 8..o + 12] == one && (f(o + 12) - alpha_now).abs() < 1e-4 {
                let fill = f(o + 0x2c) == 2160.0 * 20.0 && (0.0..=CANVAS_W * 20.0).contains(&f(o + 0x28));
                let record = f(o + 0x20) == 0.05 && f(o + 0x24) == 0.0 && f(o + 0x28) == 0.0 && (0.0..=CANVAS_W).contains(&f(o + 0x2c));
                if fill || record {
                    tints.push(at + o + 12);
                }
            }
        }
    });
    let mut found: Vec<Screen> = centers
        .into_iter()
        .filter(|c| c % 8 == 0)
        .filter_map(|center| {
            let grid = u64_at(center + ELEMENT_PARENT)?;
            let brackets = brackets.iter().copied().find(|&b| brackets_ok(b, center)).unwrap_or(0);
            Some(Screen { grid, center, brackets })
        })
        .filter(|&s| screen_ok(s))
        .collect();
    found.dedup();
    (found.len() == 1).then(|| (found[0], tints))
}

fn f32_at(address: usize) -> Option<f32> {
    u32_at(address).map(f32::from_bits)
}

fn put_f32(address: usize, value: f32) -> bool {
    write(address, &value.to_le_bytes())
}

/// The column definitions of the grid, when they look as expected.
fn definitions(grid: usize) -> Vec<usize> {
    let mut out = Vec::new();
    for field in GRID_DEFINITIONS {
        let Some(collection) = u64_at(grid + field) else { continue };
        if u64_at(collection + 0x10) != Some(grid) {
            continue;
        }
        let Some(defs) = u64_at(collection + 0x18) else { continue };
        if u32_at(defs + 0xc) == Some(1) && u32_at(defs + 0x1c) == Some(2) && u32_at(defs + 0x2c) == Some(1) {
            out.push(defs);
        }
    }
    out
}

/// Whether this is the live focus brackets element of the picture panel.
fn brackets_ok(brackets: usize, center: usize) -> bool {
    brackets.is_multiple_of(8)
        && u32_at(brackets + ELEMENT_NAME) == Some(NAME_BRACKETS)
        && u64_at(brackets + ELEMENT_PARENT) == Some(center)
        && f32_at(brackets + ELEMENT_LAID_OUT) == Some(1.0)
        && f32_at(brackets + ELEMENT_SIZE) == Some(-1.0)
}

/// Whether these are a live camera grid and its picture panel.
fn screen_ok(s: Screen) -> bool {
    let laid_out = |e: usize| f32_at(e + ELEMENT_LAID_OUT) == Some(1.0);
    if u32_at(s.grid + ELEMENT_NAME) != Some(NAME_GRID) || u32_at(s.center + ELEMENT_NAME) != Some(NAME_CENTER) {
        return false;
    }
    if !laid_out(s.grid) || !laid_out(s.center) || u64_at(s.center + ELEMENT_PARENT) != Some(s.grid) || f32_at(s.center + ELEMENT_SIZE) != Some(-1.0) {
        return false;
    }
    let Some(widths) = u64_at(s.grid + GRID_WIDTHS) else { return false };
    let mut w = [0u8; 12];
    if !read(widths, &mut w) {
        return false;
    }
    let w: Vec<f32> = w.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
    w.iter().all(|v| (0.0..=CANVAS_W).contains(v)) && (w.iter().sum::<f32>() - CANVAS_W).abs() < 1.0
}

/// Runs on the game's thread: the frame asked for, through the game's layout.
fn run_pending() {
    let Ok(mut pending) = PENDING.try_lock() else { return };
    let Some(Request { screen: s, width, height, brackets, tint: (tints, alpha_now, alpha) }) = pending.take() else { return };
    drop(pending);
    if !screen_ok(s) {
        REFUSED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let side = ((CANVAS_W - width) / 2.0).max(0.0);
    let Some(widths) = u64_at(s.grid + GRID_WIDTHS) else { return };
    let mut ok = true;
    for (i, v) in [side, width, side].into_iter().enumerate() {
        ok &= put_f32(widths + i * 4, v);
    }
    for defs in definitions(s.grid) {
        ok &= put_f32(defs, side) && put_f32(defs + 0x20, side);
    }
    ok &= put_f32(s.center + ELEMENT_SIZE + 4, width) && put_f32(s.center + ELEMENT_SIZE + 8, height);
    let marks = s.brackets != 0 && brackets_ok(s.brackets, s.center);
    if marks {
        put_f32(s.brackets + ELEMENT_SIZE + 4, brackets.0);
        put_f32(s.brackets + ELEMENT_SIZE + 8, brackets.1);
    }
    // The tint, where it still is what it was when found.
    if alpha != alpha_now {
        for at in tints {
            if f32_at(at).is_some_and(|a| (a - alpha_now).abs() < 1e-4) {
                put_f32(at, alpha);
            }
        }
    }
    if !ok {
        REFUSED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let base = BASE.load(Ordering::Relaxed);
    // SAFETY: the game's own functions, on its thread, with elements checked above
    // (the same calls the game makes when an element of the screen changes).
    unsafe {
        std::mem::transmute::<usize, extern "C" fn(usize, usize) -> usize>(base + QUEUE_ELEMENT)(s.grid, 1);
        std::mem::transmute::<usize, extern "C" fn(usize) -> usize>(base + INVALIDATE_MEASURE)(s.grid);
        std::mem::transmute::<usize, extern "C" fn(usize) -> usize>(base + INVALIDATE_MEASURE)(s.center);
        if marks {
            std::mem::transmute::<usize, extern "C" fn(usize) -> usize>(base + INVALIDATE_MEASURE)(s.brackets);
        }
    }
    DONE.fetch_add(1, Ordering::Relaxed);
}

/// The game's heap regions (read-write, committed) in the title's address space.
fn heap_regions() -> Vec<(usize, usize)> {
    let mut regions = Vec::new();
    let mut address = HEAP_LO;
    while address < HEAP_HI {
        let Some(info) = query(address) else { break };
        if info.state == MEM_COMMIT && info.protect == 0x04 && (info.kind == 0x2_0000 || info.kind == 0x4_0000) {
            regions.push((info.base, info.size.min(HEAP_HI - info.base)));
        }
        address = info.base.saturating_add(info.size);
    }
    regions
}

// ---------------------------------------------------------------- photo size

/// The phone photo's size. Each photo the game sizes its buffers here
/// (PHOTO_BUFFERS, called from the photo code at 0x28c011d): its output size
/// with the width capped at 1920 (and the height at 1080), rounded down to 16,
/// halved; a quarter or an eighth if the memory for it cannot be had
/// (PHOTO_RESERVE). The result goes in PHOTO_W_H (960 x 536 from 4K). The mod's
/// own takes the display's output size whole, and halves only when the memory
/// check says no.
const PHOTO_BUFFERS: usize = 0x262_7eb0;
const PHOTO_BUFFERS_BYTES: [u8; 16] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40, 0xc5, 0xf8, 0x29, 0x7c, 0x24, 0x30, 0xc5, 0xf8, 0x29];
const PHOTO_RESERVE: usize = 0x262_7c00;
const PHOTO_READY: usize = 0x78d_5458;
const PHOTO_W_H: usize = 0x78d_3cbc;
/// The space a saved photo's JPEG may take: 0.3 MiB (960 x 536) and 0.2 MiB
/// for its square copy (536 x 536), as immediates where the photo's buffers are
/// made (0x2627e70, each photo) and where its save slot is read and written.
/// A bigger JPEG is not saved at all; the save file is this space + 0xfa8.
const PHOTO_SPACE: [usize; 3] = [0x262_7e7c, 0x28b_d669, 0x28b_d71b];
const SQUARE_SPACE: [usize; 3] = [0x262_7e9b, 0x28b_d673, 0x28b_d710];
const GAME_PHOTO_SPACE: u32 = 0x4_cccc;
const GAME_SQUARE_SPACE: u32 = 0x3_3334;
/// The title's own output size (the 3840 x 2160 the game believes it draws).
const TITLE_OUTPUT: usize = 0x92d_7924;
/// The launcher's resolution setting, when the environment has none (packed w << 32 | h).
static CONFIGURED: AtomicU64 = AtomicU64::new(0);
/// The size of the last photo (for the log).
pub static PHOTO_SIZE: AtomicU64 = AtomicU64::new(0);

/// "2560x1440" as (2560, 1440).
pub fn parse_size(text: &str) -> Option<(u32, u32)> {
    let (w, h) = text.trim().split_once(['x', 'X'])?;
    Some((w.trim().parse::<u32>().ok()?, h.trim().parse::<u32>().ok()?)).filter(|&(w, h)| w > 0 && h > 0)
}

/// The display's output size: Vodka's LARP_RESOLUTION (which its launcher sets
/// from its resolution setting), else that setting, else the title's own size.
fn display_size(base: usize) -> Option<(u32, u32)> {
    let env = std::env::var("LARP_RESOLUTION").ok().and_then(|v| parse_size(&v));
    let packed = CONFIGURED.load(Ordering::Relaxed);
    let configured = (packed != 0).then_some(((packed >> 32) as u32, packed as u32));
    env.or(configured).or_else(|| Some((u32_at(base + TITLE_OUTPUT)?, u32_at(base + TITLE_OUTPUT + 4)?)))
}

/// The JPEG space for a photo of w x h and for its h x h square copy: the
/// game's bytes per pixel (0.61 and 0.73), never below the game's own; 4 KiB steps.
fn jpeg_space(w: u32, h: u32) -> (u32, u32) {
    let scaled = |base: u32, pixels: u64, game_pixels: u64| {
        let v = (u64::from(base) * pixels).div_ceil(game_pixels);
        if v <= u64::from(base) { base } else { (v.div_ceil(4096) * 4096).min(64 << 20) as u32 }
    };
    let (w, h) = (u64::from(w), u64::from(h));
    (scaled(GAME_PHOTO_SPACE, w * h, 960 * 536), scaled(GAME_SQUARE_SPACE, h * h, 536 * 536))
}

/// Rounded down to 16 (as the game does), 64 to 8192.
fn photo_dimension(v: u32) -> u32 {
    (v & !15).clamp(64, 8192)
}

extern "C" fn photo_buffers() -> u8 {
    let base = BASE.load(Ordering::Relaxed);
    let (w, h) = display_size(base).unwrap_or((1920, 1080));
    let (w, h) = (photo_dimension(w), photo_dimension(h));
    // SAFETY: the game's own memory check (width, height) -> bool, on the game's
    // thread that called the function this one stands in for; its globals as it
    // writes them.
    unsafe {
        let reserve = std::mem::transmute::<usize, extern "C" fn(u32, u32) -> u8>(base + PHOTO_RESERVE);
        *((base + PHOTO_READY) as *mut u8) = 0;
        let size = (base + PHOTO_W_H) as *mut u32;
        *size = 0;
        *size.add(1) = 0;
        for divisor in [1, 2, 4, 8] {
            let (pw, ph) = ((w / divisor) & !3, (h / divisor) & !3);
            if reserve(pw, ph) != 0 {
                *size = pw;
                *size.add(1) = ph;
                PHOTO_SIZE.store(u64::from(pw) << 32 | u64::from(ph), Ordering::Relaxed);
                return 1;
            }
        }
    }
    0
}

/// Makes phone photos the display's size.
pub fn full_size_photos(base: usize, configured: Option<(u32, u32)>) -> Result<(u32, u32), String> {
    BASE.store(base, Ordering::Relaxed);
    if let Some((w, h)) = configured {
        CONFIGURED.store(u64::from(w) << 32 | u64::from(h), Ordering::Relaxed);
    }
    let mut code = [0u8; 16];
    if !read(base + PHOTO_BUFFERS, &mut code) || code != PHOTO_BUFFERS_BYTES {
        return Err("the photo size code is not as expected".into());
    }
    let spaces = PHOTO_SPACE.iter().map(|&a| (a, GAME_PHOTO_SPACE)).chain(SQUARE_SPACE.iter().map(|&a| (a, GAME_SQUARE_SPACE)));
    for (at, game) in spaces.clone() {
        if u32_at(base + at) != Some(game) {
            return Err("the photo space code is not as expected".into());
        }
    }
    let (w, h) = display_size(base).unwrap_or((3840, 2160));
    let (photo, square) = jpeg_space(photo_dimension(w), photo_dimension(h));
    for (at, game) in spaces {
        let space = if game == GAME_PHOTO_SPACE { photo } else { square };
        if !patch(base + at, &space.to_le_bytes()) {
            return Err("cannot change the game's code".into());
        }
    }
    let mut jump = [0u8; 14];
    jump[0] = 0xff;
    jump[1] = 0x25;
    jump[6..].copy_from_slice(&(photo_buffers as extern "C" fn() -> u8 as usize as u64).to_le_bytes());
    if patch(base + PHOTO_BUFFERS, &jump) { Ok((photo_dimension(w), photo_dimension(h))) } else { Err("cannot change the game's code".into()) }
}

/// Writes over the game's code.
fn patch(at: usize, bytes: &[u8]) -> bool {
    let mut old = 0u32;
    // SAFETY: game code checked by the caller, made writable for the copy and put back.
    unsafe {
        if VirtualProtect(at as *mut c_void, bytes.len(), 0x40, &mut old) == 0 {
            return false;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len());
        VirtualProtect(at as *mut c_void, bytes.len(), old, &mut old);
    }
    true
}

// ---------------------------------------------------------------- fisheye

/// The screen effects read the timecycle's lens distortion (lens_dist_coeff,
/// lens_dist_cube_coeff: tc frame rva 0xab48d40 + 0x334 * 4) at LENS_READ:
/// `vmovaps xmm1, [lens]; vinsertps xmm1, xmm1, [lens + 4], 0x10` (18 bytes),
/// then hand them on to the frame's screen-effect settings. A positive value
/// bulges the middle out like a fisheye lens (and zooms in: about 1.16x at 0.6,
/// 1.24x at 1). The mod's code there reads the game's four values and puts
/// its own first two in while LENS.on is set.
const LENS_READ: usize = 0x162_fb9e;
const LENS_READ_BYTES: [u8; 18] = [0xc5, 0xf8, 0x28, 0x0d, 0x6a, 0x9e, 0x51, 0x09, 0xc4, 0xe3, 0x71, 0x21, 0x0d, 0x64, 0x9e, 0x51, 0x09, 0x10];
const LENS_VALUES: usize = 0xab4_9a10;

#[repr(C)]
pub struct Lens {
    pub on: AtomicU32,
    pub dist: AtomicU32,
    pub cube: AtomicU32,
}
pub static LENS: Lens = Lens { on: AtomicU32::new(0), dist: AtomicU32::new(0), cube: AtomicU32::new(0) };

/// The mod's lens distortion from now on (0 = the game's own).
pub fn set_lens(dist: f32) {
    LENS.dist.store(dist.to_bits(), Ordering::Relaxed);
    LENS.on.store(u32::from(dist != 0.0), Ordering::Release);
}

/// Puts the mod's code where the screen effects read the lens distortion.
pub fn install_lens(base: usize) -> Result<(), String> {
    let at = base + LENS_READ;
    let mut code = [0u8; 18];
    if !read(at, &mut code) || code != LENS_READ_BYTES {
        return Err("the lens code is not as expected".into());
    }
    let mut t: Vec<u8> = Vec::with_capacity(64);
    t.push(0x50); // push rax
    t.extend([0x48, 0xb8]); // mov rax, the game's lens values
    t.extend(((base + LENS_VALUES) as u64).to_le_bytes());
    t.extend([0xc5, 0xf8, 0x10, 0x08]); // vmovups xmm1, [rax]
    t.extend([0x48, 0xb8]); // mov rax, &LENS
    t.extend((&LENS as *const Lens as u64).to_le_bytes());
    t.extend([0x83, 0x38, 0x00]); // cmp dword [rax], 0
    t.extend([0x74, 0x0e]); // je past the two inserts
    t.extend([0xc4, 0xe3, 0x71, 0x21, 0x48, 0x04, 0x00]); // vinsertps xmm1, xmm1, [rax + 4], 0x00
    t.extend([0xc4, 0xe3, 0x71, 0x21, 0x48, 0x08, 0x10]); // vinsertps xmm1, xmm1, [rax + 8], 0x10
    t.push(0x58); // pop rax
    t.extend([0xff, 0x25, 0, 0, 0, 0]); // jmp back
    t.extend(((at + code.len()) as u64).to_le_bytes());
    // SAFETY: a fresh executable block, filled before anything jumps to it and never freed.
    let block = unsafe { VirtualAlloc(std::ptr::null_mut(), 4096, 0x3000, 0x40) };
    if block.is_null() {
        return Err("no memory for the lens code".into());
    }
    // SAFETY: the block is 4096 bytes, the code far less.
    unsafe { std::ptr::copy_nonoverlapping(t.as_ptr(), block.cast::<u8>(), t.len()) };
    let mut jump = [0x90u8; 18];
    jump[0] = 0xff;
    jump[1] = 0x25;
    jump[2..6].fill(0);
    jump[6..14].copy_from_slice(&(block as u64).to_le_bytes());
    if patch(at, &jump) { Ok(()) } else { Err("cannot change the game's code".into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photo_sizes_round_like_the_game() {
        assert_eq!((photo_dimension(2560), photo_dimension(1440)), (2560, 1440));
        assert_eq!((photo_dimension(3440), photo_dimension(1080)), (3440, 1072));
        assert_eq!(photo_dimension(20), 64);
        assert_eq!(jpeg_space(960, 536), (GAME_PHOTO_SPACE, GAME_SQUARE_SPACE));
        assert_eq!(jpeg_space(2560, 1440), (0x22_7000, 0x17_2000));
    }

    #[test]
    fn names_hash_like_the_game() {
        assert_eq!(joaat(b"PRE_Grid"), 0x7a62_08e4);
    }

    #[test]
    fn tints_match_the_game() {
        assert!((tint_alpha(5) - 0.047_058_8).abs() < 1e-6);
        assert!((tint_alpha(37) - 94.0 / 255.0).abs() < 1e-6);
        assert_eq!(tint_alpha(100), 1.0);
    }
}
