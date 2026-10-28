# Lumen Gallery

A native Windows gallery and video viewer written in Rust. No WebView, no embedded browser, no Electron.

![Lumen Gallery grid](assets/screenshot-grid.png)

## What it does

- **One library for everything.** JPG, JPEG, PNG, APNG, WebP, GIF, SVG, BMP, TIFF, ICO, TGA, PNM, QOI, DDS, HDR, EXR, AVIF, HEIC and HEIF. Video: MP4, M4V, MOV, MKV, WebM, AVI, WMV, FLV, MPG, MPEG, TS, M2TS, OGV, 3GP, ASF, VOB and more through FFmpeg.
- **Fast thumbnail grid** with background decoding, search, name/date/type/size sorting, optional recursive folders, and native folder picking or drag-and-drop.
- **Image viewer** with fit-to-window, wheel zoom, drag-to-pan, EXIF orientation, transparency checkerboard, and animated GIF playback.
- **Full-resolution large-image detail:** images larger than the preview cache are decoded into 2048 px tiles in the background and swapped in as you zoom, so very large or very tall images stay sharp.
- **Continuous vertical navigation:** toggle with `V` or the **Vertical** pill to replace discrete page turns with a free-scrolling vertical strip. It keeps the current zoom and wraps infinitely in both directions, with no page snapping or hard item changes.
- **SVG viewer** rendering vector files at screen resolution, with system-font text.
- **Real video playback** with separate gallery navigation and video seeking.
- **Video transport controls:** play/pause, click/drag scrubber, ±10 s and ±30 s buttons, keyboard seeking, frame stepping, loop forever, and mute.
- **Remembers your last folder, sort, thumbnail size, mute and loop settings** in `%APPDATA%\LumenGallery\settings.json`.
- **Native UI** built with `egui`/`eframe` (winit + OpenGL) and native Windows audio through `cpal`.

![SVG viewer](assets/screenshot-svg.png)

![Video viewer](assets/screenshot-video.png)

## Requirements

- Windows 10 or 11
- Rust 1.85+ with the MSVC toolchain
- OpenGL 3.3 support (normal GPU drivers satisfy this)
- **FFmpeg** (`ffmpeg.exe` and `ffprobe.exe`) for video and exotic still formats

The release executable statically links the MSVC runtime, so it does **not** require the Visual C++ Redistributable on the target machine.

FFmpeg is intentionally not bundled. Put `ffmpeg.exe` and `ffprobe.exe` in one of these places:

1. Anywhere on `PATH`
2. Next to `lumen-gallery.exe`
3. In a `ffmpeg\` or `bin\` folder next to the executable
4. In a `tools\` folder beside the project

You can also point at specific binaries:

```powershell
$env:LUMEN_FFMPEG  = "C:\ffmpeg\bin\ffmpeg.exe"
$env:LUMEN_FFPROBE = "C:\ffmpeg\bin\ffprobe.exe"
```

Install FFmpeg on Windows with:

```powershell
winget install --id Gyan.FFmpeg -e
```

## Build and run

```powershell
cd C:\Users\Esteban\Downloads\rust-gallery
cargo build --release
.\target\release\lumen-gallery.exe
```

Open a folder or a single file directly:

```powershell
.\target\release\lumen-gallery.exe "D:\Photos"
.\target\release\lumen-gallery.exe "D:\Videos\clip.mp4"
```

For development:

```powershell
cargo run -- "D:\Photos"
```

A small demo library is included:

```powershell
cargo run -- demo
```

### Startup troubleshooting

If the app fails before showing a window, it now displays a native error dialog instead of exiting silently and appends diagnostics to:

```text
%LOCALAPPDATA%\LumenGallery\startup.log
```

The log also records a normal startup. On virtual machines and Remote Desktop sessions, make sure hardware OpenGL 3.3 is available; Microsoft's fallback OpenGL implementation is not sufficient. A machine with current GPU drivers works normally.

## Controls

### Gallery

| Key | Action |
|---|---|
| `←` / `→` | Previous / next item |
| `↑` / `↓` | Move one row |
| `Page Up` / `Page Down` | Move three rows |
| `Home` / `End` | First / last item |
| `Enter` or `Space` | Open selected item |
| `Ctrl+O` | Open folder |
| `Ctrl+F` | Focus search |
| `F11` | Toggle fullscreen |
| `F1` | Keyboard shortcuts |
| `Esc` | Clear search / leave fullscreen |

Double-click any card to open it.

### Viewer — navigation

These always change gallery items. They never seek video.

| Key | Action |
|---|---|
| `←` / `→` | Previous / next item |
| `Home` / `End` | First / last item |
| `Esc` | Back to gallery |

Up/down are reserved for image movement inside the viewer, not item navigation.

### Viewer — video

| Key | Action |
|---|---|
| `Space` or `K` | Play / pause |
| `J` / `L` | Seek −10 s / +10 s |
| `Shift+J` / `Shift+L` | Seek −60 s / +60 s |
| `,` / `.` | Previous / next frame (pauses first) |
| `M` | Mute / unmute |
| `R` | Toggle loop |
| Click the video | Play / pause |
| Drag the scrubber | Seek |

The same actions are available as on-screen buttons, so the app is fully usable with the mouse.

### Viewer — images

| Key | Action |
|---|---|
| Mouse wheel | Zoom (normal mode) / scroll (vertical mode) |
| Drag | Pan, or scroll pages in vertical mode |
| Double-click | Reset zoom |
| `+` / `-` | Zoom |
| `0` | Reset zoom |
| `↑` / `↓` | Pan when zoomed / scroll one wheel-notch in vertical mode |
| `Page Up` / `Page Down` | Pan or scroll a larger step |
| `V` or the **Vertical** pill | Toggle continuous vertical navigation |
| `P` or `Space` | Pause / resume an animated GIF |

Vertical mode is a navigation mode, not a zoom mode. It preserves the current zoom and lays the images into one continuous free-scrolling strip, wrapping from the last image back to the first (and the first back to the last). Scrolling is not snapped to page boundaries. Use the mouse wheel, drag, `↑`/`↓`, or `Page Up`/`Page Down` to move. `Ctrl+wheel` still zooms.

## How it is built

- `eframe` / `egui` with the OpenGL backend — native window and immediate-mode UI
- `image` — raster decoding, EXIF orientation, GIF animation
- Background detail loader — full-resolution decoding split into 2048 px GPU tiles
- `resvg` / `usvg` — SVG rendering with cached system fonts
- `ffmpeg` / `ffprobe` — video decode, video thumbnails, audio stream extraction
- `cpal` — native Windows audio output, with a streaming ring buffer so long videos do not get fully loaded into memory
- Custom `FramePipe` — FFmpeg raw RGBA frames on a background thread, timestamped and back-pressured
- `rfd` — native Windows folder dialog

Video audio is decoded to 48 kHz stereo f32 by FFmpeg, buffered in a small ring, and consumed by a real-time `cpal` callback. Muting silences the callback without pausing the media clock, so unmuting stays in sync. Seeking kills and restarts both the video and audio decoders at the new timestamp. Looping restarts both at zero.

## Known limitations

- Video decoding depends on the installed FFmpeg build and its codecs.
- Animated WebP is shown from its first frame; animated GIF is fully supported.
- Video is decoded on the CPU and scaled to at most 1280 px on its long edge for smooth playback.
- Full-resolution image detail is capped at 72 megapixels to keep memory use bounded; larger images are downscaled to that cap before tiling.
- Folder scanning is synchronous for very large directories; thumbnails decode in the background.
