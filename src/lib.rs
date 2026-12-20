//! EnhancedCam: more zoom for the phone's rear camera.
//!
//! The game's phone camera is a physical lens model: a 24 mm high sensor and a
//! focal length the camera script sets every frame, 26 mm at X1 rising by
//! 12.64375 mm a step to 76.575 mm at X5 (field of view = 2 atan(12 / focal)).
//! The script keeps the zoom as a whole number 1..5 and stops at both ends.
//!
//! This mod wraps the phone camera's per-frame update (virtual function 25 of
//! its class): after the game has worked out its own focal length and field of
//! view, the mod puts in the ones for its own zoom. Its zoom follows the D-pad
//! (read from SDL, as the game gets it) through the steps switched on in
//! EnhancedCam.ini, from 0.5x (13 mm ultra-wide) to 10x (139.8 mm) by default,
//! or, with smooth_zoom = 1, zooms for as long as the D-pad is held. The game's
//! "ZOOM (X~1~.0)" prompt text is rewritten to show the mod's zoom.
//!
//! Nothing is changed unless the game's code is exactly as this mod knows it
//! (game 1.0.2.1), and only while the camera's focal length is one of the
//! phone zoom's own values.

#![allow(non_snake_case)] // the DLL's name, EnhancedCam

mod photos;
mod hint_row;
#[cfg(feature = "research")]
mod hooklog;
mod layout_file;
mod live;
#[cfg(feature = "research")]
mod probe;
mod zoom_sound;

use std::collections::HashSet;
use std::ffi::c_void;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const LOG_FILE: &str = "EnhancedCam.log";
const OPTIONS_FILE: &str = "EnhancedCam.ini";
const LOG_LINES_MAX: usize = 3000;

// Where things are in game_scarlett_master.exe 1.0.2.1 (RVAs).
/// Virtual function table of the phone camera's class.
const CAM_VTABLE: usize = 0x65b_5f10;
/// Its per-frame update: fills the focal length from the script's request,
/// then stores the field of view worked out from it.
const UPDATE_SLOT: usize = 25;
const UPDATE_FN: usize = 0x420_c260;
/// In the camera: field of view (degrees) and focal length (mm).
const CAM_FOV: usize = 0x70;
const CAM_FOCAL: usize = 0x3640;
/// The view matrix the update builds: right, forward, up rows (x, y, z, w f32s).
const CAM_MATRIX: usize = 0x20;
/// The heading and pitch (radians) the phone script asks for this frame.
const CAM_HEADING: usize = 0x2cb0;
const CAM_PITCH: usize = 0x2cb4;
/// The view is never tilted further up or down than this (radians, ~83 degrees).
const PITCH_LIMIT: f32 = 1.45;
/// Pointer to the item database: it lives in the heap that holds the text maps.
const ITEM_DB_GLOBAL: usize = 0xabb_75a0;
/// A loaded text map starts with this table and "0DRPz".
const TEXT_MAP_VTABLE: usize = 0x620_9118;
/// The text key of "ZOOM (X~1~.0)".
const LABEL_KEY: u32 = 0xb10a_af50;
/// IS_CONTROL_PRESSED's native handler, and the control object (player 0) whose
/// map at +0x2c0 (groups +0x30, table +0x38; 0x90-byte groups of 16 x {u32 hash,
/// u16, u8, u8}) holds every control hash the game knows.
const IS_CONTROL_PRESSED: usize = 0x4bc_f600;
const CONTROLS: usize = 0xab7_78d0;
const CONTROL_GROUPS: usize = 0x2c0 + 0x30;
const CONTROL_TABLE: usize = 0x2c0 + 0x38;
const CONTROL_GROUP_SIZE: usize = 0x90;
/// The game's pads (4 x 0x308 bytes) and the index of the one in use: each keeps
/// its buttons' values (0..255) at +0x284; D-pad up is +0x28C, down +0x290.
/// Read for holds: the zoom controls pulse ~5 times a second while held.
const PADS: usize = 0xa9e_7c70;
const PAD_IN_USE: usize = 0xab7_b0dc;
const PAD_SIZE: usize = 0x308;
const PAD_DPAD_UP: usize = 0x28c;
const PAD_DPAD_DOWN: usize = 0x290;
/// The camera's frame blur (0.5625 while the camera is open, 0 = no blur): its
/// strength in the screen effects' settings, of which the game keeps two
/// copies and sets every frame. Seen in game 1.0.2.1; only changed while it
/// holds the game's own value.
const FRAME_BLUR: [usize; 2] = [0x918_b478, 0x919_d2c8];
const FRAME_BLUR_ON: f32 = 0.5625;
/// The camera's free Square button (the game control), found with find_controls.
const SHAPE_CONTROL: u32 = 0xfbd7_b3e6;
/// The phone camera's zoom controls (D-pad up / down on a pad), found with find_controls.
const ZOOM_IN_CONTROL: u32 = 0x911c_b09e;
const ZOOM_OUT_CONTROL: u32 = 0x4403_f97f;

/// The update function, as this mod knows it: its start, and its end where the
/// focal length (+0x3640) becomes the field of view (+0x70).
const CHECKS: [(usize, &str); 8] = [
    // The game's allocator (align, size) and the function it passes on to.
    // The pad in use: PADS + [PAD_IN_USE] * PAD_SIZE.
    (0x66_0140, "48630595af510a4869c808030000488d051b7b380a4801c8c3"),
    // Each frame the pad's button values (+0x284) become last frame's (+0x2d4).
    (0x53_8b30, "564883ec20c5fc1081840200004889cec5fc1181d4020000"),
    (IS_CONTROL_PRESSED, "56574883ec28837910004889ce7834488d3dca4ef0054889f9e8225543fb488b068b088b5008e885b9f4fb488b4e080fb6c04889014889f94883c4285f5ee96de41c00488b0648b932e45d0cb5a58d6a488908ebba"),
    // The control object (lea rdi, [CONTROLS]) and its map's place in it.
    (0x507_18f9, "488d3dd05fb005"),
    (0xb1_afc3, "488d88c0020000"),
    (0xb1_b077, "418b563085d20f84a800000041"),
    (UPDATE_FN, "56534881ec98000000c57829a42480000000c578295c2470c57829542460c578294c2450c57829442440c5f8297c2430c5f8297424204889ce48"),
    (
        UPDATE_FN + 0x32c,
        "c5f82886402e0000c5f8294650c5fa108640360000e8ca09dbfcc5f82e052aa9db017253c5fa100d4803f601c5f82ec87245c5f828742420c5f8287c2430c57828442440c578284c2450c57828542460c578285c2470c57828a42480000000c5fa114670c74674cdcc4c3db0014881c4980000005b5ec3",
    ),
];

/// The game's lens: focal length at X1 and per zoom step, half the sensor height.
const FOCAL_X1: f32 = 26.0;
const FOCAL_PER_STEP: f32 = 12.643_75;
const SENSOR_HALF: f32 = 12.0;
/// The game's zoom steps.
const GAME_STEPS: i32 = 5;

/// Zoom the mod allows in the ini: from 0.25x (6.5 mm, 123 degrees; the game
/// takes no field of view over 130) to 100x (1278 mm, 1.08 degrees; none under 1).
const ZOOM_MIN: f32 = 0.25;
const ZOOM_MAX: f32 = 100.0;

/// SDL3 gamepad buttons.
const DPAD_UP: i32 = 11;
const DPAD_DOWN: i32 = 12;

/// With smooth_zoom: a press shorter than this is a tap (0.1x); held longer, it zooms on.
const HOLD_AFTER: Duration = Duration::from_millis(300);
/// The camera counts as closed when its update has not run for this long.
const CLOSED_AFTER_MS: u64 = 400;

// ---------------------------------------------------------------- Windows

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct MemoryInfo {
    base: usize,
    allocation_base: usize,
    allocation_protect: u32,
    partition: u32,
    size: usize,
    state: u32,
    protect: u32,
    kind: u32,
    unused: u32,
}

#[repr(C)]
#[derive(Default)]
struct SystemTimeParts {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

const MEM_COMMIT: u32 = 0x1000;
const MEM_IMAGE: u32 = 0x100_0000;
const PAGE_READWRITE: u32 = 0x04;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleFileNameW(module: *mut c_void, name: *mut u16, size: u32) -> u32;
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    fn FileTimeToSystemTime(file_time: *const u64, system_time: *mut SystemTimeParts) -> i32;
    fn SystemTimeToTzSpecificLocalTime(zone: *const c_void, utc: *const SystemTimeParts, local: *mut SystemTimeParts) -> i32;
    fn VirtualQuery(address: *const c_void, info: *mut MemoryInfo, length: usize) -> usize;
    fn VirtualProtect(address: *mut c_void, size: usize, protect: u32, old: *mut u32) -> i32;
    fn GetCurrentProcess() -> *mut c_void;
    fn ReadProcessMemory(process: *mut c_void, address: *const c_void, buffer: *mut c_void, size: usize, read: *mut usize) -> i32;
    fn WriteProcessMemory(process: *mut c_void, address: *mut c_void, buffer: *const c_void, size: usize, written: *mut usize) -> i32;
    fn GetTickCount64() -> u64;
    fn K32QueryWorkingSetEx(process: *mut c_void, pages: *mut c_void, size: u32) -> i32;
    #[cfg(feature = "research")]
    fn CloseHandle(handle: *mut c_void) -> i32;
}

const MEM_PRIVATE: u32 = 0x2_0000;
#[cfg(feature = "research")]
const PAGE_GUARD: u32 = 0x100;

#[cfg(feature = "research")]
#[repr(C)]
struct ExceptionPointers {
    record: *const u8,
    context: *const u8,
}

const DLL_PROCESS_ATTACH: u32 = 1;

/// Starts the mod's thread and returns at once: nothing is done under the
/// loader lock, and a failure here never stops the game from starting.
#[unsafe(no_mangle)]
pub extern "system" fn DllMain(module: *mut c_void, reason: u32, _reserved: *mut c_void) -> i32 {
    if reason == DLL_PROCESS_ATTACH {
        let module = module as usize;
        let _ = std::thread::Builder::new().name("EnhancedCam".to_owned()).spawn(move || {
            let _ = std::panic::catch_unwind(|| run(module));
        });
    }
    1
}

// ---------------------------------------------------------------- lens

/// Focal length (mm) for a zoom: the game's own line from X1 up (X5 = 76.575 mm,
/// X10 = 139.79 mm), and the X1 lens scaled down below it (0.5x = 13 mm).
fn focal_for(zoom: f32) -> f32 {
    if zoom < 1.0 { FOCAL_X1 * zoom } else { FOCAL_X1 + FOCAL_PER_STEP * (zoom - 1.0) }
}

/// The fisheye bulge for a shown focal length: none from 1x up, growing to the
/// full strength at 0.5x (and on below it, to 1.5 times at 0.25x).
fn fisheye_for(focal: f32, strength: f32) -> f32 {
    if strength <= 0.0 || focal >= FOCAL_X1 {
        return 0.0;
    }
    strength * ((1.0 - focal / FOCAL_X1) / 0.5).clamp(0.0, 1.5)
}

/// The bulge zooms the middle in by about this much (measured in game: 1.16 at
/// 0.6, 1.24 at 1); the lens is widened by it so the view stays as wide.
fn fisheye_zoom(bulge: f32) -> f32 {
    1.0 + 0.25 * bulge
}

/// Vertical field of view (degrees) of a focal length, as the game works it out.
fn fov_for(focal: f32) -> f32 {
    (2.0 * (SENSOR_HALF / focal).atan()).to_degrees()
}

/// The game's zoom step (1..5) whose focal length this is, if it is one.
fn game_step(focal: f32) -> Option<i32> {
    if !focal.is_finite() {
        return None;
    }
    let k = (focal - FOCAL_X1) / FOCAL_PER_STEP;
    let r = k.round();
    ((k - r).abs() < 0.01 && (0.0..GAME_STEPS as f32).contains(&r)).then_some(r as i32 + 1)
}

// ---------------------------------------------------------------- the hook

/// The game's update function.
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// Focal length the mod wants (f32 bits); 0 = leave the game's.
static WANT_FOCAL: AtomicU32 = AtomicU32::new(0);
/// When the hook last saw the phone zoom (GetTickCount64 ms), and its game step.
static SEEN_MS: AtomicU64 = AtomicU64::new(0);
/// The fisheye strength at 0.5x (f32 bits; 0 = a plain ultra-wide).
static FISHEYE: AtomicU32 = AtomicU32::new(0);
static GAME_STEP: AtomicI32 = AtomicI32::new(0);
static CALLS: AtomicU64 = AtomicU64::new(0);
/// The focal length shown now (f32 bits; it glides to WANT_FOCAL), when the hook
/// last ran (ns since START), and the glide's time constant (f32 seconds; 0 = snap).
static SHOWN_FOCAL: AtomicU32 = AtomicU32::new(0);
static LAST_NS: AtomicU64 = AtomicU64::new(0);
static GLIDE_TAU: AtomicU32 = AtomicU32::new(0);
/// look_sensitivity (f32 bits): the share of the script's turning kept is
/// (game focal / shown focal) ^ this; 0 = the game's own turning.
static LOOK_POWER: AtomicU32 = AtomicU32::new(0);
/// The script's heading and pitch last frame, and the mod's offsets from them
/// (f32 bits; only the hook, on the game's thread, uses them).
static LAST_HEADING: AtomicU32 = AtomicU32::new(0);
static LAST_PITCH: AtomicU32 = AtomicU32::new(0);
static OFFSET_HEADING: AtomicU32 = AtomicU32::new(0);
static OFFSET_PITCH: AtomicU32 = AtomicU32::new(0);

fn get_f32(a: &AtomicU32) -> f32 {
    f32::from_bits(a.load(Ordering::Relaxed))
}
fn set_f32(a: &AtomicU32, v: f32) {
    a.store(v.to_bits(), Ordering::Relaxed);
}

/// An angle brought into -pi..pi.
fn wrap(a: f32) -> f32 {
    let t = std::f32::consts::TAU;
    a - t * ((a + std::f32::consts::PI) / t).floor()
}

/// `v` turned by `angle` radians about the unit `axis` (Rodrigues).
fn rotate(v: [f32; 3], axis: [f32; 3], angle: f32) -> [f32; 3] {
    let (s, c) = angle.sin_cos();
    let d = axis[0] * v[0] + axis[1] * v[1] + axis[2] * v[2];
    let x = [axis[1] * v[2] - axis[2] * v[1], axis[2] * v[0] - axis[0] * v[2], axis[0] * v[1] - axis[1] * v[0]];
    [0, 1, 2].map(|i| v[i] * c + x[i] * s + axis[i] * d * (1.0 - c))
}

/// One frame of the look slowing: from the script's turn since last frame, the
/// offsets grow by the part of it the zoom takes away (`keep` = share kept).
/// Returns the new (heading, pitch) offsets; the view pitch stays within PITCH_LIMIT.
fn look_offsets(turn_heading: f32, turn_pitch: f32, pitch: f32, offsets: (f32, f32), keep: f32) -> (f32, f32) {
    let heading = wrap(offsets.0 + turn_heading * (keep - 1.0));
    let view_pitch = (pitch + offsets.1 + turn_pitch * (keep - 1.0)).clamp(-PITCH_LIMIT, PITCH_LIMIT);
    (heading, view_pitch - pitch)
}

/// Turns the view matrix by the offsets: first about its own right axis (pitch),
/// then about the world's up axis (heading). The game's sway and roll are kept.
///
/// # Safety
/// `cam` must be the live camera, with its matrix at CAM_MATRIX.
unsafe fn turn_view(cam: *mut u8, heading: f32, pitch: f32) {
    if heading == 0.0 && pitch == 0.0 {
        return;
    }
    // SAFETY: (caller) three rows of four f32s in the live camera.
    unsafe {
        let m = cam.add(CAM_MATRIX).cast::<f32>();
        let mut rows = [[0f32; 3]; 3];
        for (r, row) in rows.iter_mut().enumerate() {
            for (i, v) in row.iter_mut().enumerate() {
                *v = m.add(r * 4 + i).read_volatile();
            }
        }
        let right = rows[0];
        for row in rows.iter_mut() {
            *row = rotate(rotate(*row, right, pitch), [0.0, 0.0, 1.0], heading);
        }
        if rows.iter().flatten().all(|v| v.is_finite()) {
            for (r, row) in rows.iter().enumerate() {
                for (i, v) in row.iter().enumerate() {
                    m.add(r * 4 + i).write_volatile(*v);
                }
            }
        }
    }
}
static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

fn now_ns() -> u64 {
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

/// One frame of the glide: from `shown` toward `want` after `dt` seconds, eased
/// in log-focal space (so zooming in and out feel the same) with time constant `tau`.
fn glide(shown: f32, want: f32, dt: f32, tau: f32) -> f32 {
    if tau <= 0.0 || shown.is_nan() || shown <= 0.0 || !shown.is_finite() {
        return want;
    }
    let k = 1.0 - (-dt / tau).exp();
    let next = (shown.ln() + (want.ln() - shown.ln()) * k).exp();
    if (next / want - 1.0).abs() < 0.0005 { want } else { next }
}
static FOREIGN: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    // SAFETY: no arguments.
    unsafe { GetTickCount64() }
}

/// Runs in place of the camera's update, on the game's thread: the game's own
/// update first, then the mod's focal length and field of view.
unsafe extern "C" fn update_hook(cam: *mut u8) -> u8 {
    // SAFETY: ORIGINAL is set to the game's function before the table points here.
    let original = unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(*mut u8) -> u8>(ORIGINAL.load(Ordering::Acquire)) };
    // SAFETY: the game's own call, with its own argument.
    let result = unsafe { original(cam) };
    CALLS.fetch_add(1, Ordering::Relaxed);
    if cam.is_null() {
        return result;
    }
    // SAFETY: `cam` is the live camera the game just updated; these fields are
    // f32s of it (see CHECKS: the function itself reads and writes them).
    unsafe {
        let focal_at = cam.add(CAM_FOCAL).cast::<f32>();
        let fov_at = cam.add(CAM_FOV).cast::<f32>();
        // The focal length stays the game's (the script's zoom step, read here);
        // only the field of view made from it is replaced.
        let focal = focal_at.read_volatile();
        if let Some(step) = game_step(focal) {
            GAME_STEP.store(step, Ordering::Relaxed);
        } else if !(FOCAL_X1 - 0.01..=focal_for(GAME_STEPS as f32) + 0.01).contains(&focal) {
            // Not the phone zoom (another use of this camera): leave it alone.
            FOREIGN.fetch_add(1, Ordering::Relaxed);
            live::set_lens(0.0);
            return result;
        }
        // (Between steps the game is gliding to its next zoom: the mod's zoom is kept.)
        SEEN_MS.store(now_ms(), Ordering::Relaxed);
        read_controls();
        hint_row::refresh();
        zoom_sound::tick();
        let want = f32::from_bits(WANT_FOCAL.load(Ordering::Relaxed));
        let now = now_ns();
        let last = LAST_NS.swap(now, Ordering::Relaxed);
        if want > 0.0 && want.is_finite() {
            // A fresh opening (no update for a while) starts at the zoom, without a glide.
            let fresh = last == 0 || now.saturating_sub(last) > CLOSED_AFTER_MS * 1_000_000;
            let dt = (now.saturating_sub(last) as f32 / 1e9).min(0.1);
            let shown = if fresh { want } else { glide(f32::from_bits(SHOWN_FOCAL.load(Ordering::Relaxed)), want, dt, f32::from_bits(GLIDE_TAU.load(Ordering::Relaxed))) };
            SHOWN_FOCAL.store(shown.to_bits(), Ordering::Relaxed);
            let bulge = fisheye_for(shown, get_f32(&FISHEYE));
            live::set_lens(bulge);
            let fov = fov_for(shown / fisheye_zoom(bulge));
            if (1.0..=130.0).contains(&fov) {
                fov_at.write_volatile(fov);
            }
            // Slower turning when zoomed in further than the game (faster when wider).
            let heading = cam.add(CAM_HEADING).cast::<f32>().read_volatile();
            let pitch = cam.add(CAM_PITCH).cast::<f32>().read_volatile();
            let power = get_f32(&LOOK_POWER);
            if fresh || power <= 0.0 || !heading.is_finite() || !pitch.is_finite() {
                set_f32(&OFFSET_HEADING, 0.0);
                set_f32(&OFFSET_PITCH, 0.0);
            } else {
                let keep = (focal / shown).powf(power).clamp(0.005, 20.0);
                let offsets = look_offsets(
                    wrap(heading - get_f32(&LAST_HEADING)),
                    pitch - get_f32(&LAST_PITCH),
                    pitch,
                    (get_f32(&OFFSET_HEADING), get_f32(&OFFSET_PITCH)),
                    keep,
                );
                set_f32(&OFFSET_HEADING, offsets.0);
                set_f32(&OFFSET_PITCH, offsets.1);
                turn_view(cam, offsets.0, offsets.1);
            }
            set_f32(&LAST_HEADING, heading);
            set_f32(&LAST_PITCH, pitch);
        } else {
            SHOWN_FOCAL.store(focal.to_bits(), Ordering::Relaxed);
            live::set_lens(0.0);
        }
    }
    result
}

// ---------------------------------------------------------------- the game's controls

/// IS_CONTROL_PRESSED's handler (absolute), once checked.
static CONTROL_NATIVE: AtomicUsize = AtomicUsize::new(0);
/// The zoom controls (hashes; 0 = not known) and what the hook last read of them:
/// bit 0 = zoom in held, bit 1 = zoom out held.
static CONTROL_IN: AtomicU32 = AtomicU32::new(0);
static CONTROL_OUT: AtomicU32 = AtomicU32::new(0);
static CONTROL_HELD: AtomicU32 = AtomicU32::new(0);
/// The shape control, its presses, and whether the frame blur is to be off.
static CONTROL_SHAPE: AtomicU32 = AtomicU32::new(0);
static PULSES_SHAPE: AtomicU32 = AtomicU32::new(0);
static SHAPE_HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static BLUR_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static GAME_BASE: AtomicUsize = AtomicUsize::new(0);
/// The picture shape over time (seconds since 1970, w, h), for the photo copier;
/// and whether copied photos are cut to it.
static SHAPES: std::sync::Mutex<Vec<(u64, u32, u32)>> = std::sync::Mutex::new(Vec::new());
static CROP_PHOTOS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Keeps the frame blur off while BLUR_OFF is set. The game fills the next
/// frame's copy of its screen-effect settings a frame before it is drawn, so
/// clearing the value within half a millisecond of it appearing is in time.
fn blur_watcher(base: usize) {
    let fields = FRAME_BLUR.map(|rva| (base + rva) as *const AtomicU32);
    loop {
        if !BLUR_OFF.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        }
        for at in fields {
            // SAFETY: an aligned f32 in the game's own data (seen in game 1.0.2.1),
            // only changed while it holds the game's "blur on" value.
            let field = unsafe { &*at };
            if (f32::from_bits(field.load(Ordering::Relaxed)) - FRAME_BLUR_ON).abs() < 1e-4 {
                field.store(0, Ordering::Relaxed);
            }
        }
        std::thread::sleep(Duration::from_micros(500));
    }
}

/// Whether the frame blur fields are in the game's writable data.
fn section_bytes_ok(base: usize) -> bool {
    // Before the game first writes them the pages are copy-on-write (0x08).
    FRAME_BLUR.iter().all(|rva| query(base + rva).is_some_and(|i| i.state == MEM_COMMIT && (i.protect == PAGE_READWRITE || i.protect == 0x08)))
}

// ---------------------------------------------------------------- the camera's layout

/// The camera screen's layout file ("phone_app_camera", a RAGE binary layout)
/// as the game keeps it loaded; the game builds the camera screen from it each
/// time the screen is built (opening the camera, switching rear/selfie). Its
/// 3-column grid is drawn on a 3840 x 2160 canvas: side columns (the white
/// see-through bars) 840 px, the middle panel (the frame, with the corner
/// brackets) 2160 x 2160. Offsets seen in game 1.0.2.1, each checked by the
/// name or marker before it.
const LAYOUT_NAME_AT: usize = 0x118;
const LAYOUT_NAME: &[u8] = b"MV_Phone_Camera";
/// (offset of the value, the bytes just before it)
const LAYOUT_LEFT: (usize, &[u8]) = (0x1b2f, b"size");
const LAYOUT_RIGHT: (usize, &[u8]) = (0x1b6f, &[0x1b, 0x40]);
const LAYOUT_WIDTH: (usize, &[u8]) = (0x1d4f, b"width");
const LAYOUT_HEIGHT: (usize, &[u8]) = (0x1d61, b"height");
const LAYOUT_TINT_LEFT: (usize, &[u8]) = (0x1d19, b"Alpha");
const LAYOUT_TINT_RIGHT: (usize, &[u8]) = (0x3d9a, &[0x1f, 0x10]);
/// The focus brackets' size (PRE_Focus_Brackets, 520 x 292).
const LAYOUT_BRACKETS_W: (usize, &[u8]) = (0x3140, &[0x20, 0x40]);
const LAYOUT_BRACKETS_H: (usize, &[u8]) = (0x314a, &[0x21, 0x40]);
const GAME_BRACKETS: (f64, f64) = (520.0, 292.0);
const CANVAS_W: f64 = 3840.0;
const CANVAS_H: f64 = 2160.0;
/// The game's own see-through percent of the side bars.
const GAME_TINT: u8 = 5;

fn layout_ok(file: usize) -> bool {
    bytes(file, 4).as_deref() == Some(b"RBF0")
        && bytes(file + LAYOUT_NAME_AT, LAYOUT_NAME.len()).as_deref() == Some(LAYOUT_NAME)
        && [LAYOUT_LEFT, LAYOUT_RIGHT, LAYOUT_WIDTH, LAYOUT_HEIGHT, LAYOUT_TINT_LEFT, LAYOUT_TINT_RIGHT, LAYOUT_BRACKETS_W, LAYOUT_BRACKETS_H]
            .iter()
            .all(|(at, before)| bytes(file + at - before.len(), before.len()).as_deref() == Some(*before))
}

/// The game keeps each loaded file in a record {1, 1, size, data, size}; the
/// camera screen is built from the record's data each time it is built.
const RECORD_SIZE: usize = 0x10;
const RECORD_DATA: usize = 0x18;
const RECORD_SIZE_AGAIN: usize = 0x20;

/// Committed, writable private memory: where the game keeps its loaded files.
fn private_regions() -> Vec<(usize, usize)> {
    let mut regions = Vec::new();
    let mut address = 0x1_0000usize;
    while address < 0x7fff_ffff_0000 {
        let Some(info) = query(address) else { break };
        if info.state == MEM_COMMIT && info.kind == MEM_PRIVATE && info.protect == PAGE_READWRITE {
            regions.push((info.base, info.size));
        }
        address = info.base.saturating_add(info.size);
    }
    regions
}

/// Calls `look(address, bytes)` for each run of the regions' pages that is in
/// RAM: pages Windows has put out to disk are left there (reading them would
/// bring them back), as the camera layout, just used, is never among them.
fn scan(regions: &[(usize, usize)], mut look: impl FnMut(usize, &[u8])) {
    const PAGE: usize = 0x1000;
    const CHUNK: usize = 4 << 20;
    let mut buffer = vec![0u8; CHUNK];
    let mut pages = vec![[0usize; 2]; CHUNK / PAGE];
    for &(base, size) in regions {
        let mut at = 0;
        while at < size {
            let n = CHUNK.min(size - at);
            let count = n / PAGE;
            for (i, page) in pages[..count].iter_mut().enumerate() {
                *page = [base + at + i * PAGE, 0];
            }
            // SAFETY: our own array of {address, attributes} pairs and its byte size.
            let known = unsafe { K32QueryWorkingSetEx(GetCurrentProcess(), pages.as_mut_ptr().cast(), (count * 16) as u32) } != 0;
            let mut i = 0;
            while known && i < count {
                if pages[i][1] & 1 == 0 {
                    i += 1;
                    continue;
                }
                let first = i;
                while i < count && pages[i][1] & 1 != 0 {
                    i += 1;
                }
                let (from, len) = (base + at + first * PAGE, (i - first) * PAGE);
                if read(from, &mut buffer[..len]) {
                    look(from, &buffer[..len]);
                }
            }
            at += n;
        }
    }
}

/// (record, file, size)
type LayoutRecord = (usize, usize, usize);

/// The game's record of the camera layout: (record, file, size). The file is
/// the copy the record points to (the game also makes short-lived copies to
/// parse).
fn find_layout_record() -> Option<LayoutRecord> {
    let regions = private_regions();
    let mut files = Vec::new();
    scan(&regions, |at, chunk| {
        for o in (0..chunk.len().saturating_sub(4)).step_by(16) {
            if &chunk[o..o + 4] == b"RBF0" && layout_ok(at + o) {
                files.push(at + o);
            }
        }
    });
    if files.is_empty() {
        return None;
    }
    let mut found = None;
    scan(&regions, |at, chunk| {
        let q = |o: usize| u64::from_le_bytes(chunk[o..o + 8].try_into().unwrap_or_default()) as usize;
        for o in (RECORD_DATA..chunk.len().saturating_sub(16)).step_by(8) {
            let data = q(o);
            if data & 0xf == 0 && files.contains(&data) {
                let size = q(o - RECORD_DATA + RECORD_SIZE);
                if size == q(o - RECORD_DATA + RECORD_SIZE_AGAIN) && (0x3000..0x10000).contains(&size) && q(o - RECORD_DATA) == 1 && q(o - RECORD_DATA + 8) == 1 {
                    found = Some((at + o - RECORD_DATA, data, size));
                }
            }
        }
    });
    found
}

/// The camera layout Vodka keeps loaded (the game builds the camera screen
/// from it each time the rear camera opens): the frame is set in it, in place.
/// The buffer stays Vodka's: Vodka frees it with its own allocator when it
/// drops the file, so it must never be swapped for memory of another allocator.
struct Frame {
    record: usize,
    own: usize,
    size: usize,
    set: Option<((u32, u32), u8, u8)>,
}

impl Frame {
    fn take_over((record, file, size): LayoutRecord) -> Frame {
        Frame { record, own: file, size, set: None }
    }

    /// Whether Vodka still holds the layout in this buffer.
    fn still_ours(&self) -> bool {
        u64_at(self.record + RECORD_DATA) == Some(self.own) && u64_at(self.record + RECORD_SIZE) == Some(self.size) && layout_ok(self.own)
    }

    /// Sets the frame the camera screen gets when it is next built.
    fn show(&mut self, shape: (u32, u32), tint: u8, brackets: u8) -> bool {
        if self.set == Some((shape, tint, brackets)) {
            return false;
        }
        let ok = self.still_ours() && set_layout(self.own, shape, tint, brackets);
        self.set = ok.then_some((shape, tint, brackets));
        ok
    }
}

/// Sets the frame for a picture shape: 1:1 is the game's own layout; a
/// narrower shape gets a narrower frame with tinted sides, a wider one the
/// whole width and a lower frame.
fn set_layout(file: usize, (w, h): (u32, u32), tint: u8, brackets: u8) -> bool {
    if !layout_ok(file) {
        return false;
    }
    let (width, height) = frame_size((w, h));
    let side = (CANVAS_W - width) / 2.0;
    let tint = frame_tint((w, h), tint);
    let mut ok = true;
    for (field, value) in [(LAYOUT_LEFT, side), (LAYOUT_RIGHT, side), (LAYOUT_WIDTH, width), (LAYOUT_HEIGHT, height)] {
        ok &= write(file + field.0, &value.to_le_bytes());
    }
    for field in [LAYOUT_TINT_LEFT, LAYOUT_TINT_RIGHT] {
        ok &= write(file + field.0, &[tint]);
    }
    let (bw, bh) = brackets_size((w, h), brackets);
    ok &= write(file + LAYOUT_BRACKETS_W.0, &bw.to_le_bytes()) && write(file + LAYOUT_BRACKETS_H.0, &bh.to_le_bytes());
    ok
}

/// The focus brackets' size: 0 = none, 1 = the game's, 2 = the game's box
/// turned to the frame's shape (the same area).
fn brackets_size((w, h): (u32, u32), mode: u8) -> (f64, f64) {
    match mode {
        0 => (0.0, 0.0),
        2 => {
            let area = GAME_BRACKETS.0 * GAME_BRACKETS.1;
            let ratio = f64::from(w) / f64::from(h);
            ((area * ratio).sqrt().round(), (area / ratio).sqrt().round())
        }
        _ => GAME_BRACKETS,
    }
}

/// The blur's clear area for a shape, as width / height of the screen's height
/// (the game's own is 1:1); wider than the screen means no blur.
fn blur_aspect((w, h): (u32, u32)) -> f32 {
    (f64::from(w) / f64::from(h)).min(CANVAS_W / CANVAS_H) as f32
}

/// The side bars' tint for a shape: the game's own for 1:1.
fn frame_tint((w, h): (u32, u32), tint: u8) -> u8 {
    if w == h { GAME_TINT } else { tint }
}

/// The picture's size on the 3840 x 2160 screen for a shape: the whole height
/// for shapes up to 16:9, the whole width for wider ones.
fn frame_size((w, h): (u32, u32)) -> (f64, f64) {
    let ratio = f64::from(w) / f64::from(h);
    if ratio <= CANVAS_W / CANVAS_H { (CANVAS_H * ratio, CANVAS_H) } else { (CANVAS_W, CANVAS_W / ratio) }
}

/// The shape the camera was set to at `when` (for the photo copier).
fn shape_at(when: u64) -> Option<(u32, u32)> {
    if !CROP_PHOTOS.load(Ordering::Relaxed) {
        return None;
    }
    let shapes = SHAPES.lock().ok()?;
    shapes.iter().rev().find(|(t, _, _)| *t <= when + 1).map(|(_, w, h)| (*w, *h))
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Presses of the zoom controls counted by the hook (held, they repeat ~5 times a second).
static PULSES_IN: AtomicU32 = AtomicU32::new(0);
static PULSES_OUT: AtomicU32 = AtomicU32::new(0);
/// When the hook last read them (GetTickCount64 ms).
static CONTROL_READ_MS: AtomicU64 = AtomicU64::new(0);

/// The control-finding aid (find_controls = 1): every control the game knows,
/// their last state, and the changes seen, for the log.
struct Finder {
    keys: Vec<u32>,
    held: Vec<bool>,
    changes: Vec<(u32, bool)>,
}
static FINDER: std::sync::Mutex<Option<Finder>> = std::sync::Mutex::new(None);

/// The game's scrNativeCallContext as IS_CONTROL_PRESSED uses it.
#[repr(C)]
struct NativeCall {
    args: *mut u64,
    ret: *mut u64,
    count: i32,
    rest: [u8; 0xe4],
}

/// IS_CONTROL_PRESSED(0, control), called on the game's thread.
fn control_pressed(native: usize, control: u32) -> bool {
    let mut args = [0u64, u64::from(control), 0, 0];
    let mut ret = [0u64; 4];
    let mut call = NativeCall { args: args.as_mut_ptr(), ret: ret.as_mut_ptr(), count: 2, rest: [0; 0xe4] };
    // SAFETY: the game's handler (checked bytes), with a call context laid out as it reads it.
    unsafe {
        let f = std::mem::transmute::<usize, unsafe extern "C" fn(*mut NativeCall)>(native);
        f(&mut call);
    }
    ret[0] & 0xff != 0
}

/// In the hook: reads the zoom controls, and with the finder on, every control.
fn read_controls() {
    let native = CONTROL_NATIVE.load(Ordering::Relaxed);
    if native == 0 {
        return;
    }
    let (zoom_in, zoom_out) = (CONTROL_IN.load(Ordering::Relaxed), CONTROL_OUT.load(Ordering::Relaxed));
    let mut held = 0;
    if zoom_in != 0 && control_pressed(native, zoom_in) {
        held |= 1;
    }
    if zoom_out != 0 && control_pressed(native, zoom_out) {
        held |= 2;
    }
    let before = CONTROL_HELD.swap(held, Ordering::Relaxed);
    if held & 1 != 0 && before & 1 == 0 {
        PULSES_IN.fetch_add(1, Ordering::Relaxed);
    }
    if held & 2 != 0 && before & 2 == 0 {
        PULSES_OUT.fetch_add(1, Ordering::Relaxed);
    }
    let shape = CONTROL_SHAPE.load(Ordering::Relaxed);
    if shape != 0 {
        let down = control_pressed(native, shape);
        if down && !SHAPE_HELD.swap(true, Ordering::Relaxed) {
            PULSES_SHAPE.fetch_add(1, Ordering::Relaxed);
        } else if !down {
            SHAPE_HELD.store(false, Ordering::Relaxed);
        }
    }
    CONTROL_READ_MS.store(now_ms(), Ordering::Relaxed);
    if let Ok(mut finder) = FINDER.try_lock()
        && let Some(f) = finder.as_mut()
    {
        for i in 0..f.keys.len() {
            let now = control_pressed(native, f.keys[i]);
            if now != f.held[i] {
                f.held[i] = now;
                if f.changes.len() < 4096 {
                    f.changes.push((f.keys[i], now));
                }
            }
        }
    }
}

/// D-pad (up, down) as held now on the pad in use, from the game's pad values.
fn raw_dpad(base: usize) -> Option<(bool, bool)> {
    let index = u32_at(base + PAD_IN_USE)? as usize;
    if index >= 4 {
        return None;
    }
    let pad = base + PADS + index * PAD_SIZE;
    let b = bytes(pad + PAD_DPAD_UP, PAD_DPAD_DOWN - PAD_DPAD_UP + 1)?;
    Some((b[0] > 127, b[PAD_DPAD_DOWN - PAD_DPAD_UP] > 127))
}

/// Every control hash in the game's control map.
fn control_keys(base: usize) -> Vec<u32> {
    let object = base + CONTROLS;
    let (Some(groups), Some(table)) = (u32_at(object + CONTROL_GROUPS), u64_at(object + CONTROL_TABLE)) else { return Vec::new() };
    let groups = groups as usize;
    if groups == 0 || groups > 4096 {
        return Vec::new();
    }
    let Some(raw) = bytes(table, groups * CONTROL_GROUP_SIZE) else { return Vec::new() };
    let mut keys = Vec::new();
    for g in raw.as_chunks::<CONTROL_GROUP_SIZE>().0 {
        for j in 0..16 {
            if g[j] < 0x80 {
                let at = 16 + 8 * j;
                keys.push(u32::from_le_bytes([g[at], g[at + 1], g[at + 2], g[at + 3]]));
            }
        }
    }
    keys
}

/// Points the camera class's update at the hook (the game's own one is kept in ORIGINAL).
fn install_hook(base: usize) -> Result<(), String> {
    let slot = base + CAM_VTABLE + UPDATE_SLOT * 8;
    let current = u64_at(slot).ok_or("cannot read the camera's function table")?;
    if current == update_hook as *const () as usize {
        return Ok(());
    }
    if current != base + UPDATE_FN {
        return Err(format!("the camera's update is {current:#x}, not the game's {:#x}: another mod may have changed it", base + UPDATE_FN));
    }
    ORIGINAL.store(current, Ordering::Release);
    let mut old = 0u32;
    // SAFETY: one aligned pointer in the game's read-only table; made writable for the store, then put back.
    unsafe {
        if VirtualProtect(slot as *mut c_void, 8, PAGE_READWRITE, &mut old) == 0 {
            return Err("cannot make the camera's function table writable".into());
        }
        (*(slot as *const AtomicUsize)).store(update_hook as *const () as usize, Ordering::SeqCst);
        VirtualProtect(slot as *mut c_void, 8, old, &mut old);
    }
    Ok(())
}

// ---------------------------------------------------------------- memory

fn read(address: usize, buffer: &mut [u8]) -> bool {
    if address < 0x1_0000 {
        return false;
    }
    let mut got = 0usize;
    // SAFETY: our own buffer and its length; the call fails cleanly on memory that cannot be read.
    let ok = unsafe { ReadProcessMemory(GetCurrentProcess(), address as *const c_void, buffer.as_mut_ptr().cast(), buffer.len(), &mut got) };
    ok != 0 && got == buffer.len()
}

fn write(address: usize, bytes: &[u8]) -> bool {
    if address < 0x1_0000 {
        return false;
    }
    let mut put = 0usize;
    // SAFETY: our own buffer; the call fails cleanly on memory that cannot be written.
    let ok = unsafe { WriteProcessMemory(GetCurrentProcess(), address as *mut c_void, bytes.as_ptr().cast(), bytes.len(), &mut put) };
    ok != 0 && put == bytes.len()
}

fn bytes(address: usize, n: usize) -> Option<Vec<u8>> {
    let mut b = vec![0u8; n];
    read(address, &mut b).then_some(b)
}
fn u32_at(address: usize) -> Option<u32> {
    let mut b = [0u8; 4];
    read(address, &mut b).then(|| u32::from_le_bytes(b))
}
fn u64_at(address: usize) -> Option<usize> {
    let mut b = [0u8; 8];
    read(address, &mut b).then(|| u64::from_le_bytes(b) as usize)
}

fn query(address: usize) -> Option<MemoryInfo> {
    let mut info = MemoryInfo::default();
    // SAFETY: our own struct and its size.
    let n = unsafe { VirtualQuery(address as *const c_void, &mut info, size_of::<MemoryInfo>()) };
    (n != 0 && info.size != 0).then_some(info)
}

fn hex_bytes(text: &str) -> Vec<u8> {
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap_or(0)).collect()
}

/// Where the game's code is loaded, once it is there and is the version this mod knows.
fn find_game() -> Option<usize> {
    let mut images: Vec<(usize, usize)> = Vec::new();
    let mut address = 0x1_0000usize;
    while address < 0x7fff_ffff_0000 {
        let Some(info) = query(address) else { break };
        if info.state == MEM_COMMIT && info.kind == MEM_IMAGE {
            let end = info.base + info.size;
            match images.last_mut() {
                Some(last) if last.0 == info.allocation_base => last.1 = end,
                _ => images.push((info.allocation_base, end)),
            }
        }
        address = info.base.saturating_add(info.size);
    }
    images.into_iter().filter(|(base, end)| end - base > ITEM_DB_GLOBAL).map(|(base, _)| base).find(|base| {
        CHECKS.iter().all(|(rva, hex)| {
            let want = hex_bytes(hex);
            bytes(base + rva, want.len()).is_some_and(|got| got == want)
        })
    })
}

// ---------------------------------------------------------------- the prompt text

/// A text map: 16-slot groups (16 control bytes, then 16 x {u32 key, u32, u64 record}).
const GROUP_SIZE: usize = 0x110;

fn text_lookup(table: usize, groups: usize, key: u32) -> Option<usize> {
    let mut g = (key as usize >> 7) & (groups - 1);
    for _ in 0..groups {
        let at = table + g * GROUP_SIZE;
        let ctrl = bytes(at, 16)?;
        for (j, c) in ctrl.iter().enumerate() {
            if *c == (key & 0x7f) as u8 && u32_at(at + 16 + 16 * j)? == key {
                return u64_at(at + 16 + 16 * j + 8);
            }
        }
        if ctrl.contains(&0x80) {
            return None;
        }
        g = (g + 1) & (groups - 1);
    }
    None
}

/// The loaded "ZOOM (X~1~.0)" text: its record (which points at the text), the
/// text's address and the text itself.
fn find_label(base: usize) -> Option<(usize, usize, Vec<u8>)> {
    let db = u64_at(base + ITEM_DB_GLOBAL).filter(|d| *d != 0)?;
    let heap = query(db)?.allocation_base;
    let vtable = (base + TEXT_MAP_VTABLE) as u64;
    let mut address = heap;
    while let Some(info) = query(address) {
        if info.allocation_base != heap {
            break;
        }
        let end = info.base + info.size;
        if info.state == MEM_COMMIT && info.protect == PAGE_READWRITE {
            let mut s = (info.base + 0xffff) & !0xffff;
            while s + 0x60 <= end {
                if let Some(head) = bytes(s, 0x18)
                    && head[..8] == vtable.to_le_bytes()
                    && &head[0x10..0x15] == b"0DRPz"
                    && let Some(h) = u64_at(s + 8).filter(|h| *h > s && *h + 0x28 < end)
                    && let (Some(groups), Some(table)) = (u32_at(h + 0x18), u64_at(h + 0x20))
                {
                    let groups = groups as usize;
                    if table == s + 0x60
                        && groups.is_power_of_two()
                        && groups <= 4096
                        && let Some(record) = text_lookup(table, groups, LABEL_KEY)
                        && let Some(text) = u64_at(record + 8)
                        && let Some(raw) = bytes(text, 64)
                    {
                        let n = raw.iter().position(|b| *b == 0).unwrap_or(0);
                        let template = raw[..n].to_vec();
                        if template.windows(3).any(|w| w == b"~1~") {
                            return Some((record, text, template));
                        }
                    }
                }
                s += 0x1_0000;
            }
        }
        address = end;
    }
    None
}

/// The prompt text for a zoom, made from the game's own text (its "~1~.0" or
/// "~1~" becomes the zoom).
fn label_text(template: &[u8], zoom: f32) -> Option<Vec<u8>> {
    let template = String::from_utf8_lossy(template);
    let number = format!("{zoom:.1}");
    let text = if template.contains("~1~.0") { template.replacen("~1~.0", &number, 1) } else { template.replacen("~1~", &number, 1) };
    (text.len() < LABEL_ROOM).then(|| text.into_bytes())
}

/// What the text search finds: the record, the game's text's address, the text.
type Found = Option<(usize, usize, Vec<u8>)>;

/// Room in the mod's own copy of the prompt text.
const LABEL_ROOM: usize = 120;

/// The prompt text: the game's record is pointed at the mod's own copy (so it
/// can be longer than the game's), and back at the game's when the camera closes.
struct Label {
    record: usize,
    game_text: usize,
    template: Vec<u8>,
    /// The mod's copy (never freed: the game may still hold the pointer).
    own: usize,
    /// What the mod's copy holds now.
    shown: Vec<u8>,
}

impl Label {
    fn new(record: usize, game_text: usize, template: Vec<u8>) -> Label {
        let own = Box::leak(vec![0u8; LABEL_ROOM + 8].into_boxed_slice()).as_mut_ptr() as usize;
        Label { record, game_text, template, own, shown: Vec::new() }
    }
    /// Shows `text` (the mod's copy) unless it already does.
    fn show(&mut self, text: &[u8]) -> bool {
        if text.len() >= LABEL_ROOM {
            return false;
        }
        if self.shown != text {
            let mut buffer = text.to_vec();
            buffer.push(0);
            if !write(self.own, &buffer) {
                return false;
            }
            self.shown = text.to_vec();
        }
        u64_at(self.record + 8) == Some(self.own) || write(self.record + 8, &(self.own as u64).to_le_bytes())
    }
    /// Puts the game's own text back.
    fn restore(&mut self) {
        if u64_at(self.record + 8) == Some(self.own) {
            let _ = write(self.record + 8, &(self.game_text as u64).to_le_bytes());
        }
    }
    /// Whether the record still points at the game's text or the mod's copy.
    fn still_there(&self) -> bool {
        u64_at(self.record + 8).is_some_and(|p| p == self.own || p == self.game_text)
    }
}

// ---------------------------------------------------------------- the D-pad (SDL3)

struct Sdl {
    get_gamepads: unsafe extern "C" fn(*mut i32) -> *mut u32,
    open: unsafe extern "C" fn(u32) -> *mut c_void,
    from_id: unsafe extern "C" fn(u32) -> *mut c_void,
    button: unsafe extern "C" fn(*mut c_void, i32) -> bool,
    connected: unsafe extern "C" fn(*mut c_void) -> bool,
    free: unsafe extern "C" fn(*mut c_void),
    pads: Vec<*mut c_void>,
    /// Gamepads this mod opened itself (the game had not): opened once, kept.
    opened: Vec<(u32, *mut c_void)>,
    refreshed: Option<Instant>,
}

impl Sdl {
    fn find() -> Option<Sdl> {
        let name: Vec<u16> = "SDL3.dll\0".encode_utf16().collect();
        // SAFETY: a NUL-terminated name; the game's own SDL3, already loaded.
        let module = unsafe { GetModuleHandleW(name.as_ptr()) };
        if module.is_null() {
            return None;
        }
        let get = |name: &str| -> Option<*mut c_void> {
            let name = format!("{name}\0");
            // SAFETY: a loaded module and a NUL-terminated name.
            let f = unsafe { GetProcAddress(module, name.as_ptr()) };
            (!f.is_null()).then_some(f)
        };
        // SAFETY: SDL3's exported functions with their documented signatures.
        unsafe {
            Some(Sdl {
                get_gamepads: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut i32) -> *mut u32>(get("SDL_GetGamepads")?),
                open: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(u32) -> *mut c_void>(get("SDL_OpenGamepad")?),
                from_id: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(u32) -> *mut c_void>(get("SDL_GetGamepadFromID")?),
                button: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, i32) -> bool>(get("SDL_GetGamepadButton")?),
                connected: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void) -> bool>(get("SDL_GamepadConnected")?),
                free: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void)>(get("SDL_free")?),
                pads: Vec::new(),
                opened: Vec::new(),
                refreshed: None,
            })
        }
    }

    /// The connected gamepads, looked up again every second.
    fn refresh(&mut self) {
        if self.refreshed.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
            return;
        }
        self.refreshed = Some(Instant::now());
        let mut count = 0i32;
        // SAFETY: SDL3 calls; the id list is ours to free.
        unsafe {
            let ids = (self.get_gamepads)(&mut count);
            if ids.is_null() {
                return;
            }
            let ids_slice = std::slice::from_raw_parts(ids, count.max(0) as usize);
            let mut pads = Vec::new();
            for id in ids_slice {
                // The game's own open gamepad if it has one, else ours (opened once).
                let mut pad = (self.from_id)(*id);
                if pad.is_null() {
                    pad = match self.opened.iter().find(|(i, _)| i == id) {
                        Some((_, p)) => *p,
                        None => {
                            let p = (self.open)(*id);
                            if !p.is_null() {
                                self.opened.push((*id, p));
                            }
                            p
                        }
                    };
                }
                if !pad.is_null() {
                    pads.push(pad);
                }
            }
            (self.free)(ids.cast());
            self.pads = pads;
        }
    }

    /// (up, down) held on any gamepad.
    fn dpad(&mut self) -> (bool, bool) {
        self.refresh();
        let (mut up, mut down) = (false, false);
        for pad in &self.pads {
            // SAFETY: a gamepad SDL opened for us.
            unsafe {
                if (self.connected)(*pad) {
                    up |= (self.button)(*pad, DPAD_UP);
                    down |= (self.button)(*pad, DPAD_DOWN);
                }
            }
        }
        (up, down)
    }
}

// ---------------------------------------------------------------- options

#[derive(Debug, Clone, PartialEq)]
struct Options {
    enabled: bool,
    /// 0 = steps (each press goes to the next step), 1 = hold to zoom.
    smooth: bool,
    /// With smooth zoom: doublings of the zoom per second when a hold starts, and
    /// how much faster it gets every second it is held.
    hold_speed: f32,
    hold_ramp: f32,
    /// Seconds a zoom change takes to glide in (0 = snap).
    glide_time: f32,
    /// How much the look slows with the zoom: 1 = in step with it, 0 = the game's.
    look_sensitivity: f32,
    fisheye: f32,
    /// Zoom when the camera opens.
    start: f32,
    /// The zoom steps switched on, low to high.
    steps: Vec<f32>,
    /// The game's zoom in / out controls (hashes), and the finding aid.
    control_in: u32,
    control_out: u32,
    /// The control that switches the picture shape (the camera's Square).
    control_shape: u32,
    find_controls: bool,
    /// The zoom sound: 0 = the game's own, 1 = muted, 2 = once for each zoom change.
    zoom_sound: u8,
    /// Diagnostics: the research pipe \\.\pipe\EnhancedCam-probe (probe = 1; see probe.rs).
    probe: bool,
    /// Phone photos at the display's size (else the game's 960 x 536).
    full_photos: bool,
    /// The picture shapes switched on (width, height), in the ini's order.
    shapes: Vec<(u32, u32)>,
    /// Cut copied photos to the shape.
    crop_photos: bool,
    /// Whether the camera opens on the shape it was closed on (else back to 1:1).
    remember_shape: bool,
    /// The game's blur outside the frame for every shape (else frame_tint, no blur).
    blur: bool,
    /// The focus brackets: 0 = off, 1 = the game's, 2 = turned to the shape.
    brackets: u8,
    /// How see-through-white the outside of the frame is, in percent (shapes other than 1:1).
    frame_tint: u8,
    problems: Vec<String>,
}

/// The shapes in a new ini: width, height, on or off, and what it is.
const DEFAULT_SHAPES: [(u32, u32, bool, &str); 3] = [
    (1, 1, true, "the game's own square frame"),
    (16, 9, true, "the whole screen: no frame, no blur"),
    (9, 16, true, "tall frame; the copied photo is cut to it"),
];

/// The [aspect] section of a new ini.
fn default_aspect_section() -> String {
    let mut text = String::from(
        "[aspect]\n\
         ; The camera's Square button switches between the shapes switched on here\n\
         ; (1 = on, 0 = off), and your own custom shape. The camera's button hints\n\
         ; show the current one as ASPECT RATIO (W:H).\n\
         ; 1:1 is the game's own frame. The frame, its corner marks, grid and blur follow\n\
         ; the shape at once. The game's gallery keeps its 16:9 picture; the photos\n\
         ; copied out by [photos] are cut to the shape (crop_photos = 0 leaves them whole).\n\
         crop_photos = 1\n\
         ; 1 = the camera opens on the shape it was closed on; 0 = back to 1:1 (the\n\
         ; game's square; the first shape in the list if 1:1 is off) when it closes.\n\
         remember_shape = 1\n\
         ; 1 = the game's blur (and its light tint) outside the frame for every shape\n\
         ; (shapes wider than 16:9 have no blur: the frame takes the whole width);\n\
         ; 0 = no blur outside shapes other than 1:1, whitened by frame_tint instead.\n\
         blur = 1\n\
         ; With blur = 0: how white the outside of the frame is, in percent (0 = clear).\n\
         frame_tint = 40\n\
         ; The small corner marks in the middle of the picture: 1 = the game's,\n\
         ; 0 = off, 2 = turned to the picture's shape (e.g. tall for 9:16).\n\
         focus_brackets = 1\n",
    );
    for (w, h, on, what) in DEFAULT_SHAPES {
        text.push_str(&format!("{:<6} = {}   ; {what}\n", format!("{w}:{h}"), u8::from(on)));
    }
    text.push_str(
        "; Your own shape, added after the ones above: width:height, e.g.\n\
         ; custom = 21:9   (ultrawide)   or   custom = 32:9   (super ultrawide)\n\
         ; Both numbers 1 to 100. custom = 0 adds none.\n\
         custom = 0\n",
    );
    text
}

/// The steps in a new ini: zoom, on or off, and what it is.
const DEFAULT_STEPS: [(f32, bool, &str); 11] = [
    (0.5, true, "ultra-wide, 13 mm, fisheye (see fisheye above)"),
    (1.0, true, "the game's X1, 26 mm"),
    (2.0, true, "the game's X2, 38.6 mm"),
    (3.0, true, "the game's X3, 51.3 mm"),
    (4.0, true, "the game's X4, 63.9 mm"),
    (5.0, true, "the game's X5, 76.6 mm"),
    (10.0, true, "139.8 mm, the game's own scale continued"),
    (25.0, false, "329 mm; from here on hand sway is magnified a lot"),
    (50.0, false, "646 mm"),
    (75.0, false, "962 mm"),
    (100.0, false, "1278 mm, 1.1 degrees: the most the game can show"),
];

fn default_options() -> String {
    let mut text = String::from(
        "; EnhancedCam: the phone camera's zoom (0.5x to 100x), picture shapes, zoom\n\
         ; sound, photo size, and copies of your photos.\n\
         ;\n\
         ; Save this file and the running game takes the change within a second\n\
         ; (options marked \"read when the game starts\" need a restart).\n\
         ; EnhancedCam.log, beside this file, says what the mod does.\n\
         \n\
         [EnhancedCam]\n\
         enabled = 1\n\
         ; 0 = each D-pad up/down press moves to the next step in the [steps] list (like the game).\n\
         ; 1 = hold D-pad up/down to zoom smoothly (a quick tap moves 0.1x); the zoom\n\
         ;     goes from the lowest to the highest step switched on below.\n\
         smooth_zoom = 0\n\
         ; With smooth_zoom = 1: how fast holding zooms at first (doublings per second),\n\
         ; and how much faster it gets for every second you keep holding.\n\
         ; 1.5 and 1.5: 1x to 10x takes about 1.3 s, 1x to 100x about 2.2 s.\n\
         hold_speed = 1.5\n\
         hold_ramp = 1.5\n\
         ; Seconds a zoom change takes to glide in, like the game's own (0 = snap).\n\
         glide_time = 0.3\n\
         ; Looking around slows down as you zoom in past the game's X5 (and speeds up\n\
         ; below X1), so the view moves across the screen at the same pace at any zoom.\n\
         ; 1 = in step with the zoom, 0.5 = halfway, 0 = off (the game's own speed).\n\
         look_sensitivity = 1\n\
         ; Below 1x the picture bulges like a fisheye lens, fully at 0.5x:\n\
         ; 0 = a plain ultra-wide, 0.6 = mild, 1 = strong (up to 3).\n\
         fisheye = 0.6\n\
         ; The zoom the camera opens at.\n\
         start_zoom = 1\n\
         ; The camera's zoom sound: 2 = once for each zoom step the mod takes (with\n\
         ; smooth_zoom: each tap, and each step passed while holding), never two at\n\
         ; once; 1 = muted; 0 = the game's own (it follows the game's steps, so with\n\
         ; the mod's steps it can sound at odd times).\n\
         zoom_sound = 2\n\
         ; 1 = phone photos at your display's size (e.g. 2560 x 1440) instead of the\n\
         ; game's 960 x 536, in the gallery and in the copies. Bigger photos take more\n\
         ; room in the game's save data. Read when the game starts.\n\
         full_resolution_photos = 0\n\
         \n\
         [steps]\n\
         ; 1 = on, 0 = off. Add your own, e.g. 7 = 1 or 0.7 = 1 (0.25x to 100x).\n\
         ; Below 1x the lens is the X1 lens scaled (0.5x = 13 mm); from 1x up it follows\n\
         ; the game's own steps (+12.64 mm a step), so the game's X5 is 76.6 mm.\n",
    );
    for (zoom, on, what) in DEFAULT_STEPS {
        text.push_str(&format!("{:<5} = {}   ; {what}\n", format!("{zoom}"), u8::from(on)));
    }
    text.push('\n');
    text.push_str(&default_aspect_section());
    text.push('\n');
    text.push_str(photos::DEFAULT_SECTION);
    text
}

fn on_off(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "1" | "on" | "yes" | "true" => Some(true),
        "0" | "off" | "no" | "false" => Some(false),
        _ => None,
    }
}

fn parse_options(text: &str) -> Options {
    let mut options = Options {
        enabled: true,
        smooth: false,
        hold_speed: 1.5,
        hold_ramp: 1.5,
        glide_time: 0.3,
        look_sensitivity: 1.0,
        fisheye: 0.6,
        start: 1.0,
        steps: Vec::new(),
        control_in: ZOOM_IN_CONTROL,
        control_out: ZOOM_OUT_CONTROL,
        control_shape: SHAPE_CONTROL,
        find_controls: false,
        zoom_sound: 2,
        probe: false,
        full_photos: false,
        shapes: Vec::new(),
        crop_photos: true,
        remember_shape: true,
        blur: true,
        brackets: 1,
        frame_tint: 40,
        problems: Vec::new(),
    };
    let mut section = String::new();
    let mut saw_steps = false;
    let mut saw_aspect = false;
    let mut custom_shape: Option<(u32, u32)> = None;
    for (number, raw) in text.lines().enumerate() {
        let line = raw.split([';', '#']).next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            section = line.trim_matches(['[', ']']).trim().to_ascii_lowercase();
            saw_steps |= section == "steps";
            saw_aspect |= section == "aspect";
            continue;
        }
        let n = number + 1;
        let Some((key, value)) = line.split_once('=') else {
            options.problems.push(format!("line {n}: no '=' in \"{}\"", raw.trim()));
            continue;
        };
        let (key, value) = (key.trim().to_ascii_lowercase(), value.trim());
        if section == "photos" {
            continue; // read by the photo copier
        }
        if section == "aspect" {
            if key == "frame_tint" {
                match value.parse::<u8>() {
                    Ok(v) if v <= 100 => options.frame_tint = v,
                    _ => options.problems.push(format!("line {n}: frame_tint must be 0 to 100")),
                }
                continue;
            }
            if key == "focus_brackets" {
                match value.parse::<u8>() {
                    Ok(v) if v <= 2 => options.brackets = v,
                    _ => options.problems.push(format!("line {n}: focus_brackets must be 0, 1 or 2")),
                }
                continue;
            }
            if key == "blur" {
                match on_off(value) {
                    Some(v) => options.blur = v,
                    None => options.problems.push(format!("line {n}: blur must be 1 or 0")),
                }
                continue;
            }
            if key == "remember_shape" {
                match on_off(value) {
                    Some(v) => options.remember_shape = v,
                    None => options.problems.push(format!("line {n}: remember_shape must be 1 or 0")),
                }
                continue;
            }
            if key == "crop_photos" {
                match on_off(value) {
                    Some(v) => options.crop_photos = v,
                    None => options.problems.push(format!("line {n}: crop_photos must be 1 or 0")),
                }
                continue;
            }
            if key == "custom" {
                if on_off(value) == Some(false) {
                    continue;
                }
                let custom = value.split_once(':').and_then(|(w, h)| Some((w.trim().parse::<u32>().ok()?, h.trim().parse::<u32>().ok()?)));
                match custom.filter(|(w, h)| (1..=100).contains(w) && (1..=100).contains(h)) {
                    Some(shape) => custom_shape = Some(shape),
                    None => options.problems.push(format!("line {n}: custom must be a shape like 21:9, or 0")),
                }
                continue;
            }
            let shape = key.split_once(':').and_then(|(w, h)| Some((w.trim().parse::<u32>().ok()?, h.trim().parse::<u32>().ok()?)));
            let Some((w, h)) = shape.filter(|(w, h)| (1..=100).contains(w) && (1..=100).contains(h)) else {
                options.problems.push(format!("line {n}: \"{key}\" is not a shape (write e.g. 21:9)"));
                continue;
            };
            match on_off(value) {
                Some(true) => options.shapes.push((w, h)),
                Some(false) => {}
                None => options.problems.push(format!("line {n}: {key} must be 1 or 0")),
            }
            continue;
        }
        if section == "steps" {
            let number = key.trim_end_matches('x').trim();
            let Ok(zoom) = number.parse::<f32>() else {
                options.problems.push(format!("line {n}: \"{key}\" is not a zoom (write e.g. 0.5 or 10)"));
                continue;
            };
            if !(ZOOM_MIN..=ZOOM_MAX).contains(&zoom) {
                options.problems.push(format!("line {n}: zoom {zoom} is outside {ZOOM_MIN} to {ZOOM_MAX}"));
                continue;
            }
            match on_off(value) {
                Some(true) => options.steps.push(zoom),
                Some(false) => {}
                None => options.problems.push(format!("line {n}: {key} must be 1 or 0")),
            }
            continue;
        }
        match key.as_str() {
            "control_in" | "control_out" | "control_shape" => match u32::from_str_radix(value.trim_start_matches("0x").trim_start_matches("0X"), 16) {
                Ok(v) if key == "control_in" => options.control_in = v,
                Ok(v) if key == "control_shape" => options.control_shape = v,
                Ok(v) => options.control_out = v,
                Err(_) => options.problems.push(format!("line {n}: {key} must be a hex control hash")),
            },
            "enabled" | "smooth_zoom" | "find_controls" | "probe" | "full_resolution_photos" => match on_off(value) {
                Some(v) if key == "enabled" => options.enabled = v,
                Some(v) if key == "full_resolution_photos" => options.full_photos = v,
                Some(v) if key == "probe" => options.probe = v,
                Some(v) if key == "find_controls" => options.find_controls = v,
                Some(v) => options.smooth = v,
                None => options.problems.push(format!("line {n}: {key} must be 1 or 0")),
            },
            "zoom_sound" => match value {
                "0" | "1" | "2" => options.zoom_sound = value.as_bytes()[0] - b'0',
                _ => options.problems.push(format!("line {n}: zoom_sound must be 0, 1 or 2")),
            },
            "hold_speed" | "hold_ramp" | "start_zoom" | "glide_time" | "look_sensitivity" | "fisheye" => match value.parse::<f32>() {
                Ok(v) if key == "fisheye" && (0.0..=3.0).contains(&v) => options.fisheye = v,
                Ok(v) if key == "look_sensitivity" && (0.0..=2.0).contains(&v) => options.look_sensitivity = v,
                Ok(v) if key == "hold_speed" && (0.05..=20.0).contains(&v) => options.hold_speed = v,
                Ok(v) if key == "hold_ramp" && (0.0..=20.0).contains(&v) => options.hold_ramp = v,
                Ok(v) if key == "glide_time" && (0.0..=5.0).contains(&v) => options.glide_time = v,
                Ok(v) if key == "start_zoom" && (ZOOM_MIN..=ZOOM_MAX).contains(&v) => options.start = v,
                _ => options.problems.push(format!("line {n}: {key} = \"{value}\" is not a usable number")),
            },
            _ => options.problems.push(format!("line {n}: \"{key}\" is not an option")),
        }
    }
    if !saw_aspect {
        options.shapes = DEFAULT_SHAPES.iter().filter(|s| s.2).map(|s| (s.0, s.1)).collect();
    }
    options.shapes.extend(custom_shape);
    // The same shape twice (e.g. 2:1 and 4:2) once.
    let mut kept: Vec<(u32, u32)> = Vec::new();
    for (w, h) in std::mem::take(&mut options.shapes) {
        if !kept.iter().any(|(a, b)| a * h == b * w) {
            kept.push((w, h));
        }
    }
    options.shapes = kept;
    if !saw_steps {
        options.steps = DEFAULT_STEPS.iter().filter(|s| s.1).map(|s| s.0).collect();
    }
    options.steps.sort_by(f32::total_cmp);
    options.steps.dedup_by(|a, b| (*a - *b).abs() < 0.001);
    if options.steps.is_empty() {
        options.problems.push("no zoom step is switched on: the game's own X1 to X5 are used".into());
        options.steps = vec![1.0, 2.0, 3.0, 4.0, 5.0];
    }
    options
}

// ---------------------------------------------------------------- zoom

impl Options {
    /// The side bars' tint for shapes other than 1:1: the game's own with its blur.
    fn side_tint(&self) -> u8 {
        if self.blur { GAME_TINT } else { self.frame_tint }
    }
    fn lowest(&self) -> f32 {
        self.steps[0]
    }
    fn highest(&self) -> f32 {
        self.steps[self.steps.len() - 1]
    }
    /// The zoom the camera opens at: start_zoom if it can be reached, else the nearest step.
    fn opening(&self) -> f32 {
        if self.smooth {
            return self.start.clamp(self.lowest(), self.highest());
        }
        *self.steps.iter().min_by(|a, b| (*a - self.start).abs().total_cmp(&(*b - self.start).abs())).unwrap_or(&1.0)
    }
    /// The next step above (`up`) or below the zoom, or the zoom itself at the end.
    fn next_step(&self, zoom: f32, up: bool) -> f32 {
        if up {
            self.steps.iter().copied().find(|s| *s > zoom + 0.001).unwrap_or(zoom)
        } else {
            self.steps.iter().rev().copied().find(|s| *s < zoom - 0.001).unwrap_or(zoom)
        }
    }
    /// A tap with smooth zoom: the next 0.1x mark.
    fn tap(&self, zoom: f32, up: bool) -> f32 {
        let tenths = (zoom * 10.0).round();
        let next = if up { (tenths + 1.0) / 10.0 } else { (tenths - 1.0) / 10.0 };
        next.clamp(self.lowest(), self.highest())
    }
    /// Held with smooth zoom for `seconds` more, `held` seconds into the hold.
    fn hold(&self, zoom: f32, up: bool, seconds: f32, held: f32) -> f32 {
        let rate = self.hold_speed + self.hold_ramp * held;
        let factor = (rate * seconds * if up { 1.0 } else { -1.0 }).exp2();
        (zoom * factor).clamp(self.lowest(), self.highest())
    }
}

/// The D-pad, as the mod's zoom sees it.
struct Pad {
    up: bool,
    down: bool,
    /// The direction held and since when; ignored until released when the camera opens.
    since: Option<Instant>,
    blocked: bool,
    last: Instant,
    /// The game's zoom controls: presses counted so far, and the press under way
    /// per direction (in, out): when it started and when it last pulsed.
    pulses: [u32; 2],
    pressing: [Option<Instant>; 2],
    last_pulse: [Instant; 2],
    /// Whether the game's pad values have shown the D-pad held during a press
    /// (else a hold is a run of pulses).
    raw_works: bool,
}

/// With no pad values to go by, a press counts as held while it pulses at least this often.
const PULSE_GAP: Duration = Duration::from_millis(350);

// ---------------------------------------------------------------- log

fn own_folder(module: usize) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let mut name = vec![0u16; 4096];
    // SAFETY: our own buffer and its length; `module` is this DLL's handle.
    let n = unsafe { GetModuleFileNameW(module as *mut c_void, name.as_mut_ptr(), name.len() as u32) } as usize;
    if n == 0 || n >= name.len() {
        return None;
    }
    PathBuf::from(std::ffi::OsString::from_wide(&name[..n])).parent().map(Path::to_path_buf)
}

fn clock(unix_seconds: u64) -> Option<String> {
    let file_time = unix_seconds.checked_add(11_644_473_600)?.checked_mul(10_000_000)?;
    let mut utc = SystemTimeParts::default();
    let mut local = SystemTimeParts::default();
    // SAFETY: valid pointers to our own values; a FILETIME is 64 bits, low half first.
    let ok = unsafe { FileTimeToSystemTime(&file_time, &mut utc) != 0 && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) != 0 };
    ok.then(|| format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", local.year, local.month, local.day, local.hour, local.minute, local.second))
}

struct Log {
    file: Option<fs::File>,
    lines: usize,
    once: HashSet<String>,
}

impl Log {
    fn open(path: &Path) -> Log {
        Log { file: fs::File::create(path).ok(), lines: 0, once: HashSet::new() }
    }
    fn line(&mut self, text: &str) {
        if self.lines >= LOG_LINES_MAX {
            return;
        }
        self.lines += 1;
        if let Some(file) = &mut self.file {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let _ = writeln!(file, "{}  {text}", clock(now).unwrap_or_else(|| now.to_string()));
            let _ = file.flush();
        }
    }
    fn line_once(&mut self, text: &str) {
        if self.once.insert(text.to_owned()) {
            self.line(text);
        }
    }
}

// ---------------------------------------------------------------- the mod

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn load_options(path: &Path, log: &mut Log) -> Options {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(_) => {
            match fs::write(path, default_options()) {
                Ok(()) => log.line(&format!("made {}", path.display())),
                Err(error) => log.line(&format!("could not make {}: {error}", path.display())),
            }
            default_options()
        }
    };
    let options = parse_options(&text);
    for problem in &options.problems {
        log.line(&format!("{OPTIONS_FILE}: {problem}"));
    }
    let steps: Vec<String> = options.steps.iter().map(|s| format!("{s}x")).collect();
    log.line(&format!(
        "options: {}, {}, steps {}",
        if options.enabled { "on" } else { "OFF" },
        if options.smooth { format!("hold to zoom ({}/s, +{}/s each second)", options.hold_speed, options.hold_ramp) } else { "step zoom".to_owned() },
        steps.join(" ")
    ));
    options
}

/// Puts the zoom controls from the options into place; with find_controls, the
/// finder gets every control the game knows (once its control map is loaded).
fn apply_controls(options: &Options, base: usize, log: &mut Log) {
    // The glide reaches 95% of the way in glide_time (three time constants).
    GLIDE_TAU.store((options.glide_time / 3.0).to_bits(), Ordering::Relaxed);
    set_f32(&LOOK_POWER, options.look_sensitivity);
    set_f32(&FISHEYE, options.fisheye);
    zoom_sound::MODE.store(if options.enabled { options.zoom_sound } else { 0 }, Ordering::Relaxed);
    CONTROL_IN.store(options.control_in, Ordering::Relaxed);
    CONTROL_OUT.store(options.control_out, Ordering::Relaxed);
    CONTROL_SHAPE.store(if options.shapes.len() > 1 { options.control_shape } else { 0 }, Ordering::Relaxed);
    CROP_PHOTOS.store(options.crop_photos, Ordering::Relaxed);
    let Ok(mut finder) = FINDER.lock() else { return };
    if !options.find_controls {
        *finder = None;
        return;
    }
    if finder.as_ref().is_some_and(|f| !f.keys.is_empty()) {
        return;
    }
    let keys = control_keys(base);
    log.line(&format!("find_controls: watching {} game controls; every press and release is logged while the camera is open", keys.len()));
    *finder = Some(Finder { held: vec![false; keys.len()], keys, changes: Vec::new() });
}

/// The text of one [section] of an ini (its lines up to the next section).
fn section_of(text: &str, name: &str) -> Option<String> {
    let mut lines = text.lines().skip_while(|l| !l.trim().eq_ignore_ascii_case(&format!("[{name}]")));
    lines.next()?;
    Some(lines.take_while(|l| !l.trim_start().starts_with('[')).collect::<Vec<_>>().join("\n"))
}

/// Starts the photo copier (was MorePics) with the [photos] section of the ini.
/// An ini without one gets it: MorePics' own settings if it was in use, else the defaults.
fn start_photos(own: &Path, path: &Path, log: &mut Log) {
    let mut text = fs::read_to_string(path).unwrap_or_default();
    if !text.is_empty() && section_of(&text, "aspect").is_none() {
        // An ini from before the shapes: the [aspect] section goes in before [photos].
        let section = default_aspect_section();
        text = match text.find("\n[photos]") {
            Some(at) => format!("{}\n\n{section}{}", text[..at].trim_end(), &text[at..]),
            None => format!("{}\n\n{section}", text.trim_end()),
        };
        match fs::write(path, &text) {
            Ok(()) => log.line("added [aspect] (picture shapes on Square) to the ini"),
            Err(error) => log.line(&format!("could not add [aspect] to {}: {error}", path.display())),
        }
    }
    if section_of(&text, "photos").is_none() {
        let old = own.join(photos::OLD_OPTIONS_FILE);
        let section = match fs::read_to_string(&old) {
            Ok(old_text) => {
                let mut options = photos::parse_options(&old_text);
                options.enabled = true; // MorePics was in use
                log.line(&format!("took MorePics' settings from {} into [photos]", old.display()));
                photos::section_text(&options)
            }
            Err(_) => photos::DEFAULT_SECTION.to_owned(),
        };
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push('\n');
        text.push_str(&section);
        if let Err(error) = fs::write(path, &text) {
            log.line(&format!("could not add [photos] to {}: {error}", path.display()));
        }
    }
    let options = photos::parse_options(&section_of(&text, "photos").unwrap_or_default());
    let own = own.to_path_buf();
    let _ = std::thread::Builder::new().name("EnhancedCam photos".to_owned()).spawn(move || {
        let _ = std::panic::catch_unwind(move || photos::run(own, options, shape_at));
    });
}

fn run(module: usize) {
    let Some(own) = own_folder(module) else { return };
    let mut log = Log::open(&own.join(LOG_FILE));
    log.line(&format!("EnhancedCam {} started", env!("CARGO_PKG_VERSION")));
    let path = own.join(OPTIONS_FILE);
    let mut options = load_options(&path, &mut log);
    start_photos(&own, &path, &mut log);
    let mut stamp = modified(&path);
    let mut checked = Instant::now();

    let started = Instant::now();
    let base = loop {
        if let Some(base) = find_game() {
            break base;
        }
        if started.elapsed() > Duration::from_secs(600) {
            log.line("the game's code was not found, or it is another version than this mod knows (made for 1.0.2.1): nothing is changed");
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
    };
    // Phone photos at the display's size (the game sizes each photo when it is taken).
    if options.full_photos {
        // Vodka's launcher setting, beside its folder of mods.
        let configured = own.parent().and_then(|v| fs::read_to_string(v.join("launcher-config.json")).ok()).and_then(|t| {
            let at = t.find("\"resolution\"")?;
            let rest = &t[at + 12..];
            let open = rest.find('"')? + 1;
            let close = open + rest[open..].find('"')?;
            live::parse_size(&rest[open..close])
        });
        match live::full_size_photos(base, configured) {
            Ok((w, h)) => log.line(&format!("phone photos: {w} x {h}, the display's size")),
            Err(problem) => log.line(&format!("phone photos stay the game's size: {problem}")),
        }
    }
    if let Err(problem) = install_hook(base) {
        log.line(&format!("the camera hook was not put in: {problem}; nothing is changed"));
        return;
    }
    log.line(&format!("game code found at {base:#x}; phone camera hook in"));
    if let Err(problem) = live::install_lens(base) {
        log.line(&format!("{problem}: no fisheye below 1x"));
    }
    if let Err(problem) = live::install(base) {
        log.line(&format!("{problem}: the frame follows the picture shape only from the next camera opening"));
    }
    CONTROL_NATIVE.store(base + IS_CONTROL_PRESSED, Ordering::Relaxed);
    GAME_BASE.store(base, Ordering::Relaxed);
    if section_bytes_ok(base) {
        let _ = std::thread::Builder::new().name("EnhancedCam frame".to_owned()).spawn(move || blur_watcher(base));
    } else {
        log.line("the camera frame's settings are not where this mod expects: picture shapes will not take the blur off");
    }
    apply_controls(&options, base, &mut log);
    // The ASPECT RATIO row in the camera's hints: a row added to the layout the game opens.
    #[cfg(feature = "research")]
    if options.probe {
        let _ = layout_file::TEST_FILE.set(own.join("EnhancedCam-layout-test.rbf"));
    }
    match hint_row::install(base) {
        Err(problem) => log.line(&format!("{problem}: no ASPECT RATIO row in the camera's hints")),
        Ok(()) => {
            layout_file::set_maker(hint_row::camera_layout);
            match layout_file::install(base) {
                Ok(()) => log.line("camera hints: ASPECT RATIO row on Square"),
                Err(problem) => log.line(&format!("{problem}: no ASPECT RATIO row in the camera's hints")),
            }
        }
    }
    if let Err(problem) = zoom_sound::install(base) {
        log.line(&format!("{problem}: zoom_sound has no effect"));
    }
    #[cfg(feature = "research")]
    if options.probe {
        match probe::start(base) {
            Ok(()) => log.line(r"diagnostics: research pipe \\.\pipe\EnhancedCam-probe open, button injection in"),
            Err(problem) => log.line(&format!("diagnostics: research pipe open; {problem}")),
        }
    }
    #[cfg(not(feature = "research"))]
    if options.probe {
        log.line("probe = 1: this build has no research pipe (built without the research feature)");
    }

    // The game loads SDL3 after the mods: look for it until it is there.
    let mut sdl = Sdl::find();
    let mut sdl_tried = Instant::now();
    log.line(if sdl.is_some() { "reading the D-pad through SDL3" } else { "SDL3 not loaded yet: looking again every second" });

    let mut label: Option<Label> = None;
    let mut label_tried: Option<Instant> = None;
    let mut search: Option<std::thread::JoinHandle<Found>> = None;
    let mut open = false;
    let mut zoom = 1.0f32;
    let mut game_step_seen = 0;
    let mut pad = Pad {
        up: false,
        down: false,
        since: None,
        blocked: false,
        last: Instant::now(),
        pulses: [0; 2],
        pressing: [None; 2],
        last_pulse: [Instant::now(); 2],
        raw_works: false,
    };
    let mut logged_zoom = f32::NAN;
    let mut was_zooming = false;
    // The picture shape (index into options.shapes), kept from one opening to the next.
    let mut shape = 0usize;
    let mut shape_pulses = PULSES_SHAPE.load(Ordering::Relaxed);
    let mut shape_noted: Option<(u32, u32)> = None;
    // The camera layout: the mod's copy once found, the search for it, when last tried.
    let mut frame: Option<Frame> = None;
    let mut frame_search: Option<std::thread::JoinHandle<(Option<LayoutRecord>, Duration)>> = None;
    let mut frame_tried: Option<Instant> = None;
    // Whether the search has run since the camera was opened.
    let mut searched_open = false;
    // The open camera screen (for switching its frame live), the search for it,
    // when last tried, and the shape the screen shows.
    let mut screen_search: Option<std::thread::JoinHandle<(live::Prepared, f32)>> = None;
    let mut screen_ready: Option<(live::Screen, Vec<usize>, f32)> = None;
    let mut screen_alpha = 0.0f32;
    let mut screen_due: Option<Instant> = None;
    let mut screen_tries = 0u32;
    let mut screen_shape: Option<(u32, u32)> = None;
    // Whether the open screen was set once (the layout may be found only as the
    // camera opens, after the screen was built from the game's own).
    let mut screen_set = false;
    let mut refused_seen = live::REFUSED.load(Ordering::Relaxed);

    loop {
        std::thread::sleep(Duration::from_millis(4));

        if checked.elapsed() > Duration::from_millis(500) {
            checked = Instant::now();
            if modified(&path) != stamp {
                std::thread::sleep(Duration::from_millis(150)); // let the editor finish writing
                stamp = modified(&path);
                options = load_options(&path, &mut log);
                apply_controls(&options, base, &mut log);
                zoom = if options.smooth { zoom.clamp(options.lowest(), options.highest()) } else { options.next_step(zoom - 0.002, true) };
            }
            if let Some(f) = &frame
                && !f.still_ours()
            {
                log.line("the camera layout was reloaded: looking for it again");
                frame = None;
            }
            // The game loads the layout when the camera first opens: look then, and every 20 s.
            let due = frame_tried.is_none_or(|t| t.elapsed() > Duration::from_secs(20)) || (open && frame_tried.is_some_and(|t| t.elapsed() > Duration::from_secs(2)) && !searched_open);
            if frame.is_none() && frame_search.is_none() && due {
                frame_tried = Some(Instant::now());
                searched_open |= open;
                frame_search = std::thread::Builder::new()
                    .name("EnhancedCam layout".to_owned())
                    .spawn(move || {
                        let started = Instant::now();
                        (find_layout_record(), started.elapsed())
                    })
                    .ok();
            }
            if let Some(l) = &label
                && !l.still_there()
            {
                log.line("the prompt text moved (text reloaded): looking for it again");
                label = None;
                label_tried = None;
            }
        }

        if frame_search.as_ref().is_some_and(|h| h.is_finished()) {
            let (found, took) = frame_search.take().and_then(|h| h.join().ok()).unwrap_or((None, Duration::ZERO));
            match found {
                Some(found) => {
                    let f = Frame::take_over(found);
                    log.line(&format!("camera layout found ({:#x} bytes, in {:.1} s): the frame follows the picture shape from the next camera opening", f.size, took.as_secs_f32()));
                    frame = Some(f);
                }
                None => log.line_once(&format!("camera layout not loaded yet (search took {:.1} s): looking again when the camera opens, and every 20 seconds", took.as_secs_f32())),
            }
        }
        // The frame the camera screen gets when it is next built.
        if let Some(f) = &mut frame {
            let shape_now = options.shapes.get(shape).copied().unwrap_or((1, 1));
            let want = if options.enabled { shape_now } else { (1, 1) };
            #[cfg(feature = "research")]
            {
                probe::FRAME_OWN.store(f.own, Ordering::Relaxed);
                probe::FRAME_RECORD.store(f.record, Ordering::Relaxed);
                probe::SHAPE_NOW.store(want.0 << 16 | want.1, Ordering::Relaxed);
            }
            if f.show(want, options.side_tint(), options.brackets) {
                log.line(&format!("camera frame set to {}:{} (shows from the next camera opening)", want.0, want.1));
            }
        }

        let seen = SEEN_MS.load(Ordering::Relaxed);
        if now_ms().saturating_sub(seen) > 100 {
            live::set_lens(0.0); // the camera is no longer updated: the game's own lens
        }
        let now_open = seen != 0 && now_ms().saturating_sub(seen) < CLOSED_AFTER_MS;
        #[cfg(feature = "research")]
        probe::CAMERA_OPEN.store(now_open, Ordering::Relaxed);
        if now_open != open {
            open = now_open;
            if open {
                zoom = options.opening();
                pad.blocked = true;
                pad.pulses = [PULSES_IN.load(Ordering::Relaxed), PULSES_OUT.load(Ordering::Relaxed)];
                pad.pressing = [None; 2];
                apply_controls(&options, base, &mut log);
                game_step_seen = GAME_STEP.load(Ordering::Relaxed);
                // The screen is built from the layout as it is now.
                let (built, tint, _) = frame.as_ref().and_then(|f| f.set).unwrap_or(((1, 1), GAME_TINT, 1));
                screen_shape = Some(built);
                screen_set = false;
                screen_alpha = live::tint_alpha(frame_tint(built, tint));
                screen_due = Some(Instant::now() + Duration::from_millis(600));
                screen_ready = None;
                screen_tries = 0;
                log.line(&format!("phone camera open ({} updates so far); zoom {zoom}x", CALLS.load(Ordering::Relaxed)));
            } else {
                searched_open = false;
                screen_shape = None;
                screen_ready = None;
                if !options.remember_shape {
                    shape = options.shapes.iter().position(|&(w, h)| w == h).unwrap_or(0);
                }
                WANT_FOCAL.store(0, Ordering::Relaxed);
                BLUR_OFF.store(false, Ordering::Relaxed);
                live::set_blur_aspect(1.0);
                hint_row::forget();
                if let Some(said) = zoom_sound::forget() {
                    log.line(&said);
                }
                if let Some(l) = &mut label {
                    l.restore();
                }
                log.line(&format!("phone camera closed (other uses of the camera seen: {})", FOREIGN.load(Ordering::Relaxed)));
            }
        }
        // The finder's changes, for the log.
        if let Ok(mut finder) = FINDER.try_lock()
            && let Some(f) = finder.as_mut()
            && !f.changes.is_empty()
        {
            let changes = std::mem::take(&mut f.changes);
            drop(finder);
            for (key, down) in changes {
                log.line(&format!("control {key:#010x} {}", if down { "pressed" } else { "released" }));
            }
        }
        // The hint row's text, ready for the next opening (the layout is made then).
        hint_row::want(if options.enabled && options.shapes.len() > 1 { options.shapes.get(shape).or(options.shapes.first()).copied() } else { None });
        if !open {
            continue;
        }
        if !options.enabled {
            WANT_FOCAL.store(0, Ordering::Relaxed);
            BLUR_OFF.store(false, Ordering::Relaxed);
            live::set_blur_aspect(1.0);
            if let Some(l) = &mut label {
                l.restore();
            }
            continue;
        }

        if sdl.is_none() && sdl_tried.elapsed() > Duration::from_secs(1) {
            sdl_tried = Instant::now();
            sdl = Sdl::find();
            if sdl.is_some() {
                log.line("SDL3 found: reading the D-pad through it");
            } else {
                log.line_once("SDL3 still not loaded: until it is, zoom follows the game's own steps");
            }
        }

        // The picture shape: Square moves to the next one.
        let presses = PULSES_SHAPE.load(Ordering::Relaxed);
        if presses != shape_pulses {
            shape_pulses = presses;
            if options.shapes.len() > 1 {
                shape = (shape + 1) % options.shapes.len();
            }
        }
        if shape >= options.shapes.len() {
            shape = 0;
        }
        let current = options.shapes.get(shape).copied().unwrap_or((1, 1));
        if shape_noted != Some(current) {
            shape_noted = Some(current);
            if let Ok(mut shapes) = SHAPES.lock() {
                shapes.push((unix_now(), current.0, current.1));
            }
            log.line(&format!("picture shape {}:{}", current.0, current.1));
        }

        // The open screen's frame follows the shape (the game's layout redoes it).
        // The screen and its bars' tints are looked for ahead, off this thread, so a
        // press switches at once: the game's thread does it in its next input update.
        if let Some(h) = screen_search.take_if(|h| h.is_finished()) {
            match h.join().ok() {
                Some((Some((s, tints)), alpha_for)) => screen_ready = Some((s, tints, alpha_for)),
                _ => {
                    screen_tries += 1;
                    screen_due = Some(Instant::now() + Duration::from_millis(400));
                    if screen_tries == 5 {
                        log.line_once("the open camera screen was not found yet: until it is, the frame follows the picture shape from the next camera opening");
                    }
                }
            }
        }
        if live::hooked() && screen_shape.is_some_and(|s| s != current || !screen_set) {
            match screen_ready.take() {
                Some((s, tints, alpha_for)) if alpha_for == screen_alpha => {
                    let (width, height) = frame_size(current);
                    let alpha = live::tint_alpha(frame_tint(current, options.side_tint()));
                    let (bw, bh) = brackets_size(current, options.brackets);
                    live::request(s, (width as f32, height as f32), (bw as f32, bh as f32), tints, screen_alpha, alpha);
                    let what = if screen_shape == Some(current) { "set" } else { "switched" };
                    screen_shape = Some(current);
                    screen_set = true;
                    screen_alpha = alpha;
                    // The game redraws the bars after the switch: look for them again then.
                    screen_due = Some(Instant::now() + Duration::from_millis(300));
                    log.line(&format!("camera frame {what} to {}:{} on the open screen", current.0, current.1));
                }
                _ if screen_search.is_none() && screen_due.is_none_or(|t| t > Instant::now() + Duration::from_millis(400)) => screen_due = Some(Instant::now()),
                _ => {}
            }
        }
        if screen_shape.is_some() && screen_ready.is_none() && screen_search.is_none() && screen_tries < 30 && screen_due.is_some_and(|t| Instant::now() >= t) {
            screen_due = None;
            let alpha_now = screen_alpha;
            screen_search = std::thread::Builder::new().name("EnhancedCam screen".to_owned()).spawn(move || (live::prepare(alpha_now), alpha_now)).ok();
        }
        // The blur goes with the shape the screen shows: the game's own blur, with its
        // clear area set to the shape (or off, with blur = 0 or where that can't be set).
        let shown = if live::hooked() { screen_shape.unwrap_or(current) } else { current };
        let fitted = if options.blur {
            live::set_blur_aspect(blur_aspect(shown))
        } else {
            live::set_blur_aspect(1.0);
            false
        };
        BLUR_OFF.store(shown.0 != shown.1 && !fitted, Ordering::Relaxed);
        let refused = live::REFUSED.load(Ordering::Relaxed);
        if refused != refused_seen {
            refused_seen = refused;
            log.line("the open camera screen changed: the frame shows the picture shape from the next camera opening");
        }

        // The D-pad.
        let elapsed = pad.last.elapsed().as_secs_f32().min(0.1);
        pad.last = Instant::now();
        let controls_known = options.control_in != 0 && options.control_out != 0;
        let from_game = controls_known && now_ms().saturating_sub(CONTROL_READ_MS.load(Ordering::Relaxed)) < CLOSED_AFTER_MS;
        // SDL only counts when it has a gamepad (Vodka leaves PlayStation pads out of SDL).
        let sdl_pads = sdl.as_mut().is_some_and(|sdl| {
            sdl.refresh();
            !sdl.pads.is_empty()
        });
        let zoom_before = zoom;
        let mut no_sdl: Option<Sdl> = None;
        match (from_game, if sdl_pads { &mut sdl } else { &mut no_sdl }) {
            (true, _) => {
                // A press starts when the game's zoom control fires (so it only counts
                // when the camera takes it); it lasts while the D-pad is held.
                let raw = raw_dpad(base);
                let counts = [PULSES_IN.load(Ordering::Relaxed), PULSES_OUT.load(Ordering::Relaxed)];
                for d in 0..2 {
                    let up = d == 0;
                    let new = counts[d].wrapping_sub(pad.pulses[d]);
                    pad.pulses[d] = counts[d];
                    let raw_held = raw.map(|r| if up { r.0 } else { r.1 });
                    if new > 0 {
                        pad.last_pulse[d] = Instant::now();
                        if raw_held == Some(true) && !pad.raw_works {
                            pad.raw_works = true;
                            log.line("D-pad holds read from the game's pad values");
                        }
                    }
                    let held = match raw_held {
                        Some(h) if pad.raw_works => h,
                        _ => pad.last_pulse[d].elapsed() < PULSE_GAP,
                    };
                    if pad.blocked {
                        // The press that opened the camera: wait for its release.
                        continue;
                    }
                    match pad.pressing[d] {
                        None if new > 0 => {
                            pad.pressing[d] = Some(Instant::now());
                            zoom = if options.smooth { options.tap(zoom, up) } else { options.next_step(zoom, up) };
                        }
                        Some(_) if !held => pad.pressing[d] = None,
                        Some(since) => {
                            if !options.smooth {
                                // Held in step zoom: a step per repeat, like the game.
                                for _ in 0..new {
                                    zoom = options.next_step(zoom, up);
                                }
                            } else if since.elapsed() >= HOLD_AFTER {
                                zoom = options.hold(zoom, up, elapsed, (since.elapsed() - HOLD_AFTER).as_secs_f32());
                            }
                        }
                        None => {}
                    }
                }
                if pad.blocked {
                    let any_raw = raw.is_some_and(|r| r.0 || r.1) && pad.raw_works;
                    let any_pulse = pad.last_pulse.iter().any(|t| t.elapsed() < PULSE_GAP);
                    if !any_raw && !any_pulse {
                        pad.blocked = false;
                    }
                }
            }
            (false, Some(_)) => {
                let (up, down) = match &mut sdl {
                    Some(sdl) => sdl.dpad(),
                    None => (false, false),
                };
                if pad.blocked {
                    // Held while the camera opened (the press that opened it): wait for release.
                    if !up && !down {
                        pad.blocked = false;
                    }
                } else {
                    let pressed_up = up && !pad.up;
                    let pressed_down = down && !pad.down && !up;
                    if pressed_up || pressed_down {
                        pad.since = Some(Instant::now());
                        zoom = if options.smooth { options.tap(zoom, pressed_up) } else { options.next_step(zoom, pressed_up) };
                    } else if options.smooth
                        && (up || down)
                        && pad.since.is_some_and(|t| t.elapsed() >= HOLD_AFTER)
                    {
                        zoom = options.hold(zoom, up, elapsed, pad.since.map_or(0.0, |t| (t.elapsed() - HOLD_AFTER).as_secs_f32()));
                    }
                    if !up && !down {
                        pad.since = None;
                    }
                }
                pad.up = up;
                pad.down = down;
            }
            (false, None) => {
                // No input source: follow the game's own steps.
                let step = GAME_STEP.load(Ordering::Relaxed);
                if step != game_step_seen {
                    let up = step > game_step_seen;
                    game_step_seen = step;
                    zoom = if options.smooth { options.tap(zoom, up) } else { options.next_step(zoom, up) };
                }
            }
        }
        // The zoom sound: each step taken; with smooth zoom, each start of a
        // movement and each step passed while it goes on.
        let zooming = (zoom - zoom_before).abs() > 1e-4;
        let passed = |z: f32| options.steps.iter().filter(|&&s| s <= z + 1e-4).count();
        if zooming && (!options.smooth || !was_zooming || passed(zoom) != passed(zoom_before)) {
            zoom_sound::ask();
        }
        was_zooming = zooming;
        let shown = (zoom * 10.0).round() / 10.0;
        let focal = focal_for(if options.smooth { zoom } else { shown });
        WANT_FOCAL.store(focal.to_bits(), Ordering::Relaxed);

        // The prompt.
        if label.is_none() && search.is_none() && label_tried.is_none_or(|t| t.elapsed() > Duration::from_secs(3)) {
            label_tried = Some(Instant::now());
            search = std::thread::Builder::new().name("EnhancedCam text".to_owned()).spawn(move || find_label(base)).ok();
        }
        if search.as_ref().is_some_and(|s| s.is_finished())
            && let Some(done) = search.take()
        {
            match done.join().ok().flatten() {
                Some((record, at, template)) => {
                    log.line(&format!("prompt text found: \"{}\"", String::from_utf8_lossy(&template)));
                    label = Some(Label::new(record, at, template));
                }
                None => log.line_once("prompt text not found yet: the prompt keeps the game's numbers for now"),
            }
        }
        if let Some(l) = &mut label
            && let Some(text) = label_text(&l.template, shown)
        {
            l.show(&text);
        }
        hint_row::want((options.shapes.len() > 1).then_some(current));

        if shown != logged_zoom && pad.since.is_none() && pad.pressing.iter().all(Option::is_none) {
            logged_zoom = shown;
            log.line(&format!("zoom {shown}x: {focal:.1} mm, {:.1} degrees", fov_for(focal)));
        }
    }
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lens_matches_the_game() {
        // Seen in the game: X1 49.550278, X2 34.50215, X3 26.33778, X4 21.261627, X5 17.81267 degrees.
        for (step, fov) in [(1.0, 49.550_278), (2.0, 34.502_15), (3.0, 26.337_78), (4.0, 21.261_627), (5.0, 17.812_67)] {
            assert!((fov_for(focal_for(step)) - fov).abs() < 0.001, "X{step}");
        }
        assert_eq!(focal_for(0.5), 13.0);
        assert!((focal_for(10.0) - 139.794).abs() < 0.01);
        assert!((focal_for(0.999) - focal_for(1.0)).abs() < 0.05, "no jump at 1x");
    }

    #[test]
    fn shapes_come_from_the_ini() {
        let o = parse_options("");
        assert_eq!(o.shapes, vec![(1, 1), (16, 9), (9, 16)], "defaults: no custom shape");
        assert_eq!(o.brackets, 1);
        assert_eq!(parse_options("[aspect]\nfocus_brackets = 0\n").brackets, 0);
        assert_eq!(parse_options("[aspect]\nfocus_brackets = 3\n").problems.len(), 1);
        assert_eq!(brackets_size((16, 9), 2), (520.0, 292.0));
        assert_eq!(brackets_size((9, 16), 2), (292.0, 520.0));
        assert_eq!(brackets_size((1, 1), 0), (0.0, 0.0));
        assert_eq!(parse_options("[aspect]\n1:1 = 1\ncustom = 21:9\n").shapes, vec![(1, 1), (21, 9)]);
        assert_eq!(parse_options("[aspect]\n1:1 = 1\ncustom = 0\n").shapes, vec![(1, 1)]);
        assert_eq!(parse_options("[aspect]\ncustom = wide\n").problems.len(), 1);
        assert!(o.crop_photos);
        let o = parse_options("[aspect]\ncrop_photos = 0\n16:9 = 1\n32:9 = 1\n64:18 = 1\n1:1 = 0\nwide = 1\n");
        assert_eq!(o.shapes, vec![(16, 9), (32, 9)], "64:18 is 32:9 again");
        assert!(!o.crop_photos);
        assert!(o.remember_shape);
        assert!(!parse_options("[aspect]\nremember_shape = 0\n").remember_shape);
        assert_eq!(o.problems.len(), 1, "{:?}", o.problems);
        assert!(default_options().contains("custom = 0"));
        assert_eq!(parse_options(&default_options()).shapes, vec![(1, 1), (16, 9), (9, 16)]);
    }

    #[test]
    fn the_allowed_zoom_fits_the_games_view_limits() {
        // The hook only writes fields of view of 1 to 130 degrees.
        for zoom in [ZOOM_MIN, ZOOM_MAX] {
            assert!((1.0..=130.0).contains(&fov_for(focal_for(zoom))), "{zoom}x");
        }
    }

    #[test]
    fn game_steps_are_recognised() {
        assert_eq!(game_step(26.0), Some(1));
        assert_eq!(game_step(76.575_005), Some(5));
        assert_eq!(game_step(63.931_26), Some(4));
        assert_eq!(game_step(13.0), None);
        assert_eq!(game_step(89.2), None);
        assert_eq!(game_step(f32::NAN), None);
    }

    #[test]
    fn default_options_read_back() {
        let o = parse_options(&default_options());
        assert!(o.problems.is_empty(), "{:?}", o.problems);
        assert_eq!((o.control_in, o.control_out, o.find_controls), (ZOOM_IN_CONTROL, ZOOM_OUT_CONTROL, false));
        assert!(o.enabled && !o.smooth);
        assert_eq!(o.steps, vec![0.5, 1.0, 2.0, 3.0, 4.0, 5.0, 10.0]);
        assert_eq!(o.opening(), 1.0);
    }

    #[test]
    fn steps_can_be_switched_and_added() {
        let o = parse_options("[EnhancedCam]\nsmooth_zoom = on\nhold_speed = 2\n[steps]\n10x = 1\n0.5 = 0\n1 = 1\n7 = yes\nbad = 1\n200 = 1\n");
        assert_eq!(o.steps, vec![1.0, 7.0, 10.0]);
        assert!(o.smooth);
        assert_eq!(o.hold_speed, 2.0);
        assert_eq!(o.problems.len(), 2);
        let none = parse_options("[steps]\n1 = 0\n");
        assert_eq!(none.steps, vec![1.0, 2.0, 3.0, 4.0, 5.0]);
    }

    #[test]
    fn step_zoom_walks_the_steps_and_stops_at_the_ends() {
        let o = parse_options(&default_options());
        assert_eq!(o.next_step(1.0, false), 0.5);
        assert_eq!(o.next_step(0.5, false), 0.5);
        assert_eq!(o.next_step(5.0, true), 10.0);
        assert_eq!(o.next_step(10.0, true), 10.0);
        let o = parse_options("[steps]\n2 = 1\n5 = 1\n");
        assert_eq!(o.opening(), 2.0, "start_zoom 1 is off: nearest step");
    }

    #[test]
    fn smooth_zoom_taps_and_holds() {
        let o = parse_options("[EnhancedCam]\nsmooth_zoom = 1\n");
        assert_eq!(o.tap(1.0, true), 1.1);
        assert_eq!(o.tap(0.5, false), 0.5);
        assert!((o.tap(0.54, true) - 0.6).abs() < 1e-6);
        // 1.5 doublings/s at the start, 1.5 more every second.
        assert!((o.hold(1.0, true, 1.0, 0.0) - 1.5f32.exp2()).abs() < 1e-4);
        assert!((o.hold(1.0, true, 0.1, 2.0) - 0.45f32.exp2()).abs() < 1e-4);
        assert_eq!(o.hold(9.0, true, 5.0, 0.0), 10.0);
        assert_eq!(o.hold(0.6, false, 5.0, 0.0), 0.5);
        // 1x to 10x and 1x to 100x, held, at 60 fps.
        let o = parse_options("[EnhancedCam]\nsmooth_zoom = 1\n[steps]\n1 = 1\n100 = 1\n");
        let time_to = |target: f32| {
            let (mut z, mut t) = (1.0f32, 0.0f32);
            while z < target {
                z = o.hold(z, true, 1.0 / 60.0, t);
                t += 1.0 / 60.0;
            }
            t
        };
        assert!((1.1..1.5).contains(&time_to(10.0)), "{}", time_to(10.0));
        assert!((2.0..2.4).contains(&time_to(99.9)), "{}", time_to(99.9));
    }

    #[test]
    fn glide_eases_in_and_arrives() {
        let tau = 0.1;
        let mut f = 26.0;
        let mut t = 0.0;
        while f != 139.794 && t < 2.0 {
            f = glide(f, 139.794, 1.0 / 60.0, tau);
            t += 1.0 / 60.0;
            if (t - 0.3f32).abs() < 0.009 {
                let done = (f / 26.0).ln() / (139.794f32 / 26.0).ln();
                assert!((0.93..0.97).contains(&done), "{done} of the way at 0.3 s");
            }
        }
        assert!(t < 1.0, "arrives (snaps the last bit) in {t} s");
        assert_eq!(glide(26.0, 13.0, 0.016, 0.0), 13.0, "glide_time 0 snaps");
        // The same glide at 30 and 150 fps (0.2 s = 6 and 30 frames).
        let at = |fps: f32| (0..(0.2 * fps).round() as usize).fold(26.0, |f, _| glide(f, 76.575, 1.0 / fps, tau));
        assert!((at(30.0) - at(150.0)).abs() < 0.01, "{} vs {}", at(30.0), at(150.0));
    }

    #[test]
    fn look_slows_with_the_zoom() {
        // At 10x the game's own X5 turn of 0.1 rad becomes 0.1 * 76.575 / 139.794.
        let keep = focal_for(5.0) / focal_for(10.0);
        let (h, p) = look_offsets(0.1, 0.0, 0.0, (0.0, 0.0), keep);
        assert!((0.1 + h - 0.1 * keep).abs() < 1e-6);
        assert_eq!(p, 0.0);
        // Pitch never passes the limit; heading wraps.
        let (_, p) = look_offsets(0.0, 0.5, 1.4, (0.0, 0.0), 1.5);
        assert!((1.4 + p - PITCH_LIMIT).abs() < 1e-6);
        assert!(look_offsets(3.0, 0.0, 0.0, (3.0, 0.0), 2.0).0.abs() <= std::f32::consts::PI);
        // keep = 1: nothing changes.
        let (h, p) = look_offsets(0.3, -0.2, 0.1, (0.05, 0.02), 1.0);
        assert!((h - 0.05).abs() < 1e-6 && (p - 0.02).abs() < 1e-6);
    }

    #[test]
    fn turning_the_view_matches_heading_and_pitch() {
        // The game's rows for heading h, pitch p (seen in the camera).
        let rows = |h: f32, p: f32| {
            let (sh, ch, sp, cp) = (h.sin(), h.cos(), p.sin(), p.cos());
            [[ch, sh, 0.0], [-sh * cp, ch * cp, sp], [sh * sp, -ch * sp, cp]]
        };
        let (h, p, dh, dp) = (1.3f32, -0.06f32, 0.4f32, 0.2f32);
        let start = rows(h, p);
        let right = start[0];
        let turned = start.map(|r| rotate(rotate(r, right, dp), [0.0, 0.0, 1.0], dh));
        let want = rows(h + dh, p + dp);
        for (a, b) in turned.iter().flatten().zip(want.iter().flatten()) {
            assert!((a - b).abs() < 1e-5, "{turned:?} vs {want:?}");
        }
    }

    #[test]
    fn prompt_text_uses_the_games_own_words() {
        let t = b"ZOOM (X~1~.0)";
        assert_eq!(label_text(t, 0.5).unwrap(), b"ZOOM (X0.5)");
        assert_eq!(label_text(t, 10.0).unwrap(), b"ZOOM (X10.0)");
        assert_eq!(label_text(t, 100.0).unwrap(), b"ZOOM (X100.0)");
        assert_eq!(label_text(b"X~1~", 2.5).unwrap(), b"X2.5");
    }

    #[test]
    #[ignore]
    fn write_default_ini() {
        let path = std::env::var("ENHANCEDCAM_INI").expect("ENHANCEDCAM_INI");
        fs::write(path, default_options()).unwrap();
    }
}
