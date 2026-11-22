use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::OnceLock;
use std::time::SystemTime;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use walkdir::{DirEntry, WalkDir};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SortMode {
    Name,
    Modified,
    Type,
    Size,
}

impl Default for SortMode {
    fn default() -> Self {
        Self::Name
    }
}

impl SortMode {
    pub const ALL: [Self; 4] = [Self::Name, Self::Modified, Self::Type, Self::Size];

    pub fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Modified => "Modified",
            Self::Type => "Type",
            Self::Size => "Size",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Svg,
    Gif,
    Video,
}

impl MediaKind {
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path
            .extension()
            .and_then(OsStr::to_str)?
            .to_ascii_lowercase();

        match ext.as_str() {
            "svg" | "svgz" => Some(Self::Svg),
            "gif" => Some(Self::Gif),
            "mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" | "wmv" | "flv" | "mpg" | "mpeg"
            | "m2ts" | "mts" | "ts" | "ogv" | "3gp" | "3g2" | "asf" | "vob" | "divx" => {
                Some(Self::Video)
            }
            "jpg" | "jpeg" | "jpe" | "jfif" | "png" | "apng" | "webp" | "wpeg" | "bmp" | "tif"
            | "tiff" | "ico" | "tga" | "pnm" | "ppm" | "pgm" | "pbm" | "qoi" | "dds" | "hdr"
            | "exr" | "avif" | "heic" | "heif" | "jxl" => Some(Self::Image),
            _ => None,
        }
    }

    pub fn is_video(self) -> bool {
        matches!(self, Self::Video)
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::Image => "IMAGE",
            Self::Svg => "SVG",
            Self::Gif => "GIF",
            Self::Video => "VIDEO",
        }
    }
}

#[derive(Clone, Debug)]
pub struct MediaItem {
    pub path: PathBuf,
    pub name: String,
    pub kind: MediaKind,
    pub extension: String,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

impl MediaItem {
    pub fn new(path: PathBuf) -> Option<Self> {
        let kind = MediaKind::from_path(&path)?;
        let name = path
            .file_name()
            .and_then(OsStr::to_str)
            .unwrap_or("Untitled")
            .to_owned();
        let extension = path
            .extension()
            .and_then(OsStr::to_str)
            .unwrap_or("")
            .to_ascii_uppercase();
        let metadata = std::fs::metadata(&path).ok();
        let size = metadata.as_ref().map(|m| m.len()).unwrap_or(0);
        let modified = metadata.and_then(|m| m.modified().ok());

        Some(Self {
            path,
            name,
            kind,
            extension,
            size,
            modified,
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct MediaMeta {
    pub dimensions: Option<(u32, u32)>,
    pub duration: Option<f64>,
    pub has_audio: bool,
}

/// Scans `root` for media. `found` is bumped for every item so the UI can show
/// progress; setting `cancel` stops the walk early (the result is then discarded).
pub fn scan_folder(
    root: &Path,
    max_depth: usize,
    found: &AtomicUsize,
    cancel: &AtomicBool,
) -> Result<Vec<MediaItem>> {
    if root.is_file() {
        return Ok(MediaItem::new(root.to_path_buf()).into_iter().collect());
    }

    if !root.is_dir() {
        bail!("That folder no longer exists.");
    }

    // Depth 1 = only the folder itself; each extra level is one more subfolder level.
    let depth = max_depth.max(1);
    let walker = WalkDir::new(root)
        .follow_links(false)
        .max_depth(depth)
        .into_iter()
        .filter_entry(should_visit);

    let mut items = Vec::new();
    let mut skipped = 0usize;

    for entry in walker {
        if cancel.load(Ordering::Relaxed) {
            bail!("Scan cancelled.");
        }
        match entry {
            Ok(entry) => {
                if entry.file_type().is_file() {
                    if let Some(item) = MediaItem::new(entry.into_path()) {
                        items.push(item);
                        found.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            Err(_) => skipped += 1,
        }
    }

    if items.is_empty() && skipped > 0 {
        return Err(anyhow!(
            "No readable media found ({} entries could not be read).",
            skipped
        ));
    }

    Ok(items)
}

fn should_visit(entry: &DirEntry) -> bool {
    if !entry.file_type().is_dir() {
        return true;
    }

    let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
    !matches!(
        name.as_str(),
        ".git"
            | ".svn"
            | ".hg"
            | "target"
            | "node_modules"
            | "$recycle.bin"
            | "system volume information"
    )
}

pub fn sort_items(items: &mut [MediaItem], mode: SortMode) {
    items.sort_by(|a, b| {
        let primary = match mode {
            // Compare folder by folder, so recursive scans keep directory order.
            SortMode::Name => compare_paths(&a.path, &b.path),
            SortMode::Modified => b.modified.cmp(&a.modified),
            SortMode::Type => kind_rank(a.kind).cmp(&kind_rank(b.kind)).then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            }),
            SortMode::Size => b.size.cmp(&a.size),
        };
        primary.then_with(|| {
            a.path
                .to_string_lossy()
                .to_ascii_lowercase()
                .cmp(&b.path.to_string_lossy().to_ascii_lowercase())
        })
    });
}

/// Case-insensitive, component-wise path ordering: `a\\z.jpg` < `b\\a.jpg`, and a
/// folder's contents stay together regardless of separator characters.
fn compare_paths(a: &Path, b: &Path) -> std::cmp::Ordering {
    let lower = |c: std::path::Component| c.as_os_str().to_string_lossy().to_lowercase();
    let mut left = a.components();
    let mut right = b.components();
    loop {
        match (left.next(), right.next()) {
            (Some(x), Some(y)) => {
                let ordering = lower(x).cmp(&lower(y)).then_with(|| x.cmp(&y));
                if ordering != std::cmp::Ordering::Equal {
                    return ordering;
                }
            }
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (None, None) => return std::cmp::Ordering::Equal,
        }
    }
}

fn kind_rank(kind: MediaKind) -> u8 {
    match kind {
        MediaKind::Image => 0,
        MediaKind::Gif => 1,
        MediaKind::Svg => 2,
        MediaKind::Video => 3,
    }
}

#[derive(Clone, Debug, Default)]
pub struct VideoInfo {
    pub duration: f64,
    pub width: u32,
    pub height: u32,
    pub has_audio: bool,
}

pub fn probe_video(path: &Path) -> Result<VideoInfo> {
    let ffprobe = ffprobe_path().context(
        "ffprobe was not found. Install FFmpeg and make sure ffprobe.exe is on PATH, \
         or place ffmpeg.exe and ffprobe.exe next to this app.",
    )?;

    let output = hidden_command(&ffprobe)
        .arg("-v")
        .arg("error")
        .arg("-show_streams")
        .arg("-show_format")
        .arg("-of")
        .arg("json")
        .arg(path)
        .output()
        .with_context(|| format!("Could not start ffprobe ({})", ffprobe.display()))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("ffprobe could not read this video: {}", stderr.trim());
    }

    let json: serde_json::Value =
        serde_json::from_slice(&output.stdout).context("ffprobe returned invalid data")?;
    let streams = json
        .get("streams")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let video_stream = streams
        .iter()
        .find(|stream| stream.get("codec_type").and_then(|v| v.as_str()) == Some("video"));

    let Some(video_stream) = video_stream else {
        bail!("No video stream found.");
    };

    let coded_width = video_stream
        .get("width")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u32;
    let coded_height = video_stream
        .get("height")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u32;
    let rotation = read_rotation(video_stream);
    let (width, height) = if rotation.rem_euclid(180) == 90 {
        (coded_height, coded_width)
    } else {
        (coded_width, coded_height)
    };

    let duration = json
        .get("format")
        .and_then(|v| v.get("duration"))
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| {
            video_stream
                .get("duration")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<f64>().ok())
        })
        .unwrap_or(0.0);
    let has_audio = streams
        .iter()
        .any(|stream| stream.get("codec_type").and_then(|v| v.as_str()) == Some("audio"));

    Ok(VideoInfo {
        duration: duration.max(0.0),
        width,
        height,
        has_audio,
    })
}

fn read_rotation(stream: &serde_json::Value) -> i32 {
    if let Some(rotation) = stream.get("tags").and_then(|t| t.get("rotate")) {
        if let Some(text) = rotation.as_str() {
            if let Ok(value) = text.parse::<i32>() {
                return value;
            }
        }
        if let Some(value) = rotation.as_i64() {
            return value as i32;
        }
    }

    stream
        .get("side_data_list")
        .and_then(|v| v.as_array())
        .and_then(|list| {
            list.iter().find_map(|entry| {
                entry
                    .get("rotation")
                    .and_then(|r| r.as_f64())
                    .map(|r| r.round() as i32)
            })
        })
        .unwrap_or(0)
}

pub fn target_video_size(width: u32, height: u32) -> (u32, u32) {
    let width = width.max(2) as f32;
    let height = height.max(2) as f32;
    let scale = (1280.0 / width.max(height)).min(1.0);
    let w = ((width * scale).round() as u32).max(2) & !1;
    let h = ((height * scale).round() as u32).max(2) & !1;
    (w, h)
}

pub fn format_duration(seconds: f64) -> String {
    if !seconds.is_finite() || seconds < 0.0 {
        return "0:00".to_owned();
    }
    let total = seconds.round() as u64;
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let secs = total % 60;
    if hours > 0 {
        format!("{}:{:02}:{:02}", hours, minutes, secs)
    } else {
        format!("{}:{:02}", minutes, secs)
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} {}", bytes, UNITS[unit])
    } else if value >= 100.0 {
        format!("{:.0} {}", value, UNITS[unit])
    } else {
        format!("{:.1} {}", value, UNITS[unit])
    }
}

pub fn truncate_middle(text: &str, max_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars || max_chars < 5 {
        return text.to_owned();
    }
    let keep = max_chars - 1;
    let front = keep / 2;
    let back = keep - front;
    let mut result: String = chars[..front].iter().collect();
    result.push('…');
    result.extend(chars[chars.len() - back..].iter());
    result
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn hidden_command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

pub fn ffmpeg_path() -> Option<PathBuf> {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| find_tool("ffmpeg")).clone()
}

pub fn ffprobe_path() -> Option<PathBuf> {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| {
        if let Some(path) = find_tool("ffprobe") {
            return Some(path);
        }
        ffmpeg_path().and_then(|ffmpeg| {
            let candidate = ffmpeg.with_file_name(if cfg!(windows) {
                "ffprobe.exe"
            } else {
                "ffprobe"
            });
            candidate.is_file().then_some(candidate)
        })
    })
    .clone()
}

fn find_tool(name: &str) -> Option<PathBuf> {
    let explicit = if name == "ffmpeg" {
        std::env::var_os("LUMEN_FFMPEG").map(PathBuf::from)
    } else {
        std::env::var_os("LUMEN_FFPROBE").map(PathBuf::from)
    };
    if let Some(path) = explicit.filter(|p| p.is_file()) {
        return Some(path);
    }

    let exe_name = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_owned()
    };

    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            dirs.push(parent.to_path_buf());
            dirs.push(parent.join("bin"));
            dirs.push(parent.join("ffmpeg"));
        }
    }
    dirs.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tools"));

    for dir in dirs {
        let candidate = dir.join(&exe_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join(&exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::compare_paths;
    use std::cmp::Ordering;
    use std::path::Path;

    #[test]
    fn name_sort_keeps_directory_order() {
        let less = |a: &str, b: &str| compare_paths(Path::new(a), Path::new(b)) == Ordering::Less;
        assert!(less("root/a/z.jpg", "root/b/a.jpg"));
        assert!(less("root/A/2.jpg", "root/b/1.jpg"));
        assert!(less("root/a b/x.jpg", "root/ab/x.jpg"));
        assert!(less("root/a.jpg", "root/B.jpg"));
    }
}
