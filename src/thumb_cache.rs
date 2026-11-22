//! On-disk thumbnail cache.
//!
//! Each thumbnail is stored as one file under `%LOCALAPPDATA%\LumenGallery\thumbs`,
//! named by a hash of the source path. The file holds a small JSON header (source
//! path, size and modification time, plus the media metadata) followed by the
//! thumbnail as a PNG. An entry is only used when the source file's size and
//! modification time still match, so edited files are re-thumbnailed.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::thread;
use std::time::UNIX_EPOCH;

use egui::ColorImage;
use serde::{Deserialize, Serialize};

use crate::media::{MediaKind, MediaMeta};

/// Bump when the thumbnail size, format or rendering changes to invalidate old entries.
const CACHE_VERSION: u32 = 1;
const MAGIC: &[u8; 4] = b"LMT1";
/// When the cache grows past this, the oldest entries are removed...
const MAX_CACHE_BYTES: u64 = 512 * 1024 * 1024;
/// ...until it is back under this.
const PRUNE_TARGET_BYTES: u64 = 384 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Header {
    version: u32,
    source: String,
    kind: String,
    len: u64,
    modified_ns: u128,
    dimensions: Option<(u32, u32)>,
    duration: Option<f64>,
    has_audio: bool,
}

/// Identity of the source file as it is right now.
struct Source {
    path: String,
    kind: String,
    len: u64,
    modified_ns: u128,
}

impl Source {
    fn read(path: &Path, kind: MediaKind) -> Option<Self> {
        let metadata = fs::metadata(path).ok()?;
        let modified_ns = metadata
            .modified()
            .ok()?
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_nanos();
        Some(Self {
            path: path.to_string_lossy().into_owned(),
            kind: format!("{kind:?}"),
            len: metadata.len(),
            modified_ns,
        })
    }

    fn matches(&self, header: &Header) -> bool {
        header.version == CACHE_VERSION
            && header.source == self.path
            && header.kind == self.kind
            && header.len == self.len
            && header.modified_ns == self.modified_ns
    }
}

fn cache_dir() -> Option<&'static Path> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let base = std::env::var_os("LOCALAPPDATA")
            .or_else(|| std::env::var_os("APPDATA"))
            .map(PathBuf::from)?;
        let dir = base.join("LumenGallery").join("thumbs");
        fs::create_dir_all(&dir).ok()?;
        Some(dir)
    })
    .as_deref()
}

/// 64-bit FNV-1a: stable across Rust versions, unlike `DefaultHasher`.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in bytes {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn entry_path(dir: &Path, source: &Source) -> PathBuf {
    // Paths on Windows are case-insensitive; normalise so both spellings share an entry.
    // The header still stores the exact path, so a hash collision is never served.
    let key = format!("{}|{}", source.path.to_lowercase(), source.kind);
    dir.join(format!("{:016x}.thumb", fnv1a(key.as_bytes())))
}

/// Returns the cached thumbnail for `path` if one exists and is still current.
pub fn load(path: &Path, kind: MediaKind) -> Option<(ColorImage, MediaMeta)> {
    let dir = cache_dir()?;
    let source = Source::read(path, kind)?;
    let data = fs::read(entry_path(dir, &source)).ok()?;
    let (header, png) = parse(&data)?;
    if !source.matches(&header) {
        return None;
    }
    let decoded = image::load_from_memory_with_format(png, image::ImageFormat::Png).ok()?;
    let rgba = decoded.to_rgba8();
    let image = ColorImage::from_rgba_unmultiplied(
        [rgba.width() as usize, rgba.height() as usize],
        rgba.as_raw(),
    );
    let meta = MediaMeta {
        dimensions: header.dimensions,
        duration: header.duration,
        has_audio: header.has_audio,
    };
    Some((image, meta))
}

fn parse(data: &[u8]) -> Option<(Header, &[u8])> {
    let rest = data.strip_prefix(MAGIC)?;
    let len_bytes: [u8; 4] = rest.get(..4)?.try_into().ok()?;
    let header_len = u32::from_le_bytes(len_bytes) as usize;
    let header_bytes = rest.get(4..4 + header_len)?;
    let png = rest.get(4 + header_len..)?;
    let header = serde_json::from_slice(header_bytes).ok()?;
    Some((header, png))
}

/// Saves a freshly made thumbnail. Failures are ignored: the cache is best-effort.
pub fn store(path: &Path, kind: MediaKind, image: &ColorImage, meta: &MediaMeta) {
    let _ = try_store(path, kind, image, meta);
}

fn try_store(path: &Path, kind: MediaKind, image: &ColorImage, meta: &MediaMeta) -> Option<()> {
    use image::ImageEncoder;

    let dir = cache_dir()?;
    let source = Source::read(path, kind)?;
    let [width, height] = image.size;
    let rgba: Vec<u8> = image
        .pixels
        .iter()
        .flat_map(|pixel| pixel.to_srgba_unmultiplied())
        .collect();
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new_with_quality(
        &mut png,
        image::codecs::png::CompressionType::Fast,
        image::codecs::png::FilterType::Adaptive,
    )
    .write_image(
        &rgba,
        width as u32,
        height as u32,
        image::ExtendedColorType::Rgba8,
    )
    .ok()?;

    let header = serde_json::to_vec(&Header {
        version: CACHE_VERSION,
        source: source.path.clone(),
        kind: source.kind.clone(),
        len: source.len,
        modified_ns: source.modified_ns,
        dimensions: meta.dimensions,
        duration: meta.duration,
        has_audio: meta.has_audio,
    })
    .ok()?;

    let mut data = Vec::with_capacity(8 + header.len() + png.len());
    data.extend_from_slice(MAGIC);
    data.extend_from_slice(&(header.len() as u32).to_le_bytes());
    data.extend_from_slice(&header);
    data.extend_from_slice(&png);

    // Write to a unique temp file and rename, so readers never see a partial entry.
    let target = entry_path(dir, &source);
    let temp =
        target.with_extension(format!("tmp{:?}", thread::current().id()).replace(['(', ')'], ""));
    let mut file = fs::File::create(&temp).ok()?;
    if file.write_all(&data).is_err() {
        drop(file);
        let _ = fs::remove_file(&temp);
        return None;
    }
    drop(file);
    if fs::rename(&temp, &target).is_err() {
        let _ = fs::remove_file(&temp);
        return None;
    }
    Some(())
}

/// Trims the cache in the background when it has grown too large, oldest first.
pub fn spawn_prune() {
    thread::Builder::new()
        .name("lumen-thumb-prune".into())
        .spawn(|| {
            let _ = prune();
        })
        .ok();
}

fn prune() -> Option<()> {
    let dir = cache_dir()?;
    let mut entries = Vec::new();
    let mut total = 0u64;
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let path = entry.path();
        let is_thumb = path.extension().is_some_and(|ext| ext == "thumb");
        if !is_thumb {
            // Leftover temp file from an interrupted write.
            let _ = fs::remove_file(&path);
            continue;
        }
        total += metadata.len();
        let modified = metadata.modified().unwrap_or(UNIX_EPOCH);
        entries.push((modified, metadata.len(), path));
    }
    if total <= MAX_CACHE_BYTES {
        return Some(());
    }
    entries.sort_by_key(|(modified, _, _)| *modified);
    for (_, len, path) in entries {
        if total <= PRUNE_TARGET_BYTES {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total -= len;
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_round_trips() {
        let header = Header {
            version: CACHE_VERSION,
            source: "C:\\a.jpg".into(),
            kind: "Image".into(),
            len: 10,
            modified_ns: 5,
            dimensions: Some((4, 3)),
            duration: None,
            has_audio: false,
        };
        let json = serde_json::to_vec(&header).unwrap();
        let mut data = MAGIC.to_vec();
        data.extend_from_slice(&(json.len() as u32).to_le_bytes());
        data.extend_from_slice(&json);
        data.extend_from_slice(b"png");
        let (parsed, png) = parse(&data).unwrap();
        assert_eq!(parsed.dimensions, Some((4, 3)));
        assert_eq!(png, b"png");
        assert!(parse(b"junk").is_none());
    }
}
