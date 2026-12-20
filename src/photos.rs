//! Photos (was the MorePics mod): copies every photo the game saves out as a
//! normal `.jpg`, so a photo the game later drops from its 32-photo gallery is
//! not lost.
//!
//! It only reads the game's photo files (`<data>\<title>\storage\GA4xx_<id>`)
//! and never writes to them or to the game's memory. Its options are the
//! `[photos]` section of EnhancedCam.ini; what it did is in
//! `EnhancedCam-photos.log` beside the DLL. The files it keeps keep MorePics'
//! names, so photos MorePics already copied are not copied again.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DEFAULT_FOLDER: &str = r"%USERPROFILE%\Pictures\GTA6Pics";
/// The folder used in the user's own Pictures when the one asked for cannot be.
const FALLBACK_NAME: &str = "GTA6Pics";
/// MorePics' own options, taken over into EnhancedCam.ini's [photos] once.
pub const OLD_OPTIONS_FILE: &str = "MorePicsOptions.ini";
const LOG_FILE: &str = "EnhancedCam-photos.log";
/// Kept in the pictures folder: the pictures already copied there, so one
/// the user deletes from the folder is not copied again.
const SAVED_LIST: &str = "MorePics-saved.txt";
const LOG_LINES_MAX: usize = 5000;

/// The [photos] section of a new EnhancedCam.ini.
pub const DEFAULT_SECTION: &str = r#"[photos]
; Copies every photo you take out of the game as a .jpg (the game itself only
; keeps 32). Read when the game starts.
enabled = 0

; The folder your photos are copied to. It is made if it does not exist.
; %NAME% is replaced by that Windows variable: %USERPROFILE% is your own
; folder (C:\Users\<you>). Any other folder works too, for example D:\Photos\GTA6
folder = %USERPROFILE%\Pictures\GTA6Pics

; 1: each character's photos go into a folder of their own inside the folder
; above. 0: all photos go straight into it.
by_character = 0

; The names of those folders. The game numbers the two characters 1 and 2,
; and EnhancedCam-photos.log names the number with each photo it saves: if the
; two names turn out the wrong way round, swap them here. "other" is anyone else.
character_1 = Jason
character_2 = Lucia
character_other = Other

; 1: only photos you take from now on are copied; the photos the game already
; held when this was switched on are left alone. 0: every photo the game
; still holds is copied.
new_only = 0
"#;
/// Beside the DLL while `NewOnly` is on: when it was first seen switched on
/// (seconds since 1970). Photos taken before that are left alone.
const NEW_ONLY_FILE: &str = "MorePics-NewOnly-since.txt";

#[repr(C)]
#[derive(Default, Clone, Copy)]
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

#[link(name = "kernel32")]
unsafe extern "system" {
    fn FileTimeToSystemTime(file_time: *const u64, system_time: *mut SystemTimeParts) -> i32;
    fn FindFirstChangeNotificationW(path: *const u16, subtree: i32, filter: u32) -> *mut c_void;
    fn FindNextChangeNotification(handle: *mut c_void) -> i32;
    fn FindCloseChangeNotification(handle: *mut c_void) -> i32;
    fn WaitForMultipleObjects(count: u32, handles: *const *mut c_void, all: i32, ms: u32) -> u32;
    fn SystemTimeToTzSpecificLocalTime(
        zone: *const c_void,
        utc: *const SystemTimeParts,
        local: *mut SystemTimeParts,
    ) -> i32;
}

struct Log {
    file: Option<fs::File>,
    lines: usize,
    /// Messages already written once (errors that would repeat every look).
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
            let stamp = local_time(now).map_or_else(|| now.to_string(), |t| t.clock());
            let _ = writeln!(file, "{stamp}  {text}");
            let _ = file.flush();
        }
    }

    /// A line written only the first time it comes up.
    fn line_once(&mut self, text: &str) {
        if self.once.insert(text.to_owned()) {
            self.line(text);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// Whether photos are copied at all.
    pub enabled: bool,
    folder: String,
    by_character: bool,
    /// Only photos taken since this was switched on are copied.
    new_only: bool,
    /// Folder names by the game's number for the character: 0 is anyone
    /// but the two it numbers 1 and 2.
    characters: [String; 3],
}

impl Default for Options {
    fn default() -> Self {
        Options {
            enabled: false,
            folder: DEFAULT_FOLDER.to_owned(),
            by_character: false,
            new_only: false,
            characters: ["Other".to_owned(), "Jason".to_owned(), "Lucia".to_owned()],
        }
    }
}

impl Options {
    /// The folder inside the pictures folder for a photo with these flags
    /// (their last hex digit is the character), if photos are separated.
    fn subfolder(&self, flags: u32) -> Option<&str> {
        let character = match flags & 0xf {
            n @ (1 | 2) => n as usize,
            _ => 0,
        };
        self.by_character.then(|| self.characters[character].as_str())
    }
}

/// A name usable for one folder: what Windows does not allow in a name is
/// dropped, as are dots and spaces at its end. None if nothing is left.
fn folder_name(text: &str) -> Option<String> {
    let name: String = text.chars().filter(|c| !c.is_control() && !r#"\/:*?"<>|"#.contains(*c)).collect();
    let name = name.trim().trim_end_matches(['.', ' ']);
    (!name.is_empty()).then(|| name.to_owned())
}

fn on_or_off(text: &str) -> Option<bool> {
    match text.to_ascii_lowercase().as_str() {
        "1" | "on" | "yes" | "true" => Some(true),
        "0" | "off" | "no" | "false" => Some(false),
        _ => None,
    }
}

/// `key = value` lines; `;` and `#` start a comment line; a value may be in
/// quotes. What is missing or unreadable keeps its default.
pub fn parse_options(text: &str) -> Options {
    let mut options = Options::default();
    for line in text.lines() {
        let line = line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') || line.starts_with('[') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = value.trim().trim_matches('"').trim();
        let character = |slot: &mut String| {
            if let Some(name) = folder_name(value) {
                *slot = name;
            }
        };
        // A name is taken however it is written: NewOnly, new_only, newonly.
        match key.trim().to_ascii_lowercase().replace('_', "").as_str() {
            "enabled" => options.enabled = on_or_off(value).unwrap_or(options.enabled),
            "folder" if !value.is_empty() => options.folder = value.to_owned(),
            "bycharacter" => options.by_character = on_or_off(value).unwrap_or(options.by_character),
            "newonly" => options.new_only = on_or_off(value).unwrap_or(options.new_only),
            "characterother" => character(&mut options.characters[0]),
            "character1" => character(&mut options.characters[1]),
            "character2" => character(&mut options.characters[2]),
            _ => {}
        }
    }
    options
}

/// `%NAME%` replaced by the environment variable of that name; a name that
/// is not set stays as written.
fn expand_variables(text: &str, lookup: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) => {
                let name = &after[..end];
                match lookup(name) {
                    Some(value) if !name.is_empty() => out.push_str(&value),
                    _ => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after[end + 1..];
            }
            None => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// A photo file's name: `GA` + three hex digits + `_` + the photo's number.
/// Returns the flags and the number.
fn parse_name(name: &str) -> Option<(u32, u64)> {
    let rest = name.strip_prefix("GA")?;
    let (flags, id) = rest.split_once('_')?;
    if flags.len() != 3 || id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((u32::from_str_radix(flags, 16).ok()?, id.parse().ok()?))
}

/// The full picture of a photo (`GA4xx`); the game also keeps a smaller
/// square one (`GA8xx`), which is not copied.
fn is_full_picture(flags: u32) -> bool {
    flags & 0x400 != 0 && flags & 0x800 == 0
}

fn le32(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

#[derive(Debug, PartialEq, Eq)]
struct Photo<'a> {
    /// When it was taken, seconds since 1970 (0 if the file does not say).
    taken: u64,
    jpeg: &'a [u8],
}

/// Finds the JPEG inside one of the game's photo files: an `ASAV` header
/// whose size is at 0x14, then four numbers, the tag `JPEG`, the room kept
/// for the picture, the picture's length and the picture itself.
fn parse_photo(data: &[u8]) -> Result<Photo<'_>, &'static str> {
    if data.get(..4) != Some(b"ASAV".as_slice()) {
        return Err("it does not start with ASAV");
    }
    let header = le32(data, 0x14).ok_or("it is too short")? as usize;
    let taken = u64::from(le32(data, 0x20).unwrap_or(0));
    let expected = header.saturating_add(0x10);
    let tag = if data.get(expected..expected.saturating_add(4)) == Some(b"JPEG".as_slice()) {
        expected
    } else {
        // Another layout: the first JPEG tag near the start.
        let head = &data[..data.len().min(0x2000)];
        head.windows(4).position(|w| w == b"JPEG").ok_or("it has no JPEG block")?
    };
    let length = le32(data, tag + 8).ok_or("its JPEG block is cut short")? as usize;
    let start = tag + 12;
    let jpeg = start
        .checked_add(length)
        .and_then(|end| data.get(start..end))
        .ok_or("its picture runs past the end of the file")?;
    if length < 4 || jpeg[..2] != [0xff, 0xd8] || jpeg[length - 2..] != [0xff, 0xd9] {
        return Err("its picture is not a whole JPEG");
    }
    Ok(Photo { taken, jpeg })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LocalTime {
    year: u16,
    month: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
}

impl LocalTime {
    fn file_stamp(&self) -> String {
        format!(
            "{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }

    fn clock(&self) -> String {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }
}

/// Seconds since 1970 as this PC's local date and time.
fn local_time(unix_seconds: u64) -> Option<LocalTime> {
    let file_time = unix_seconds.checked_add(11_644_473_600)?.checked_mul(10_000_000)?;
    let mut utc = SystemTimeParts::default();
    let mut local = SystemTimeParts::default();
    // SAFETY: valid pointers to our own values; a FILETIME is 64 bits, low half first.
    let ok = unsafe {
        FileTimeToSystemTime(&file_time, &mut utc) != 0
            && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) != 0
    };
    ok.then_some(LocalTime {
        year: local.year,
        month: local.month,
        day: local.day,
        hour: local.hour,
        minute: local.minute,
        second: local.second,
    })
}

/// The name a photo gets in the pictures folder: when it was taken, then
/// its number in the game, so the folder sorts by date.
fn picture_name(taken: u64, id: u64) -> String {
    match local_time(taken).filter(|_| taken != 0) {
        Some(time) => format!("{}_{id}.jpg", time.file_stamp()),
        None => format!("photo_{id}.jpg"),
    }
}

/// Where larp keeps what titles write: `LARP_DATA_DIR` (larp's launcher sets
/// it), `data` beside larp's `mods` folder, and larp's own default.
fn data_folders(own: &Path) -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = Vec::new();
    let mut add = |folder: PathBuf| {
        if !folders.iter().any(|f| f.as_os_str().eq_ignore_ascii_case(folder.as_os_str())) {
            folders.push(folder);
        }
    };
    if let Some(dir) = std::env::var_os("LARP_DATA_DIR").filter(|v| !v.is_empty()) {
        add(PathBuf::from(dir));
    }
    if let Some(root) = own.parent() {
        add(root.join("data"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        add(PathBuf::from(local).join("larp").join("data"));
    }
    folders
}

/// Every `<data>\<title>\storage` folder there is now.
fn storage_folders(data: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for folder in data {
        let Ok(entries) = fs::read_dir(folder) else { continue };
        for entry in entries.flatten() {
            let storage = entry.path().join("storage");
            if storage.is_dir() {
                found.push(storage);
            }
        }
    }
    found
}

struct Vault {
    folder: PathBuf,
    /// Names in the saved list.
    saved: HashSet<String>,
    /// With `NewOnly`: photos taken before this (seconds since 1970) are
    /// not copied.
    since: Option<u64>,
    /// How many photos that kept out.
    left_alone: usize,
    /// A photo was left for a later look (still being written, or not saved).
    later: bool,
}

impl Vault {
    /// Makes the folder and reads its saved list.
    fn open(folder: &Path) -> std::io::Result<Vault> {
        fs::create_dir_all(folder)?;
        let saved = fs::read_to_string(folder.join(SAVED_LIST))
            .map(|text| {
                text.lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty() && !l.starts_with(';'))
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        Ok(Vault { folder: folder.to_path_buf(), saved, since: None, left_alone: 0, later: false })
    }

    fn remember(&mut self, name: &str) -> std::io::Result<()> {
        let path = self.folder.join(SAVED_LIST);
        let new = !path.exists();
        let mut file = fs::OpenOptions::new().create(true).append(true).open(path)?;
        if new {
            writeln!(
                file,
                "; MorePics: the photos already copied into this folder. A picture you delete here is not copied again while it is in this list."
            )?;
        }
        writeln!(file, "{name}")?;
        self.saved.insert(name.to_owned());
        Ok(())
    }

    /// Copies a picture in under `name`, into the folder `sub` inside the
    /// pictures folder if one is given. False: it was already here (in the
    /// list, or a file of that name exists there), nothing written.
    fn save(&mut self, sub: Option<&str>, name: &str, jpeg: &[u8], taken: u64) -> std::io::Result<bool> {
        if self.saved.contains(name) {
            return Ok(false);
        }
        let folder = sub.map_or_else(|| self.folder.clone(), |sub| self.folder.join(sub));
        let target = folder.join(name);
        if target.exists() {
            self.remember(name)?;
            return Ok(false);
        }
        // Written under another name first, so a half-written picture never
        // shows under its real one.
        let part = folder.join(format!("{name}.part"));
        let written = (|| {
            fs::create_dir_all(&folder)?;
            let mut file = fs::File::create(&part)?;
            file.write_all(jpeg)?;
            if taken != 0 {
                let _ = file.set_modified(UNIX_EPOCH + Duration::from_secs(taken));
            }
            file.sync_all()?;
            drop(file);
            fs::rename(&part, &target)
        })();
        if let Err(error) = written {
            let _ = fs::remove_file(&part);
            return Err(error);
        }
        self.remember(name)?;
        Ok(true)
    }
}

/// The picture shape the camera was set to at a moment (seconds since 1970),
/// as width:height; None = leave the picture as the game made it.
pub type ShapeAt = fn(u64) -> Option<(u32, u32)>;

/// The largest centred part of the picture with the shape `w`:`h`, as a new
/// JPEG. None when the picture already has that shape or cannot be read.
pub fn crop_jpeg(jpeg: &[u8], w: u32, h: u32) -> Option<Vec<u8>> {
    if w == 0 || h == 0 {
        return None;
    }
    let mut decoder = jpeg_decoder::Decoder::new(jpeg);
    let pixels = decoder.decode().ok()?;
    let info = decoder.info()?;
    let (width, height) = (u32::from(info.width), u32::from(info.height));
    let channels = match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => 3,
        jpeg_decoder::PixelFormat::L8 => 1,
        _ => return None,
    };
    let (cw, ch) = if u64::from(width) * u64::from(h) > u64::from(height) * u64::from(w) {
        ((u64::from(height) * u64::from(w) / u64::from(h)) as u32, height)
    } else {
        (width, (u64::from(width) * u64::from(h) / u64::from(w)) as u32)
    };
    if cw == 0 || ch == 0 || (width - cw < 2 && height - ch < 2) {
        return None;
    }
    let (x0, y0) = ((width - cw) / 2, (height - ch) / 2);
    let mut part = Vec::with_capacity((cw * ch) as usize * channels);
    for y in y0..y0 + ch {
        let row = (y * width + x0) as usize * channels;
        part.extend_from_slice(pixels.get(row..row + cw as usize * channels)?);
    }
    let mut out = Vec::new();
    let color = if channels == 3 { jpeg_encoder::ColorType::Rgb } else { jpeg_encoder::ColorType::Luma };
    jpeg_encoder::Encoder::new(&mut out, 95).encode(&part, cw as u16, ch as u16, color).ok()?;
    Some(out)
}

/// What a photo file was the last time it was dealt with: its length and
/// change time. A file that is the same is not read again.
type Seen = HashMap<PathBuf, (u64, Option<SystemTime>)>;

/// One look over a storage folder. Returns how many pictures were copied.
fn look(storage: &Path, options: &Options, vault: &mut Vault, seen: &mut Seen, log: &mut Log, shape_at: ShapeAt) -> usize {
    let Ok(entries) = fs::read_dir(storage) else { return 0 };
    let mut copied = 0;
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some((flags, id)) = file_name.to_str().and_then(parse_name) else { continue };
        if !is_full_picture(flags) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let path = entry.path();
        let state = (meta.len(), meta.modified().ok());
        if seen.get(&path) == Some(&state) {
            continue;
        }
        // The game may still be writing it: left for the next look.
        let settled = state
            .1
            .and_then(|changed| changed.elapsed().ok())
            .is_none_or(|age| age >= Duration::from_millis(1500));
        if !settled {
            vault.later = true;
            continue;
        }
        let Ok(data) = fs::read(&path) else { continue };
        let shown = path.display();
        match parse_photo(&data) {
            Ok(photo) => {
                // When it was taken: the file's own word, else when the file was written.
                let taken = if photo.taken != 0 {
                    photo.taken
                } else {
                    state.1.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
                };
                if vault.since.is_some_and(|since| taken < since) {
                    vault.left_alone += 1;
                    seen.insert(path, state);
                    continue;
                }
                let name = picture_name(photo.taken, id);
                let sub = options.subfolder(flags);
                // Cut to the shape the camera was set to when it was taken.
                let shape = shape_at(taken);
                let cropped = shape.and_then(|(w, h)| crop_jpeg(photo.jpeg, w, h));
                let jpeg = cropped.as_deref().unwrap_or(photo.jpeg);
                if let (Some((w, h)), Some(_)) = (shape, &cropped) {
                    log.line(&format!("{name}: cut to {w}:{h}"));
                }
                match vault.save(sub, &name, jpeg, photo.taken) {
                    Ok(true) => {
                        copied += 1;
                        let character = match flags & 0xf {
                            n @ (1 | 2) => format!("character {n}"),
                            _ => "another character".to_owned(),
                        };
                        let place = sub.map_or_else(String::new, |sub| format!(" into {sub}"));
                        log.line(&format!(
                            "saved {name}{place} ({} KB, {character}) from {shown}",
                            jpeg.len().div_ceil(1024)
                        ));
                        seen.insert(path, state);
                    }
                    Ok(false) => {
                        seen.insert(path, state);
                    }
                    // Tried again at the next look (a full disk, a folder that went away).
                    Err(error) => {
                        vault.later = true;
                        log.line_once(&format!("could not save {name} into {}: {error}", vault.folder.display()));
                    }
                }
            }
            Err(why) => {
                log.line(&format!("skipped {shown}: {why}"));
                seen.insert(path, state);
            }
        }
    }
    copied
}

/// The folder asked for, else `Pictures\GTA6Pics` in the user's own folder.
fn open_vault(asked: &Path, log: &mut Log) -> Option<Vault> {
    match Vault::open(asked) {
        Ok(vault) => return Some(vault),
        Err(error) => log.line_once(&format!("cannot use the folder {}: {error}", asked.display())),
    }
    let fallback = PathBuf::from(std::env::var_os("USERPROFILE")?).join("Pictures").join(FALLBACK_NAME);
    match Vault::open(&fallback) {
        Ok(vault) => {
            log.line_once(&format!("using {} instead", fallback.display()));
            Some(vault)
        }
        Err(error) => {
            log.line_once(&format!("cannot use the folder {} either: {error}", fallback.display()));
            None
        }
    }
}

/// With `NewOnly` on: when it was first seen switched on, kept in a file
/// beside the DLL so it holds over game starts (made now if there is none).
/// With it off: none, and the file goes, so switching it on again later
/// starts from that later moment.
fn new_only_since(own: &Path, on: bool, log: &mut Log) -> Option<u64> {
    let path = own.join(NEW_ONLY_FILE);
    if !on {
        let _ = fs::remove_file(&path);
        return None;
    }
    let kept = fs::read_to_string(&path)
        .ok()
        .and_then(|text| text.split_whitespace().next().and_then(|first| first.parse::<u64>().ok()));
    let since = kept.unwrap_or_else(|| {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let shown = local_time(now).map_or_else(String::new, |t| t.clock());
        let text = format!("{now}\r\nMorePics: NewOnly was switched on at {shown}. Photos taken before that are not copied.\r\n");
        if let Err(error) = fs::write(&path, text) {
            log.line(&format!("could not write {}: {error}", path.display()));
        }
        now
    });
    let shown = local_time(since).map_or_else(|| since.to_string(), |t| t.clock());
    log.line(&format!("NewOnly: only photos taken after {shown} are copied"));
    Some(since)
}

/// The [photos] section for these options (the defaults' text and notes, with
/// these values): how MorePics' own settings are taken over.
pub fn section_text(options: &Options) -> String {
    let on = |b: bool| if b { "1" } else { "0" };
    let values = [
        ("enabled", on(options.enabled).to_owned()),
        ("folder", options.folder.clone()),
        ("by_character", on(options.by_character).to_owned()),
        ("character_1", options.characters[1].clone()),
        ("character_2", options.characters[2].clone()),
        ("character_other", options.characters[0].clone()),
        ("new_only", on(options.new_only).to_owned()),
    ];
    DEFAULT_SECTION
        .lines()
        .map(|line| {
            let key = line.split('=').next().unwrap_or("").trim();
            match values.iter().find(|(k, _)| !line.starts_with(';') && *k == key) {
                Some((k, v)) => format!("{k} = {v}"),
                None => line.to_owned(),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

/// The photo copier: runs for as long as the game does. `options` come from the
/// [photos] section of EnhancedCam.ini; `own` is the folder of the DLL.
pub fn run(own: PathBuf, options: Options, shape_at: ShapeAt) {
    // Switched off: nothing is written, not even the log.
    if !options.enabled {
        return;
    }
    let mut log = Log::open(&own.join(LOG_FILE));
    log.line(&format!("EnhancedCam {} photos started", env!("CARGO_PKG_VERSION")));
    let folder = PathBuf::from(expand_variables(&options.folder, &|name| std::env::var(name).ok()));
    // A folder given without a drive is taken from beside the DLL, not from
    // wherever the game happened to be started.
    let folder = if folder.is_relative() { own.join(folder) } else { folder };
    log.line(&format!(
        "photos are copied to {}{}",
        folder.display(),
        if options.by_character { ", each character's into a folder of their own" } else { "" }
    ));

    let since = new_only_since(&own, options.new_only, &mut log);
    let mut said_left_alone = false;

    let data = data_folders(&own);
    let mut vault: Option<Vault> = None;
    let mut seen = Seen::new();
    let mut watched: Vec<PathBuf> = Vec::new();
    let mut changes = Changes::default();
    loop {
        let storages = storage_folders(&data);
        if storages != watched {
            for storage in storages.iter().filter(|s| !watched.contains(s)) {
                log.line(&format!("watching {}", storage.display()));
            }
            watched = storages;
            changes = Changes::on(&watched);
        }
        if !watched.is_empty() {
            if vault.is_none() {
                vault = open_vault(&folder, &mut log);
            }
            if let Some(vault) = &mut vault {
                vault.since = since;
                vault.later = false;
                for storage in &watched {
                    look(storage, &options, vault, &mut seen, &mut log, shape_at);
                }
                if vault.left_alone > 0 && !said_left_alone {
                    said_left_alone = true;
                    log.line(&format!(
                        "NewOnly: {} photos taken before it was switched on were left alone",
                        vault.left_alone
                    ));
                }
            }
        }
        // Wait for the game to write in its photo folders (a photo, or anything
        // else there), then give the file a moment to be complete. A photo left
        // for later is looked at again soon; with no folders yet, or nothing
        // happening, the folders themselves are looked for again now and then.
        let later = vault.as_ref().is_some_and(|v| v.later);
        if changes.wait(if later { SETTLE } else { RESCAN }) {
            std::thread::sleep(SETTLE);
        }
    }
}

/// How long a freshly written photo is left alone, and how often the game's
/// folders are looked for again when nothing happens in them.
const SETTLE: Duration = Duration::from_millis(1600);
const RESCAN: Duration = Duration::from_secs(30);

/// Windows' change notifications on the game's photo folders.
#[derive(Default)]
struct Changes {
    handles: Vec<*mut c_void>,
}

impl Changes {
    fn on(folders: &[PathBuf]) -> Changes {
        use std::os::windows::ffi::OsStrExt;
        // File names, sizes and write times.
        const WHAT: u32 = 0x1 | 0x8 | 0x10;
        let handles = folders
            .iter()
            .filter_map(|f| {
                let wide: Vec<u16> = f.as_os_str().encode_wide().chain([0]).collect();
                // SAFETY: a 0-ended path; the handle is closed in drop.
                let h = unsafe { FindFirstChangeNotificationW(wide.as_ptr(), 0, WHAT) };
                (!h.is_null() && h as isize != -1).then_some(h)
            })
            .collect();
        Changes { handles }
    }

    /// True when a folder changed within `most`.
    fn wait(&self, most: Duration) -> bool {
        if self.handles.is_empty() {
            std::thread::sleep(most.min(Duration::from_secs(5)));
            return false;
        }
        let ms = u32::try_from(most.as_millis()).unwrap_or(u32::MAX);
        // SAFETY: open notification handles (up to 64: the game has a few folders).
        let r = unsafe { WaitForMultipleObjects(self.handles.len().min(64) as u32, self.handles.as_ptr(), 0, ms) };
        match self.handles.get(r as usize) {
            Some(&h) => {
                // SAFETY: an open notification handle, armed again for the next change.
                unsafe { FindNextChangeNotification(h) };
                true
            }
            None => false,
        }
    }
}

impl Drop for Changes {
    fn drop(&mut self) {
        for &h in &self.handles {
            // SAFETY: handles from FindFirstChangeNotificationW, closed once.
            unsafe { FindCloseChangeNotification(h) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photos_are_cut_to_the_shape() {
        // A 96 x 54 picture, left half red, right half blue.
        let (w, h) = (96u16, 54u16);
        let mut pixels = Vec::new();
        for _y in 0..h {
            for x in 0..w {
                pixels.extend_from_slice(if x < w / 2 { &[200, 20, 20] } else { &[20, 20, 200] });
            }
        }
        let mut jpeg = Vec::new();
        jpeg_encoder::Encoder::new(&mut jpeg, 95).encode(&pixels, w, h, jpeg_encoder::ColorType::Rgb).unwrap();
        let size = |j: &[u8]| {
            let mut d = jpeg_decoder::Decoder::new(j);
            d.decode().unwrap();
            let i = d.info().unwrap();
            (i.width, i.height)
        };
        assert_eq!(size(&crop_jpeg(&jpeg, 1, 1).unwrap()), (54, 54));
        assert_eq!(size(&crop_jpeg(&jpeg, 9, 16).unwrap()), (30, 54));
        assert_eq!(size(&crop_jpeg(&jpeg, 32, 9).unwrap()), (96, 27));
        assert!(crop_jpeg(&jpeg, 16, 9).is_none(), "already 16:9");
    }

    #[test]
    fn morepics_settings_carry_over() {
        let old = "folder = D:\\Pics\nby_character = 1\ncharacter_1 = J\nNewOnly = 1\ncheck_seconds = 5\n";
        let mut options = parse_options(old);
        options.enabled = true;
        let text = section_text(&options);
        assert_eq!(parse_options(&text), options);
        assert!(text.starts_with("[photos]") && text.contains("folder = D:\\Pics"));
    }

    /// A photo file laid out as the game's: header of `header` bytes, four
    /// numbers, the tag, room, length, the picture, then filler.
    fn photo_file(header: usize, taken: u32, jpeg: &[u8]) -> Vec<u8> {
        let mut data = vec![0u8; header];
        data[..4].copy_from_slice(b"ASAV");
        data[0x14..0x18].copy_from_slice(&(header as u32).to_le_bytes());
        data[0x20..0x24].copy_from_slice(&taken.to_le_bytes());
        data.extend_from_slice(&[0u8; 16]);
        data.extend_from_slice(b"JPEG");
        data.extend_from_slice(&(jpeg.len() as u32 + 64).to_le_bytes());
        data.extend_from_slice(&(jpeg.len() as u32).to_le_bytes());
        data.extend_from_slice(jpeg);
        data.extend_from_slice(&[0u8; 64]);
        data.extend_from_slice(b"JSON");
        data
    }

    const JPEG: &[u8] = &[0xff, 0xd8, 1, 2, 3, 4, 0xff, 0xd9];

    #[test]
    fn the_picture_and_its_time_are_found() {
        let data = photo_file(0x170, 1_796_724_579, JPEG);
        assert_eq!(parse_photo(&data), Ok(Photo { taken: 1_796_724_579, jpeg: JPEG }));
    }

    #[test]
    fn a_header_of_another_size_is_followed() {
        let data = photo_file(0x200, 5, JPEG);
        assert_eq!(parse_photo(&data).map(|p| p.jpeg), Ok(JPEG));
    }

    #[test]
    fn a_tag_elsewhere_near_the_start_is_found() {
        let mut data = photo_file(0x170, 5, JPEG);
        // The header size is wrong: the tag is searched for.
        data[0x14..0x18].copy_from_slice(&0x40u32.to_le_bytes());
        assert_eq!(parse_photo(&data).map(|p| p.jpeg), Ok(JPEG));
    }

    #[test]
    fn a_file_cut_short_or_not_a_photo_is_refused() {
        let data = photo_file(0x170, 5, JPEG);
        assert!(parse_photo(&data[..0x18c + 4]).is_err(), "cut inside the picture");
        assert!(parse_photo(&data[..0x100]).is_err(), "cut inside the header");
        assert!(parse_photo(b"").is_err());
        assert!(parse_photo(b"NOPE and more bytes than a header needs......").is_err());
        let half = photo_file(0x170, 5, &[0xff, 0xd8, 1, 2, 3, 4, 0, 0]);
        assert_eq!(parse_photo(&half), Err("its picture is not a whole JPEG"));
    }

    #[test]
    fn only_full_pictures_of_well_formed_names_are_taken() {
        assert_eq!(parse_name("GA411_1126766588"), Some((0x411, 1_126_766_588)));
        assert_eq!(parse_name("GA811_1126766588"), Some((0x811, 1_126_766_588)));
        assert!(is_full_picture(0x411) && is_full_picture(0x412) && !is_full_picture(0x811));
        for bad in ["settings", "GA411", "GA411_", "GA4_1", "GA411_12x", "XA411_1", "GAzzz_1"] {
            assert_eq!(parse_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn options_are_read_and_bad_ones_keep_the_default() {
        assert_eq!(parse_options(DEFAULT_SECTION), Options::default());
        let read = parse_options("; note\n\u{feff}Folder = \"D:\\My Shots\" \ncheck_seconds=500\nother = 1\n");
        assert_eq!(read, Options { folder: r"D:\My Shots".to_owned(), ..Options::default() });
        assert_eq!(parse_options("folder =\nby_character = maybe"), Options::default());
        assert_eq!(Options::default().folder, r"%USERPROFILE%\Pictures\GTA6Pics");
    }

    #[test]
    fn photos_go_by_character_only_when_asked() {
        let off = Options::default();
        assert_eq!((off.subfolder(0x411), off.subfolder(0x412)), (None, None));
        let on = parse_options("by_character = On\ncharacter_1 = Jason: the <first>. \ncharacter_2 =  \ncharacter_other = ..\n");
        assert_eq!(on.subfolder(0x411), Some("Jason the first"), "what a name cannot hold is dropped");
        assert_eq!(on.subfolder(0x412), Some("Lucia"), "an empty name keeps the default");
        assert_eq!(on.subfolder(0x410), Some("Other"), "a name of dots only keeps the default");
        assert_eq!(on.subfolder(0x41f), Some("Other"));
        assert!(!parse_options("by_character = 1\nby_character = 0").by_character);
    }

    #[test]
    fn variables_in_the_folder_are_replaced() {
        let lookup = |name: &str| (name == "HOME").then(|| r"C:\Users\me".to_owned());
        assert_eq!(expand_variables(r"%HOME%\Pictures", &lookup), r"C:\Users\me\Pictures");
        assert_eq!(expand_variables(r"%NOPE%\a", &lookup), r"%NOPE%\a");
        assert_eq!(expand_variables(r"C:\100%\a", &lookup), r"C:\100%\a");
        assert_eq!(expand_variables(r"C:\plain", &lookup), r"C:\plain");
    }

    #[test]
    fn a_picture_is_named_by_its_date_then_its_number() {
        let name = picture_name(1_796_724_579, 42);
        assert!(name.starts_with("2026-12-0") && name.ends_with("_42.jpg"), "{name}");
        assert_eq!(name.len(), "2026-12-08_02-09-39_42.jpg".len(), "{name}");
        assert_eq!(picture_name(0, 42), "photo_42.jpg");
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("morepics-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn old(path: &Path) {
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(60)).unwrap();
    }

    #[test]
    fn a_look_copies_each_photo_once_and_not_again_after_it_is_deleted() {
        let dir = scratch("look");
        let (storage, out) = (dir.join("storage"), dir.join("out").join("deeper"));
        fs::create_dir_all(&storage).unwrap();
        for (name, taken) in [("GA411_7", 1_796_724_579u32), ("GA811_7", 1_796_724_579), ("GA412_9", 1_796_720_000)] {
            fs::write(storage.join(name), photo_file(0x170, taken, JPEG)).unwrap();
            old(&storage.join(name));
        }
        fs::write(storage.join("GA411_8"), b"ASAV but cut").unwrap();
        old(&storage.join("GA411_8"));
        // Just written: left for a later look.
        fs::write(storage.join("GA411_10"), photo_file(0x170, 1_796_724_600, JPEG)).unwrap();

        let mut log = Log::open(&dir.join("log.txt"));
        let mut vault = Vault::open(&out).unwrap();
        let mut seen = Seen::new();
        let flat = Options::default();
        assert_eq!(look(&storage, &flat, &mut vault, &mut seen, &mut log, |_| None), 2);
        let pictures = |out: &Path| {
            let mut names: Vec<String> = fs::read_dir(out)
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.ends_with(".jpg"))
                .collect();
            names.sort();
            names
        };
        let first = pictures(&out);
        assert_eq!(first.len(), 2, "{first:?}");
        assert!(first[0].ends_with("_9.jpg") && first[1].ends_with("_7.jpg"), "{first:?}");
        assert_eq!(fs::read(out.join(&first[1])).unwrap(), JPEG);
        assert_eq!(look(&storage, &flat, &mut vault, &mut seen, &mut log, |_| None), 0, "nothing new");

        // Deleted by the user: stays deleted, also for a mod started anew.
        fs::remove_file(out.join(&first[1])).unwrap();
        let mut vault = Vault::open(&out).unwrap();
        assert_eq!(look(&storage, &flat, &mut vault, &mut Seen::new(), &mut log, |_| None), 0);
        assert_eq!(pictures(&out).len(), 1);

        // The photo written last has settled by now.
        old(&storage.join("GA411_10"));
        assert_eq!(look(&storage, &flat, &mut vault, &mut seen, &mut log, |_| None), 1);
        assert_eq!(pictures(&out).len(), 2);
        // The game drops a photo: its picture stays.
        fs::remove_file(storage.join("GA412_9")).unwrap();
        assert_eq!(look(&storage, &flat, &mut vault, &mut seen, &mut log, |_| None), 0);
        assert_eq!(pictures(&out).len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn with_by_character_each_photo_goes_into_its_characters_folder() {
        let dir = scratch("characters");
        let (storage, out) = (dir.join("storage"), dir.join("out"));
        fs::create_dir_all(&storage).unwrap();
        for name in ["GA411_7", "GA412_9", "GA410_3"] {
            fs::write(storage.join(name), photo_file(0x170, 1_796_724_579, JPEG)).unwrap();
            old(&storage.join(name));
        }
        let options = parse_options("by_character = 1\ncharacter_1 = One\ncharacter_2 = Two");
        let mut log = Log::open(&dir.join("log.txt"));
        let mut vault = Vault::open(&out).unwrap();
        assert_eq!(look(&storage, &options, &mut vault, &mut Seen::new(), &mut log, |_| None), 3);
        let inside = |sub: &str| -> Vec<String> {
            fs::read_dir(out.join(sub)).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()
        };
        for (sub, id) in [("One", "_7.jpg"), ("Two", "_9.jpg"), ("Other", "_3.jpg")] {
            let names = inside(sub);
            assert!(names.len() == 1 && names[0].ends_with(id), "{sub}: {names:?}");
        }
        // Switched off afterwards: what was copied is not copied again elsewhere.
        assert_eq!(look(&storage, &Options::default(), &mut vault, &mut Seen::new(), &mut log, |_| None), 0);
        assert!(fs::read_dir(&out).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().ends_with(".jpg")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_only_is_read_however_it_is_written() {
        for line in ["NewOnly = 1", "new_only=on", "NEWONLY = yes", "newonly = true"] {
            assert!(parse_options(line).new_only, "{line}");
        }
        assert!(!parse_options("NewOnly = 0").new_only);
        assert!(!Options::default().new_only);
        assert!(parse_options("By_Character = 1").by_character, "the other names too");
    }

    #[test]
    fn with_new_only_photos_taken_before_it_was_switched_on_are_left_alone() {
        let dir = scratch("newonly");
        let (storage, out) = (dir.join("storage"), dir.join("out"));
        fs::create_dir_all(&storage).unwrap();
        for (name, taken) in [("GA411_1", 1_796_720_000u32), ("GA411_2", 1_796_724_000), ("GA411_3", 1_796_728_000)] {
            fs::write(storage.join(name), photo_file(0x170, taken, JPEG)).unwrap();
            old(&storage.join(name));
        }
        let names = |out: &Path| {
            let mut names: Vec<String> = fs::read_dir(out)
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.ends_with(".jpg"))
                .collect();
            names.sort();
            names
        };
        let options = Options::default();
        let mut log = Log::open(&dir.join("log.txt"));
        let mut vault = Vault::open(&out).unwrap();
        vault.since = Some(1_796_724_000);
        assert_eq!(look(&storage, &options, &mut vault, &mut Seen::new(), &mut log, |_| None), 2, "taken at that moment or later");
        assert_eq!(vault.left_alone, 1);
        let copied = names(&out);
        assert!(copied.len() == 2 && copied[0].ends_with("_2.jpg") && copied[1].ends_with("_3.jpg"), "{copied:?}");
        // Switched off again: the older photo is copied too.
        vault.since = None;
        assert_eq!(look(&storage, &options, &mut vault, &mut Seen::new(), &mut log, |_| None), 1);
        assert!(names(&out)[0].ends_with("_1.jpg"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_moment_new_only_was_switched_on_is_kept_and_dropped_when_it_is_off() {
        let dir = scratch("since");
        let mut log = Log::open(&dir.join("log.txt"));
        assert_eq!(new_only_since(&dir, false, &mut log), None);
        let first = new_only_since(&dir, true, &mut log).unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        assert!(first <= now && now - first < 5);
        fs::write(dir.join(NEW_ONLY_FILE), "1000\r\nnote\r\n").unwrap();
        assert_eq!(new_only_since(&dir, true, &mut log), Some(1000), "kept over starts");
        assert_eq!(new_only_since(&dir, false, &mut log), None);
        assert!(!dir.join(NEW_ONLY_FILE).exists(), "switched off: forgotten");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn storage_folders_of_every_title_are_found() {
        let dir = scratch("data");
        fs::create_dir_all(dir.join("7952987A").join("storage")).unwrap();
        fs::create_dir_all(dir.join("0000AAAA").join("saves")).unwrap();
        fs::write(dir.join("stalls.log"), b"").unwrap();
        let found = storage_folders(&[dir.clone(), dir.join("missing")]);
        assert_eq!(found, vec![dir.join("7952987A").join("storage")]);
        let _ = fs::remove_dir_all(&dir);
    }
}
