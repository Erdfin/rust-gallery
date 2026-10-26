use std::collections::HashSet;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use anyhow::{anyhow, bail, Context, Result};
use egui::ColorImage;
use image::{AnimationDecoder, DynamicImage, ImageDecoder};

use crate::media::{ffmpeg_path, hidden_command, probe_video, MediaKind, MediaMeta};

const MAX_ANIMATION_FRAMES: usize = 400;
const MAX_ANIMATION_BYTES: usize = 220 * 1024 * 1024;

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

pub struct ThumbLoader {
    senders: Vec<Sender<ThumbRequest>>,
    next_worker: usize,
    results: Receiver<ThumbResult>,
    pending: HashSet<PathBuf>,
}

impl ThumbLoader {
    pub fn new(ctx: &egui::Context, workers: usize) -> Self {
        let (result_tx, results) = mpsc::channel();
        let mut senders = Vec::new();

        for index in 0..workers.max(1) {
            let (job_tx, job_rx) = mpsc::channel::<ThumbRequest>();
            let result_tx = result_tx.clone();
            let ctx = ctx.clone();
            thread::Builder::new()
                .name(format!("lumen-thumb-{index}"))
                .spawn(move || {
                    while let Ok(request) = job_rx.recv() {
                        let result = make_thumbnail(&request);
                        if result_tx.send(result).is_err() {
                            break;
                        }
                        ctx.request_repaint();
                    }
                })
                .ok();
            senders.push(job_tx);
        }

        Self {
            senders,
            next_worker: 0,
            results,
            pending: HashSet::new(),
        }
    }

    pub fn request(&mut self, path: PathBuf, kind: MediaKind, generation: u64) {
        if self.pending.contains(&path) {
            return;
        }
        let Some(sender) = self.senders.get(self.next_worker) else {
            return;
        };
        self.next_worker = (self.next_worker + 1) % self.senders.len().max(1);
        let request = ThumbRequest {
            path: path.clone(),
            kind,
            generation,
        };
        if sender.send(request).is_ok() {
            self.pending.insert(path);
        }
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

fn make_thumbnail(request: &ThumbRequest) -> ThumbResult {
    match thumbnail_for(&request.path, request.kind) {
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

    let dimensions = (dynamic.width(), dynamic.height());
    let image = fit_image(dynamic, max_dim);
    Ok((image, dimensions))
}

fn fit_image(image: DynamicImage, max_dim: u32) -> ColorImage {
    let (width, height) = (image.width().max(1), image.height().max(1));
    let scale = (max_dim as f32 / width.max(height) as f32).min(1.0);
    let target_w = (width as f32 * scale).round().max(1.0) as u32;
    let target_h = (height as f32 * scale).round().max(1.0) as u32;
    let resized = if scale < 1.0 {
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

    let filter = format!(
        "scale={}:{}:force_original_aspect_ratio=decrease",
        max_dim.max(32),
        max_dim.max(32)
    );
    let mut command = hidden_command(&ffmpeg);
    if time > 0.001 {
        command.arg("-ss").arg(format!("{time:.3}"));
    }
    let output = command
        .arg("-i")
        .arg(path)
        .arg("-frames:v")
        .arg("1")
        .arg("-vf")
        .arg(filter)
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
    Static(ColorImage),
    Animated(Vec<AnimationFrame>),
}

pub struct ViewerImage {
    pub image: LoadedImage,
    pub source_size: (u32, u32),
}

#[derive(Clone)]
pub struct DetailTile {
    pub image: ColorImage,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

pub struct DetailImage {
    pub width: u32,
    pub height: u32,
    pub tiles: Vec<DetailTile>,
}

pub enum DetailMessage {
    Loaded {
        path: PathBuf,
        generation: u64,
        result: Result<DetailImage, String>,
    },
}

pub struct PreviewImage {
    pub image: ColorImage,
    pub source_size: (u32, u32),
}

pub enum PreviewMessage {
    Loaded {
        path: PathBuf,
        generation: u64,
        result: Result<PreviewImage, String>,
    },
}

pub struct PreviewLoader {
    sender: Sender<PreviewMessage>,
    receiver: Receiver<PreviewMessage>,
    ctx: egui::Context,
}

impl PreviewLoader {
    pub fn new(ctx: &egui::Context) -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            sender,
            receiver,
            ctx: ctx.clone(),
        }
    }

    pub fn request(&self, path: PathBuf, kind: MediaKind, generation: u64) {
        let sender = self.sender.clone();
        let ctx = self.ctx.clone();
        thread::spawn(move || {
            let result = load_preview(&path, kind).map_err(|error| error.to_string());
            let _ = sender.send(PreviewMessage::Loaded {
                path,
                generation,
                result,
            });
            ctx.request_repaint();
        });
    }

    pub fn poll(&self) -> Vec<PreviewMessage> {
        let mut out = Vec::new();
        while let Ok(message) = self.receiver.try_recv() {
            out.push(message);
        }
        out
    }
}

fn load_preview(path: &Path, kind: MediaKind) -> Result<PreviewImage> {
    match kind {
        MediaKind::Svg => {
            let (image, source_size) = render_svg(path, 2560)?;
            Ok(PreviewImage { image, source_size })
        }
        MediaKind::Gif => {
            let (image, source_size) = load_static(path, 2560)?;
            Ok(PreviewImage { image, source_size })
        }
        MediaKind::Image => match load_static(path, 2560) {
            Ok((image, source_size)) => Ok(PreviewImage { image, source_size }),
            Err(_) => {
                let frame = extract_frame(path, 0.0, 2560)?;
                let source_size = (frame.width(), frame.height());
                Ok(PreviewImage {
                    image: fit_image(frame, 2560),
                    source_size,
                })
            }
        },
        MediaKind::Video => {
            let frame = extract_frame(path, 0.5, 2560)?;
            let source_size = (frame.width(), frame.height());
            Ok(PreviewImage {
                image: fit_image(frame, 2560),
                source_size,
            })
        }
    }
}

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

    pub fn request(&self, path: PathBuf, generation: u64) {
        let sender = self.sender.clone();
        let ctx = self.ctx.clone();
        thread::spawn(move || {
            let result = load_detail(&path).map_err(|error| error.to_string());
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
            Self::Static(_) => 1,
            Self::Animated(frames) => frames.len(),
        }
    }

    pub fn frame(&self, index: usize) -> Option<&ColorImage> {
        match self {
            Self::Static(image) => (index == 0).then_some(image),
            Self::Animated(frames) => frames.get(index).map(|frame| &frame.image),
        }
    }

    pub fn delay(&self, index: usize) -> f32 {
        match self {
            Self::Static(_) => 1.0,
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

    pub fn request(&self, path: PathBuf, kind: MediaKind, generation: u64) {
        let sender = self.sender.clone();
        let ctx = self.ctx.clone();
        thread::spawn(move || {
            let result = match kind {
                MediaKind::Svg => render_svg(&path, 2560)
                    .map(|(image, source_size)| ViewerImage {
                        image: LoadedImage::Static(image),
                        source_size,
                    })
                    .map_err(|error| error.to_string()),
                MediaKind::Gif => load_gif(&path, 1600),
                MediaKind::Video => Err("Video is handled by the video player.".to_owned()),
                MediaKind::Image => load_static(&path, 2560)
                    .map(|(image, source_size)| ViewerImage {
                        image: LoadedImage::Static(image),
                        source_size,
                    })
                    .or_else(|_| {
                        extract_frame(&path, 0.0, 2560).map(|frame| {
                            let source_size = (frame.width(), frame.height());
                            ViewerImage {
                                image: LoadedImage::Static(fit_image(frame, 2560)),
                                source_size,
                            }
                        })
                    })
                    .map_err(|error| error.to_string()),
            };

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

fn load_gif(path: &Path, max_dim: u32) -> Result<ViewerImage, String> {
    let file = File::open(path).map_err(|error| error.to_string())?;
    let decoder = image::codecs::gif::GifDecoder::new(BufReader::new(file))
        .map_err(|error| error.to_string())?;

    let mut frames: Vec<AnimationFrame> = Vec::new();
    let mut total_bytes = 0usize;
    let mut target_size: Option<(u32, u32)> = None;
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
        let size = *target_size.get_or_insert_with(|| {
            let scale = (max_dim as f32 / width.max(height) as f32).min(1.0);
            (
                (width as f32 * scale).round().max(1.0) as u32,
                (height as f32 * scale).round().max(1.0) as u32,
            )
        });

        let resized = image::imageops::resize(
            &buffer,
            size.0,
            size.1,
            image::imageops::FilterType::Triangle,
        );
        if total_bytes + resized.as_raw().len() > MAX_ANIMATION_BYTES {
            break;
        }
        total_bytes += resized.as_raw().len();
        frames.push(AnimationFrame {
            image: ColorImage::from_rgba_unmultiplied(
                [size.0 as usize, size.1 as usize],
                resized.as_raw(),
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

const MAX_DETAIL_PIXELS: u64 = 72_000_000;
const DETAIL_TILE_SIZE: u32 = 2048;

fn load_detail(path: &Path) -> Result<DetailImage> {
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

    let mut width = dynamic.width();
    let mut height = dynamic.height();
    let pixels = width as u64 * height as u64;
    if pixels > MAX_DETAIL_PIXELS {
        let scale = (MAX_DETAIL_PIXELS as f64 / pixels as f64).sqrt();
        width = ((width as f64 * scale).round() as u32).max(1);
        height = ((height as f64 * scale).round() as u32).max(1);
        dynamic = dynamic.resize(width, height, image::imageops::FilterType::Lanczos3);
    }

    let rgba = dynamic.to_rgba8();
    let mut tiles = Vec::new();
    let mut y = 0;
    while y < height {
        let tile_height = DETAIL_TILE_SIZE.min(height - y);
        let mut x = 0;
        while x < width {
            let tile_width = DETAIL_TILE_SIZE.min(width - x);
            let crop = image::imageops::crop_imm(&rgba, x, y, tile_width, tile_height);
            let image = crop.to_image();
            tiles.push(DetailTile {
                image: ColorImage::from_rgba_unmultiplied(
                    [tile_width as usize, tile_height as usize],
                    image.as_raw(),
                ),
                x,
                y,
                width: tile_width,
                height: tile_height,
            });
            x += DETAIL_TILE_SIZE;
        }
        y += DETAIL_TILE_SIZE;
    }

    Ok(DetailImage {
        width,
        height,
        tiles,
    })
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
    fn detail_loader_tiles_a_large_image_without_losing_dimensions() {
        let path =
            std::env::temp_dir().join(format!("lumen-detail-test-{}.png", std::process::id()));
        let image = RgbaImage::from_pixel(3000, 2200, Rgba([90, 120, 150, 255]));
        image.save(&path).expect("save test image");

        let detail = load_detail(&path).expect("load detail");
        let _ = std::fs::remove_file(&path);

        assert_eq!(detail.width, 3000);
        assert_eq!(detail.height, 2200);
        assert_eq!(detail.tiles.len(), 4);
        assert_eq!(
            (detail.tiles[0].width, detail.tiles[0].height),
            (2048, 2048)
        );
        assert_eq!((detail.tiles[3].x, detail.tiles[3].y), (2048, 2048));
        assert_eq!((detail.tiles[3].width, detail.tiles[3].height), (952, 152));
    }
}
