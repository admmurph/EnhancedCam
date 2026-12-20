# EnhancedCam

A [Vodka](https://github.com/skuza-oss/vodka) mod for GTA VI (Xbox build 1.0.2.1) that improves the phone camera:

- **More zoom**: from 0.5x (ultra-wide, with an optional fisheye look) up to 100x, in steps you choose, or held for a smooth zoom.
- **Picture shapes**: Square switches between 1:1 (the game's own), 16:9, 9:16 and a shape of your own (e.g. 21:9). The frame, corner marks, grid and blur follow at once, and the button hints show **ASPECT RATIO (W:H)**.
- **Zoom sound** that matches the mod's steps (or muted).
- **Look speed** that slows down as you zoom in, so aiming stays steady at long zooms.
- Optional: **full-size photos** (your display's resolution instead of 960 x 536).
- Optional: **photo copies**: every photo you take is also saved as a normal `.jpg` in a folder of your choice, so photos are not lost when the game's 32-photo gallery is full.

Everything is in one DLL; it needs nothing else. The two optional features, the only ones that write anything to disk (besides the mod's own ini and log), are **off by default**.

## Install

1. Download `EnhancedCam-<version>.zip` from [Releases](../../releases).
2. Put `EnhancedCam.dll` and `EnhancedCam.ini` in Vodka's `mods` folder.
3. Start the game and open the phone camera.

`EnhancedCam.log` next to the DLL says what the mod did. If `EnhancedCam.ini` is missing, the mod writes one with the defaults.

## Controls (in the phone camera)

| Pad | Keyboard | What |
|---|---|---|
| D-pad up / down | the game's zoom keys | zoom in / out through the steps (hold with `smooth_zoom = 1`) |
| Square | the key the hints show (usually Space) | next picture shape |

## Settings

`EnhancedCam.ini`, next to the DLL. Save it while the game runs and the change applies within a second, except where it says *read when the game starts*. Every option is explained in the file itself.

### `[EnhancedCam]`

| Option | Default | What |
|---|---|---|
| `enabled` | `1` | `0` turns the whole mod off |
| `smooth_zoom` | `0` | `0` = each press moves one step; `1` = hold to zoom smoothly (a tap moves 0.1x) |
| `hold_speed`, `hold_ramp` | `1.5`, `1.5` | with smooth zoom: how fast holding zooms, and how much faster each second |
| `glide_time` | `0.3` | seconds a zoom change takes to glide in (`0` = snap) |
| `look_sensitivity` | `1` | how much looking around slows with the zoom (`0` = the game's own speed) |
| `fisheye` | `0.6` | fisheye bulge below 1x, fully at 0.5x (`0` = plain ultra-wide, up to `3`) |
| `start_zoom` | `1` | the zoom the camera opens at |
| `zoom_sound` | `2` | `2` = one zoom sound per step the mod takes, never two at once; `1` = muted; `0` = the game's own (it follows the game's 5 steps, so it sounds at odd times) |
| `full_resolution_photos` | `0` | `1` = photos at your display's size (bigger files in the game's save data). *Read when the game starts.* |

### `[steps]`

The zoom steps, `1` = on, `0` = off. On by default: 0.5x, 1x, 2x, 3x, 4x, 5x, 10x. Off by default: 25x, 50x, 75x, 100x. Add your own, e.g. `7 = 1` or `0.7 = 1` (0.25x to 100x).

### `[aspect]`

| Option | Default | What |
|---|---|---|
| `1:1`, `16:9`, `9:16` | `1` | the shapes Square switches between |
| `custom` | `0` | your own shape, added after the others: `width:height`, e.g. `custom = 21:9` or `custom = 32:9` (both numbers 1 to 100); `0` = none |
| `remember_shape` | `1` | `1` = the camera opens on the shape it was closed on; `0` = back to 1:1 |
| `blur` | `1` | the game's blur outside the frame for every shape; `0` = a white tint instead (`frame_tint`, percent) |
| `focus_brackets` | `1` | the corner marks in the middle: `1` = the game's, `0` = off, `2` = turned to the shape |
| `crop_photos` | `1` | photo copies (see `[photos]`) are cut to the shape; the game's own gallery keeps 16:9 |

With only one shape switched on, Square does nothing and there is no ASPECT RATIO hint.

### `[photos]`

Off by default. *Read when the game starts.*

| Option | Default | What |
|---|---|---|
| `enabled` | `0` | `1` = copy every photo you take out as a `.jpg` |
| `folder` | `%USERPROFILE%\Pictures\GTA6Pics` | where the copies go (made if missing) |
| `by_character` | `0` | `1` = a folder per character, named by `character_1`, `character_2`, `character_other` |
| `new_only` | `0` | `1` = only photos taken from now on; `0` = also those the game already holds |

The mod only reads the game's photo files; it never changes them. It waits for the game to write a photo rather than checking all the time. What it copied is in `EnhancedCam-photos.log`.

## Notes

- Made for the Xbox build 1.0.2.1 under Vodka. On another build the mod checks the game's code first and leaves anything it does not recognise alone (the log says so).
- The ASPECT RATIO hint sits below GALLERY: the game orders the hints by button.
- On a keyboard the game's own hint keys can show the wrong key for some rows after the first opening; this happens without the mod too.

## Building

```
cargo build --release
```

`target\release\EnhancedCam.dll`. `--features research` adds the development tools (a local pipe for reading the game's memory, used with `probe = 1`); release builds leave them out. `install.ps1` tests, builds and copies it into `..\..\Vodka\mods` (for a checkout at `<Leonida>\tools\EnhancedCam`).
