use std::collections::{HashSet, VecDeque};
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use anyhow::{anyhow, bail, Context, Result};
use egui::ColorImage;
use image::{AnimationDecoder, DynamicImage, ImageDecoder};

use crate::media::{ffmpeg_path, hidden_command, probe_video, MediaKind, MediaMeta};
use crate::thumb_cache;

const MAX_ANIMATION_FRAMES: usize = 5000;
const MAX_ANIMATION_BYTES: usize = 2048 * 1024 * 1024;

#[derive(Clone)]
pub struct ThumbRequest {
    pub path: PathBuf,
    pub kind: MediaKind,
    pub generation: u64,
}

pub struct ThumbResult {
    pub path: PathBuf,
    pub generation: u64,
    pub image: Option<ColorImage>,
    pub meta: Option<MediaMeta>,
}

/// Shared job queue for thumbnail workers. Jobs are taken newest-first so the
/// tiles currently on screen load before ones the user has scrolled past.
struct ThumbQueue {
    jobs: Mutex<ThumbJobs>,
    ready: Condvar,
}

#[derive(Default)]
struct ThumbJobs {
    queue: VecDeque<ThumbRequest>,
    generation: u64,
    closed: bool,
}

pub struct ThumbLoader {
    shared: Arc<ThumbQueue>,
    results: Receiver<ThumbResult>,
    pending: HashSet<PathBuf>,
}

impl ThumbLoader {
    pub fn new(ctx: &egui::Context, workers: usize) -> Self {
        let (result_tx, results) = mpsc::channel();
        thumb_cache::spawn_prune();
        let shared = Arc::new(ThumbQueue {
            jobs: Mutex::new(ThumbJobs::default()),
            ready: Condvar::new(),
        });

        for index in 0..workers.max(1) {
            let shared = Arc::clone(&shared);
            let result_tx = result_tx.clone();
            let ctx = ctx.clone();
            thread::Builder::new()
                .name(format!("lumen-thumb-{index}"))
                .spawn(move || loop {
                    let request = {
                        let mut jobs = shared.jobs.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if jobs.closed {
                                return;
                            }
                            if let Some(request) = jobs.queue.pop_back() {
                                break request;
                            }
                            jobs = shared.ready.wait(jobs).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let result = make_thumbnail(&request);
                    if result_tx.send(result).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                })
                .ok();
        }

        Self {
            shared,
            results,
            pending: HashSet::new(),
        }
    }

    /// Default worker count: most of the machine's cores, since decoding is CPU-bound.
    pub fn default_workers() -> usize {
        thread::available_parallelism()
            .map(|n| n.get().saturating_sub(1))
            .unwrap_or(4)
            .clamp(2, 12)
    }

    pub fn request(&mut self, path: PathBuf, kind: MediaKind, generation: u64) {
        let mut jobs = self.shared.jobs.lock().unwrap_or_else(|e| e.into_inner());
        if jobs.generation != generation {
            // A new folder or filter: drop work that is no longer wanted.
            for stale in jobs.queue.drain(..) {
                self.pending.remove(&stale.path);
            }
            jobs.generation = generation;
        }
        if self.pending.contains(&path) {
            // Still queued? Move it to the front of the line (it is on screen again).
            if let Some(position) = jobs.queue.iter().position(|job| job.path == path) {
                if position + 1 != jobs.queue.len() {
                    if let Some(job) = jobs.queue.remove(position) {
                        jobs.queue.push_back(job);
                    }
                }
            }
            return;
        }
        jobs.queue.push_back(ThumbRequest {
            path: path.clone(),
            kind,
            generation,
        });
        self.pending.insert(path);
        drop(jobs);
        self.shared.ready.notify_one();
    }

    pub fn poll(&mut self) -> Vec<ThumbResult> {
        let mut out = Vec::new();
        while let Ok(result) = self.results.try_recv() {
            self.pending.remove(&result.path);
            out.push(result);
        }
        out
    }
}

impl Drop for ThumbLoader {
    fn drop(&mut self) {
        let mut jobs = self.shared.jobs.lock().unwrap_or_else(|e| e.into_inner());
        jobs.closed = true;
        jobs.queue.clear();
        drop(jobs);
        self.shared.ready.notify_all();
    }
}

fn make_thumbnail(request: &ThumbRequest) -> ThumbResult {
    let cached = thumb_cache::load(&request.path, request.kind).map(Ok);
    let made = cached.unwrap_or_else(|| {
        let made = thumbnail_for(&request.path, request.kind);
        if let Ok((image, meta)) = &made {
            thumb_cache::store(&request.path, request.kind, image, meta);
        }
        made
    });
    match made {
        Ok((image, meta)) => ThumbResult {
            path: request.path.clone(),
            generation: request.generation,
            image: Some(image),
            meta: Some(meta),
        },
        Err(_) => ThumbResult {
            path: request.path.clone(),
            generation: request.generation,
            image: None,
            meta: None,
        },
    }
}

fn thumbnail_for(path: &Path, kind: MediaKind) -> Result<(ColorImage, MediaMeta)> {
    match kind {
        MediaKind::Video => {
            let info = probe_video(path)?;
            let time = if info.duration > 1.5 {
                (info.duration * 0.12).clamp(0.2, 5.0)
            } else {
                0.0
            };
            let frame = extract_frame(path, time, 640)?;
            let (width, height) = (frame.width(), frame.height());
            let image = fit_image(frame, 420);
            let meta = MediaMeta {
                dimensions: Some((info.width, info.height)),
                duration: Some(info.duration),
                has_audio: info.has_audio,
            };
            let _ = (width, height);
            Ok((image, meta))
        }
        MediaKind::Svg => {
            let (image, (width, height)) = render_svg(path, 420)?;
            Ok((
                image,
                MediaMeta {
                    dimensions: Some((width, height)),
                    ..Default::default()
                },
            ))
        }
        MediaKind::Gif | MediaKind::Image => match load_static(path, 420) {
            Ok((image, dimensions)) => Ok((
                image,
                MediaMeta {
                    dimensions: Some(dimensions),
                    ..Default::default()
                },
            )),
            Err(primary_error) => {
                let frame =
                    extract_frame(path, 0.0, 640).with_context(|| format!("{}", primary_error))?;
                let dimensions = (frame.width(), frame.height());
                Ok((
                    fit_image(frame, 420),
                    MediaMeta {
                        dimensions: Some(dimensions),
                        ..Default::default()
                    },
                ))
            }
        },
    }
}

pub fn load_static(path: &Path, max_dim: u32) -> Result<(ColorImage, (u32, u32))> {
    let dynamic = decode_static(path)?;
    let dimensions = (dynamic.width(), dynamic.height());
    let image = fit_image(dynamic, max_dim);
    Ok((image, dimensions))
}

/// Decodes the first frame of an image at full size, with EXIF orientation applied.
fn decode_static(path: &Path) -> Result<DynamicImage> {
    let reader = image::ImageReader::open(path)
        .with_context(|| format!("Could not open {}", path.display()))?
        .with_guessed_format()
        .context("Could not identify the image format")?;

    let mut decoder = reader.into_decoder().context("Could not decode image")?;
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut dynamic = DynamicImage::from_decoder(decoder).context("Could not decode image")?;
    dynamic.apply_orientation(orientation);
    Ok(dynamic)
}

fn fit_image(image: DynamicImage, max_dim: u32) -> ColorImage {
    let (width, height) = (image.width().max(1), image.height().max(1));
    let scale = (max_dim as f32 / width.max(height) as f32).min(1.0);
    let target_w = (width as f32 * scale).round().max(1.0) as u32;
    let target_h = (height as f32 * scale).round().max(1.0) as u32;
    let resized = if scale < 1.0 {
        // Lanczos3 on a full-size photo is very slow. For big reductions, first
        // shrink with the fast box-sampling `thumbnail` to ~2x the target, then
        // finish with a high-quality filter on the much smaller image.
        let image = if scale < 0.5 {
            image.thumbnail(target_w * 2, target_h * 2)
        } else {
            image
        };
        image.resize_exact(target_w, target_h, image::imageops::FilterType::Lanczos3)
    } else {
        image
    };
    let rgba = resized.to_rgba8();
    ColorImage::from_rgba_unmultiplied(
        [rgba.width() as usize, rgba.height() as usize],
        rgba.as_raw(),
    )
}

fn system_fonts() -> std::sync::Arc<resvg::usvg::fontdb::Database> {
    static FONTDB: std::sync::OnceLock<std::sync::Arc<resvg::usvg::fontdb::Database>> =
        std::sync::OnceLock::new();
    FONTDB
        .get_or_init(|| {
            let mut database = resvg::usvg::fontdb::Database::new();
            database.load_system_fonts();
            std::sync::Arc::new(database)
        })
        .clone()
}

pub fn render_svg(path: &Path, max_dim: u32) -> Result<(ColorImage, (u32, u32))> {
    let data = std::fs::read(path).with_context(|| format!("Could not read {}", path.display()))?;
    let mut options = resvg::usvg::Options::default();
    options.resources_dir = path.parent().map(|p| p.to_path_buf());
    options.fontdb = system_fonts();

    let tree = resvg::usvg::Tree::from_data(&data, &options)
        .map_err(|error| anyhow!("SVG parse error: {error}"))?;
    let size = tree.size();
    let intrinsic_w = size.width().max(1.0);
    let intrinsic_h = size.height().max(1.0);
    let scale = (max_dim as f32 / intrinsic_w.max(intrinsic_h)).min(8.0);
    let width = (intrinsic_w * scale).round().clamp(1.0, max_dim as f32) as u32;
    let height = (intrinsic_h * scale).round().clamp(1.0, max_dim as f32) as u32;

    let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height)
        .ok_or_else(|| anyhow!("SVG is too large to render"))?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );

    let image =
        ColorImage::from_rgba_premultiplied([width as usize, height as usize], pixmap.data());
    Ok((
        image,
        (intrinsic_w.round() as u32, intrinsic_h.round() as u32),
    ))
}

pub fn extract_frame(path: &Path, time: f64, max_dim: u32) -> Result<DynamicImage> {
    let ffmpeg = ffmpeg_path().context(
        "FFmpeg was not found. Install FFmpeg and make sure ffmpeg.exe is on PATH, \
         or place ffmpeg.exe next to this app.",
    )?;

    let mut command = hidden_command(&ffmpeg);
    if time > 0.001 {
        command.arg("-ss").arg(format!("{time:.3}"));
    }
    command.arg("-i").arg(path).arg("-frames:v").arg("1");
    // max_dim 0 = native resolution.
    if max_dim > 0 {
        command.arg("-vf").arg(format!(
            "scale={}:{}:force_original_aspect_ratio=decrease",
            max_dim.max(32),
            max_dim.max(32)
        ));
    }
    let output = command
        .arg("-f")
        .arg("image2pipe")
        .arg("-vcodec")
        .arg("png")
        .arg("-")
        .output()
        .with_context(|| format!("Could not start FFmpeg ({})", ffmpeg.display()))?;

    if !output.status.success() || output.stdout.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("FFmpeg could not decode this file: {}", stderr.trim());
    }

    image::load_from_memory(&output.stdout).context("Could not decode the FFmpeg frame")
}

#[derive(Clone)]
pub enum LoadedImage {
    /// A single frame, held at its native resolution.
    Static(ColorImage),
    /// Every frame at its native resolution.
    Animated(Vec<AnimationFrame>),
    /// A still image drawn from the app's full-resolution tile cache.
    Still,
}

pub struct ViewerImage {
    pub image: LoadedImage,
    pub source_size: (u32, u32),
}

/// One GPU texture of a full-resolution image. The texture holds the core region
/// (`x`, `y`, `width`, `height` in image pixels) plus up to `TILE_PAD` pixels of
/// its neighbours on each side, so linear filtering and mipmaps sample real
/// neighbouring pixels at tile edges instead of showing seams.
#[derive(Clone)]
pub struct DetailTile {
    pub image: ColorImage,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    /// Offset of the core region inside `image`.
    pub pad_left: u32,
    pub pad_top: u32,
}

/// An image split into GPU-sized tiles, always at full resolution.
pub struct DetailImage {
    /// Pixel size of the tiled raster.
    pub width: u32,
    pub height: u32,
    /// Size of the source (for SVGs, the intrinsic size rather than the raster).
    pub source_size: (u32, u32),
    /// For SVGs: the longest side the raster was rendered at.
    pub svg_side: Option<u32>,
    pub tiles: Vec<DetailTile>,
}

pub enum DetailMessage {
    Loaded {
        path: PathBuf,
        generation: u64,
        result: Result<DetailImage, String>,
    },
}

/// Loads still media (photos, SVGs, video poster frames) at full resolution.
pub struct DetailLoader {
    sender: Sender<DetailMessage>,
    receiver: Receiver<DetailMessage>,
    ctx: egui::Context,
}

impl DetailLoader {
    pub fn new(ctx: &egui::Context) -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            sender,
            receiver,
            ctx: ctx.clone(),
        }
    }

    /// `svg_side` is the longest side to rasterize an SVG at (ignored for rasters).
    pub fn request(&self, path: PathBuf, kind: MediaKind, generation: u64, svg_side: u32) {
        let sender = self.sender.clone();
        let ctx = self.ctx.clone();
        let tile_size = (ctx.input(|input| input.max_texture_side) as u32)
            .clamp(512, MAX_TILE_SIZE + 2 * TILE_PAD)
            - 2 * TILE_PAD;
        thread::spawn(move || {
            let result =
                load_full(&path, kind, svg_side, tile_size).map_err(|error| error.to_string());
            let _ = sender.send(DetailMessage::Loaded {
                path,
                generation,
                result,
            });
            ctx.request_repaint();
        });
    }

    pub fn poll(&self) -> Vec<DetailMessage> {
        let mut out = Vec::new();
        while let Ok(message) = self.receiver.try_recv() {
            out.push(message);
        }
        out
    }
}

impl LoadedImage {
    pub fn is_animated(&self) -> bool {
        matches!(self, Self::Animated(frames) if frames.len() > 1)
    }

    pub fn frame_count(&self) -> usize {
        match self {
            Self::Static(_) | Self::Still => 1,
            Self::Animated(frames) => frames.len(),
        }
    }

    pub fn frame(&self, index: usize) -> Option<&ColorImage> {
        match self {
            Self::Static(image) => (index == 0).then_some(image),
            Self::Animated(frames) => frames.get(index).map(|frame| &frame.image),
            Self::Still => None,
        }
    }

    pub fn delay(&self, index: usize) -> f32 {
        match self {
            Self::Static(_) | Self::Still => 1.0,
            Self::Animated(frames) => frames.get(index).map(|frame| frame.delay).unwrap_or(0.1),
        }
    }
}

#[derive(Clone)]
pub struct AnimationFrame {
    pub image: ColorImage,
    pub delay: f32,
}

pub enum ViewerMessage {
    Loaded {
        path: PathBuf,
        generation: u64,
        result: Result<ViewerImage, String>,
    },
}

/// Loads animated GIFs (all frames, native resolution). Stills go through
/// `DetailLoader`.
pub struct ViewerLoader {
    sender: Sender<ViewerMessage>,
    receiver: Receiver<ViewerMessage>,
    ctx: egui::Context,
}

impl ViewerLoader {
    pub fn new(ctx: &egui::Context) -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            sender,
            receiver,
            ctx: ctx.clone(),
        }
    }

    pub fn request(&self, path: PathBuf, generation: u64) {
        let sender = self.sender.clone();
        let ctx = self.ctx.clone();
        thread::spawn(move || {
            let result = load_gif(&path);
            let _ = sender.send(ViewerMessage::Loaded {
                path,
                generation,
                result,
            });
            ctx.request_repaint();
        });
    }

    pub fn poll(&self) -> Vec<ViewerMessage> {
        let mut out = Vec::new();
        while let Ok(message) = self.receiver.try_recv() {
            out.push(message);
        }
        out
    }
}

fn load_gif(path: &Path) -> Result<ViewerImage, String> {
    let file = File::open(path).map_err(|error| error.to_string())?;
    let decoder = image::codecs::gif::GifDecoder::new(BufReader::new(file))
        .map_err(|error| error.to_string())?;

    let mut frames: Vec<AnimationFrame> = Vec::new();
    let mut total_bytes = 0usize;
    let mut source_size = (0, 0);

    for frame in decoder.into_frames() {
        let frame = match frame {
            Ok(frame) => frame,
            Err(_) => break,
        };

        let delay = frame.delay();
        let (numerator, denominator) = delay.numer_denom_ms();
        let delay = (numerator as f32 / denominator.max(1) as f32 / 1000.0).clamp(0.02, 8.0);

        let buffer = frame.into_buffer();
        let (width, height) = buffer.dimensions();
        if source_size == (0, 0) {
            source_size = (width, height);
        }
        if total_bytes + buffer.as_raw().len() > MAX_ANIMATION_BYTES {
            break;
        }
        total_bytes += buffer.as_raw().len();
        frames.push(AnimationFrame {
            image: ColorImage::from_rgba_unmultiplied(
                [width as usize, height as usize],
                buffer.as_raw(),
            ),
            delay,
        });

        if frames.len() >= MAX_ANIMATION_FRAMES {
            break;
        }
    }

    if frames.is_empty() {
        return Err("No frames could be decoded.".to_owned());
    }
    if frames.len() == 1 {
        return Ok(ViewerImage {
            image: LoadedImage::Static(frames.remove(0).image),
            source_size,
        });
    }

    Ok(ViewerImage {
        image: LoadedImage::Animated(frames),
        source_size,
    })
}

const MAX_TILE_SIZE: u32 = 4096;
const TILE_PAD: u32 = 8;
/// SVGs have no native resolution; rasters are capped so a deep zoom cannot ask
/// for an unbounded bitmap.
const SVG_MAX_PIXELS: u64 = 160_000_000;
const SVG_MAX_SIDE: u32 = 65_536;

fn load_full(path: &Path, kind: MediaKind, svg_side: u32, tile_size: u32) -> Result<DetailImage> {
    match kind {
        MediaKind::Svg => {
            let (pixmap, source_size, side) = render_svg_pixmap(path, svg_side)?;
            let (width, height) = (pixmap.width(), pixmap.height());
            let rgba = image::RgbaImage::from_raw(width, height, pixmap.take())
                .ok_or_else(|| anyhow!("SVG raster has an unexpected size"))?;
            Ok(DetailImage {
                width,
                height,
                source_size,
                svg_side: Some(side),
                tiles: tile_rgba(&rgba, tile_size, true),
            })
        }
        MediaKind::Image | MediaKind::Gif => {
            let rgba = match decode_static(path) {
                Ok(dynamic) => dynamic.to_rgba8(),
                Err(primary) => extract_frame(path, 0.0, 0)
                    .with_context(|| format!("{primary}"))?
                    .to_rgba8(),
            };
            Ok(tiled(rgba, tile_size))
        }
        MediaKind::Video => Ok(tiled(extract_frame(path, 0.5, 0)?.to_rgba8(), tile_size)),
    }
}

fn tiled(rgba: image::RgbaImage, tile_size: u32) -> DetailImage {
    let (width, height) = rgba.dimensions();
    DetailImage {
        width,
        height,
        source_size: (width, height),
        svg_side: None,
        tiles: tile_rgba(&rgba, tile_size, false),
    }
}

fn tile_rgba(rgba: &image::RgbaImage, tile_size: u32, premultiplied: bool) -> Vec<DetailTile> {
    let (width, height) = rgba.dimensions();
    let mut tiles = Vec::new();
    let mut y = 0;
    while y < height {
        let tile_height = tile_size.min(height - y);
        let mut x = 0;
        while x < width {
            let tile_width = tile_size.min(width - x);
            let left = x.saturating_sub(TILE_PAD);
            let top = y.saturating_sub(TILE_PAD);
            let right = (x + tile_width + TILE_PAD).min(width);
            let bottom = (y + tile_height + TILE_PAD).min(height);
            let crop =
                image::imageops::crop_imm(rgba, left, top, right - left, bottom - top).to_image();
            let size = [crop.width() as usize, crop.height() as usize];
            let image = if premultiplied {
                ColorImage::from_rgba_premultiplied(size, crop.as_raw())
            } else {
                ColorImage::from_rgba_unmultiplied(size, crop.as_raw())
            };
            tiles.push(DetailTile {
                image,
                x,
                y,
                width: tile_width,
                height: tile_height,
                pad_left: x - left,
                pad_top: y - top,
            });
            x += tile_size;
        }
        y += tile_size;
    }
    tiles
}

/// Rasterizes an SVG so its longest side is `side` pixels (within the caps).
fn render_svg_pixmap(
    path: &Path,
    side: u32,
) -> Result<(resvg::tiny_skia::Pixmap, (u32, u32), u32)> {
    let data = std::fs::read(path).with_context(|| format!("Could not read {}", path.display()))?;
    let mut options = resvg::usvg::Options::default();
    options.resources_dir = path.parent().map(|p| p.to_path_buf());
    options.fontdb = system_fonts();
    let tree = resvg::usvg::Tree::from_data(&data, &options)
        .map_err(|error| anyhow!("SVG parse error: {error}"))?;
    let size = tree.size();
    let intrinsic_w = size.width().max(1.0);
    let intrinsic_h = size.height().max(1.0);

    let longest = intrinsic_w.max(intrinsic_h);
    let mut scale = side.clamp(16, SVG_MAX_SIDE) as f32 / longest;
    let pixels = (intrinsic_w * scale) as f64 * (intrinsic_h * scale) as f64;
    if pixels > SVG_MAX_PIXELS as f64 {
        scale *= (SVG_MAX_PIXELS as f64 / pixels).sqrt() as f32;
    }
    let width = (intrinsic_w * scale).round().max(1.0) as u32;
    let height = (intrinsic_h * scale).round().max(1.0) as u32;

    let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height)
        .ok_or_else(|| anyhow!("SVG is too large to render"))?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    Ok((
        pixmap,
        (intrinsic_w.round() as u32, intrinsic_h.round() as u32),
        width.max(height),
    ))
}

pub fn decode_video_frame(data: &[u8], width: u32, height: u32) -> Option<ColorImage> {
    let expected = width as usize * height as usize * 4;
    if data.len() != expected {
        return None;
    }
    Some(ColorImage::from_rgba_unmultiplied(
        [width as usize, height as usize],
        data,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    #[test]
    fn full_loader_keeps_every_pixel_of_a_large_image() {
        let path =
            std::env::temp_dir().join(format!("lumen-detail-test-{}.png", std::process::id()));
        // Long and narrow, like a webtoon strip: must not be downscaled at all.
        let image = RgbaImage::from_pixel(2000, 9000, Rgba([90, 120, 150, 255]));
        image.save(&path).expect("save test image");

        let full = load_full(&path, MediaKind::Image, 0, 4096).expect("load full");
        let _ = std::fs::remove_file(&path);

        assert_eq!((full.width, full.height), (2000, 9000));
        assert_eq!(full.source_size, (2000, 9000));
        assert_eq!(full.tiles.len(), 3);
        let covered: u64 = full
            .tiles
            .iter()
            .map(|tile| tile.width as u64 * tile.height as u64)
            .sum();
        assert_eq!(covered, 2000 * 9000);
        // Middle tile carries padding on both sides of its core region.
        let middle = &full.tiles[1];
        assert_eq!((middle.y, middle.height), (4096, 4096));
        assert_eq!(middle.pad_top, TILE_PAD);
        assert_eq!(middle.image.size[1] as u32, 4096 + 2 * TILE_PAD);
    }
}
