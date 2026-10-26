use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Id, Layout, Margin, Order, Pos2, Rect,
    RichText, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Vec2,
};
use serde::{Deserialize, Serialize};

use crate::loader::{
    DetailImage, DetailLoader, DetailMessage, LoadedImage, PreviewImage, PreviewLoader,
    PreviewMessage, ThumbLoader, ThumbResult, ViewerImage, ViewerLoader, ViewerMessage,
};
use crate::media::{
    ffmpeg_path, format_bytes, format_duration, scan_folder, sort_items, truncate_middle,
    MediaItem, MediaKind, MediaMeta, SortMode,
};
use crate::theme;
use crate::video::VideoPlayer;
use crate::widgets::{self, Icon};

const MAX_THUMBS: usize = 720;

#[derive(Clone, Serialize, Deserialize)]
struct Settings {
    folder: Option<PathBuf>,
    sort: SortMode,
    recursive: bool,
    thumb_scale: f32,
    muted: bool,
    looping: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            folder: None,
            sort: SortMode::Name,
            recursive: false,
            thumb_scale: 1.0,
            muted: false,
            looping: false,
        }
    }
}

struct Toast {
    message: String,
    error: bool,
    born: Instant,
}

struct ThumbEntry {
    texture: TextureHandle,
    used: u64,
}

struct ThumbCache {
    entries: HashMap<PathBuf, ThumbEntry>,
    tick: u64,
    max: usize,
}

impl ThumbCache {
    fn new(max: usize) -> Self {
        Self {
            entries: HashMap::new(),
            tick: 0,
            max,
        }
    }

    fn get(&mut self, path: &Path) -> Option<TextureHandle> {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let entry = self.entries.get_mut(path)?;
        entry.used = tick;
        Some(entry.texture.clone())
    }

    fn insert(&mut self, path: PathBuf, image: egui::ColorImage, ctx: &egui::Context) {
        let texture = ctx.load_texture(
            format!("thumb:{}", path.display()),
            image,
            TextureOptions::LINEAR,
        );
        self.tick = self.tick.wrapping_add(1);
        self.entries.insert(
            path,
            ThumbEntry {
                texture,
                used: self.tick,
            },
        );
    }

    fn evict(&mut self, visible: &HashSet<PathBuf>) {
        if self.entries.len() <= self.max {
            return;
        }
        let mut candidates: Vec<(PathBuf, u64)> = self
            .entries
            .iter()
            .filter(|(path, _)| !visible.contains(*path))
            .map(|(path, entry)| (path.clone(), entry.used))
            .collect();
        candidates.sort_by_key(|(_, used)| *used);
        let target = (self.max as f32 * 0.9) as usize;
        for (path, _) in candidates {
            if self.entries.len() <= target {
                break;
            }
            self.entries.remove(&path);
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
    }
}

enum ViewState {
    Loading {
        generation: u64,
    },
    Image {
        loaded: LoadedImage,
        texture: Option<TextureHandle>,
        frame_index: usize,
        frame_started: Instant,
        paused: bool,
        texture_frame: usize,
    },
    Video(VideoPlayer),
    Error(String),
}

struct DetailTextureTile {
    texture: TextureHandle,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

struct DetailTexture {
    width: u32,
    height: u32,
    tiles: Vec<DetailTextureTile>,
}

enum DetailState {
    None,
    Loading(u64),
    Ready(DetailTexture),
    Failed,
}

struct PreviewEntry {
    texture: TextureHandle,
    image: egui::ColorImage,
    source_size: (u32, u32),
}

struct Viewer {
    path: PathBuf,
    kind: MediaKind,
    source_size: (u32, u32),
    state: ViewState,
    zoom: f32,
    pan: Vec2,
    vertical: bool,
    detail: DetailState,
    carousel_offset: f32,
    carousel_target: f32,
}

pub struct GalleryApp {
    settings: Settings,
    folder: Option<PathBuf>,
    items: Vec<MediaItem>,
    filtered: Vec<usize>,
    cursor: usize,
    search: String,
    search_focused: bool,
    focus_search: bool,
    grid_cols: usize,
    scroll_to_cursor: bool,
    thumbs: ThumbCache,
    thumb_loader: ThumbLoader,
    thumb_generation: u64,
    failed_thumbs: HashSet<PathBuf>,
    metas: HashMap<PathBuf, MediaMeta>,
    viewer: Option<Viewer>,
    viewer_loader: ViewerLoader,
    viewer_generation: u64,
    detail_loader: DetailLoader,
    preview_loader: PreviewLoader,
    preview_generation: u64,
    previews: HashMap<PathBuf, PreviewEntry>,
    preview_pending: HashSet<PathBuf>,
    failed_previews: HashSet<PathBuf>,
    toast: Option<Toast>,
    error_banner: Option<String>,
    show_help: bool,
    fullscreen: bool,
}

impl GalleryApp {
    pub fn new(cc: &eframe::CreationContext<'_>, initial: Option<PathBuf>) -> Self {
        theme::install(&cc.egui_ctx);
        let settings = load_settings();
        let folder = initial.clone().or_else(|| settings.folder.clone());
        let mut app = Self {
            settings,
            folder: None,
            items: Vec::new(),
            filtered: Vec::new(),
            cursor: 0,
            search: String::new(),
            search_focused: false,
            focus_search: false,
            grid_cols: 4,
            scroll_to_cursor: false,
            thumbs: ThumbCache::new(MAX_THUMBS),
            thumb_loader: ThumbLoader::new(&cc.egui_ctx, 4),
            thumb_generation: 0,
            failed_thumbs: HashSet::new(),
            metas: HashMap::new(),
            viewer: None,
            viewer_loader: ViewerLoader::new(&cc.egui_ctx),
            viewer_generation: 0,
            detail_loader: DetailLoader::new(&cc.egui_ctx),
            preview_loader: PreviewLoader::new(&cc.egui_ctx),
            preview_generation: 0,
            previews: HashMap::new(),
            preview_pending: HashSet::new(),
            failed_previews: HashSet::new(),
            toast: None,
            error_banner: None,
            show_help: false,
            fullscreen: false,
        };

        if let Some(folder) = folder {
            app.open_path(folder, &cc.egui_ctx);
        }
        app
    }

    fn current_item(&self) -> Option<&MediaItem> {
        self.filtered
            .get(self.cursor)
            .and_then(|index| self.items.get(*index))
    }

    fn current_meta(&self) -> Option<MediaMeta> {
        self.current_item()
            .and_then(|item| self.metas.get(&item.path).cloned())
    }

    fn choose_folder(&mut self, ctx: &egui::Context) {
        let mut dialog = rfd::FileDialog::new().set_title("Open a media folder");
        if let Some(folder) = &self.folder {
            dialog = dialog.set_directory(folder);
        }
        if let Some(path) = dialog.pick_folder() {
            self.open_folder(path, ctx);
        }
    }

    fn open_path(&mut self, path: PathBuf, ctx: &egui::Context) {
        if !path.exists() {
            self.error_banner = Some(format!("{} does not exist.", path.display()));
            self.notify("That path does not exist.", true);
            return;
        }

        if path.is_file() {
            let focus = path.clone();
            let folder = path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| path.clone());
            self.open_folder(folder, ctx);
            if let Some(index) = self
                .filtered
                .iter()
                .position(|item_index| self.items[*item_index].path == focus)
            {
                self.cursor = index;
                self.scroll_to_cursor = true;
                self.open_viewer(ctx);
            }
        } else {
            self.open_folder(path, ctx);
        }
    }

    fn open_folder(&mut self, folder: PathBuf, ctx: &egui::Context) {
        let folder = if folder.is_file() {
            folder
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| folder.clone())
        } else {
            folder
        };

        self.folder = Some(folder.clone());
        self.settings.folder = Some(folder.clone());
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!(
            "Lumen Gallery — {}",
            folder.display()
        )));
        self.viewer = None;
        self.viewer_generation = self.viewer_generation.wrapping_add(1);
        self.clear_previews();
        self.thumb_generation = self.thumb_generation.wrapping_add(1);
        self.thumbs.clear();
        self.failed_thumbs.clear();
        self.metas.clear();
        self.cursor = 0;
        self.search.clear();
        self.error_banner = None;

        match scan_folder(&folder, self.settings.recursive) {
            Ok(mut items) => {
                sort_items(&mut items, self.settings.sort);
                self.items = items;
                if self.items.is_empty() {
                    self.notify("No supported media found in that folder.", false);
                }
            }
            Err(error) => {
                self.items.clear();
                self.error_banner = Some(error.to_string());
                self.notify("Could not read that folder.", true);
            }
        }

        self.rebuild_filtered();
        self.save_settings();
        ctx.request_repaint();
    }

    fn rescan(&mut self, ctx: &egui::Context) {
        let Some(folder) = self.folder.clone() else {
            return;
        };
        let selected = self.current_item().map(|item| item.path.clone());
        self.open_folder(folder, ctx);
        if let Some(path) = selected {
            if let Some(index) = self
                .filtered
                .iter()
                .position(|item_index| self.items[*item_index].path == path)
            {
                self.cursor = index;
                self.scroll_to_cursor = true;
            }
        }
    }

    fn rebuild_filtered(&mut self) {
        let needle = self.search.trim().to_ascii_lowercase();
        self.filtered = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                needle.is_empty() || item.name.to_ascii_lowercase().contains(&needle)
            })
            .map(|(index, _)| index)
            .collect();

        if self.filtered.is_empty() {
            self.cursor = 0;
        } else if self.cursor >= self.filtered.len() {
            self.cursor = self.filtered.len() - 1;
        }
        self.scroll_to_cursor = true;
    }

    fn clear_previews(&mut self) {
        self.preview_generation = self.preview_generation.wrapping_add(1);
        self.previews.clear();
        self.preview_pending.clear();
        self.failed_previews.clear();
    }

    fn open_viewer(&mut self, ctx: &egui::Context) {
        self.sync_viewer_prefs();
        let Some(item) = self.current_item().cloned() else {
            return;
        };

        self.clear_previews();
        self.viewer_generation = self.viewer_generation.wrapping_add(1);
        let generation = self.viewer_generation;

        let state = match item.kind {
            MediaKind::Video => {
                match VideoPlayer::new(&item.path, self.settings.muted, self.settings.looping) {
                    Ok(player) => {
                        self.metas.insert(
                            item.path.clone(),
                            MediaMeta {
                                dimensions: Some(player.dimensions()),
                                duration: Some(player.duration()),
                                has_audio: player.has_audio(),
                            },
                        );
                        ViewState::Video(player)
                    }
                    Err(error) => ViewState::Error(format!("{error:#}")),
                }
            }
            _ => {
                self.viewer_loader
                    .request(item.path.clone(), item.kind, generation);
                ViewState::Loading { generation }
            }
        };

        if let ViewState::Error(error) = &state {
            self.notify(error.clone(), true);
        }

        self.viewer = Some(Viewer {
            path: item.path,
            kind: item.kind,
            source_size: (0, 0),
            state,
            zoom: 1.0,
            pan: Vec2::ZERO,
            vertical: false,
            detail: DetailState::None,
            carousel_offset: 0.0,
            carousel_target: 0.0,
        });
        ctx.request_repaint();
    }

    fn close_viewer(&mut self) {
        self.sync_viewer_prefs();
        self.viewer = None;
        self.viewer_generation = self.viewer_generation.wrapping_add(1);
        self.clear_previews();
        self.save_settings();
    }

    fn sync_viewer_prefs(&mut self) {
        if let Some(viewer) = &self.viewer {
            if let ViewState::Video(player) = &viewer.state {
                self.settings.muted = player.muted();
                self.settings.looping = player.looping();
            }
        }
    }

    fn navigate_viewer(&mut self, delta: isize, ctx: &egui::Context) {
        if self.filtered.is_empty() {
            return;
        }
        if delta.abs() == 1 {
            if let Some(viewer) = &mut self.viewer {
                if viewer.vertical && matches!(viewer.state, ViewState::Image { .. }) {
                    viewer.carousel_target += delta as f32;
                    ctx.request_repaint();
                    return;
                }
            }
        }
        let target = (self.cursor as isize + delta)
            .clamp(0, self.filtered.len().saturating_sub(1) as isize) as usize;
        if target == self.cursor {
            return;
        }
        self.sync_viewer_prefs();
        self.cursor = target;
        self.scroll_to_cursor = true;
        self.open_viewer(ctx);
    }

    fn toggle_vertical(&mut self, ctx: &egui::Context) {
        let mut turning_off = false;
        let mut enabled = false;
        if let Some(viewer) = &mut self.viewer {
            if matches!(viewer.state, ViewState::Image { .. }) {
                viewer.vertical = !viewer.vertical;
                viewer.carousel_offset = 0.0;
                viewer.carousel_target = 0.0;
                enabled = viewer.vertical;
                turning_off = !viewer.vertical;
            }
        }
        if !enabled && !turning_off {
            return;
        }
        if turning_off {
            self.sync_state_from_preview(ctx);
        } else {
            self.ensure_vertical_previews();
        }
    }

    fn sync_state_from_preview(&mut self, ctx: &egui::Context) {
        let Some(item) = self.current_item().cloned() else {
            return;
        };
        if item.kind == MediaKind::Video {
            self.open_viewer(ctx);
            return;
        }
        let unchanged = self.viewer.as_ref().is_some_and(|viewer| {
            viewer.path == item.path && matches!(viewer.state, ViewState::Image { .. })
        });
        if unchanged {
            self.clear_previews();
            return;
        }
        let Some(entry) = self.previews.get(&item.path) else {
            let state_still_matches = self.viewer.as_ref().is_some_and(|viewer| {
                viewer.path == item.path && matches!(viewer.state, ViewState::Image { .. })
            });
            if state_still_matches {
                self.clear_previews();
            } else {
                self.open_viewer(ctx);
            }
            return;
        };

        let image = entry.image.clone();
        let texture = entry.texture.clone();
        let source_size = entry.source_size;
        let generation = self.viewer_generation;
        let needs_detail =
            item.kind == MediaKind::Image && (source_size.0 > 2560 || source_size.1 > 2560);

        if let Some(viewer) = &mut self.viewer {
            viewer.path = item.path.clone();
            viewer.kind = item.kind;
            viewer.state = ViewState::Image {
                loaded: LoadedImage::Static(image),
                texture: Some(texture),
                frame_index: 0,
                frame_started: Instant::now(),
                paused: false,
                texture_frame: 0,
            };
            viewer.source_size = source_size;
            viewer.detail = if needs_detail {
                DetailState::Loading(generation)
            } else {
                DetailState::None
            };
        }
        if needs_detail {
            self.detail_loader.request(item.path.clone(), generation);
        }
        self.clear_previews();
    }

    fn ensure_vertical_previews(&mut self) {
        if self.filtered.is_empty() {
            return;
        }
        let vertical = self
            .viewer
            .as_ref()
            .map(|viewer| viewer.vertical)
            .unwrap_or(false);
        if !vertical {
            return;
        }

        let count = self.filtered.len();
        let generation = self.preview_generation;
        let mut needed = HashSet::new();
        let mut requests = Vec::new();

        for delta in -2isize..=2 {
            let index = wrap_index(self.cursor as isize + delta, count);
            let item = &self.items[self.filtered[index]];
            needed.insert(item.path.clone());
            if !self.previews.contains_key(&item.path)
                && !self.preview_pending.contains(&item.path)
                && !self.failed_previews.contains(&item.path)
            {
                requests.push((item.path.clone(), item.kind));
            }
        }

        for (path, kind) in requests {
            self.preview_pending.insert(path.clone());
            self.preview_loader.request(path, kind, generation);
        }

        if self.previews.len() > 8 {
            self.previews.retain(|path, _| needed.contains(path));
        }
    }

    fn update_vertical_navigation(&mut self, ctx: &egui::Context) {
        if self.filtered.is_empty() {
            return;
        }
        let count = self.filtered.len();
        let mut new_cursor = self.cursor;

        if let Some(viewer) = &mut self.viewer {
            if !viewer.vertical || !matches!(viewer.state, ViewState::Image { .. }) {
                return;
            }

            let dt = ctx.input(|input| input.stable_dt).clamp(0.0, 0.05);
            let difference = viewer.carousel_target - viewer.carousel_offset;
            if difference.abs() > 0.0005 {
                let factor = 1.0 - (-20.0 * dt).exp();
                viewer.carousel_offset += difference * factor;
                ctx.request_repaint();
            } else {
                viewer.carousel_offset = viewer.carousel_target;
            }

            let count_f = count as f32;
            let cycles = (viewer.carousel_offset / count_f).trunc();
            if cycles.abs() >= 1.0 {
                let shift = cycles * count_f;
                viewer.carousel_offset -= shift;
                viewer.carousel_target -= shift;
            }

            new_cursor = wrap_index(viewer.carousel_offset.round() as isize, count);
        }

        if new_cursor != self.cursor {
            self.cursor = new_cursor;
            let path = self.current_item().map(|item| item.path.clone());
            let source_size = path
                .as_ref()
                .and_then(|path| self.previews.get(path))
                .map(|entry| entry.source_size);
            if let Some(viewer) = &mut self.viewer {
                if let Some(source_size) = source_size {
                    viewer.source_size = source_size;
                }
            }
            if let Some(path) = path {
                if let Some(entry) = self.previews.get(&path) {
                    let dims = entry.source_size;
                    let meta = self.metas.entry(path).or_default();
                    meta.dimensions = Some(dims);
                }
            }
        }

        self.ensure_vertical_previews();
    }

    fn navigate_grid(&mut self, delta: isize) {
        if self.filtered.is_empty() {
            return;
        }
        let target = (self.cursor as isize + delta)
            .clamp(0, self.filtered.len().saturating_sub(1) as isize) as usize;
        self.cursor = target;
        self.scroll_to_cursor = true;
    }

    fn goto_item(&mut self, index: usize, ctx: &egui::Context) {
        if self.filtered.is_empty() {
            return;
        }
        self.cursor = index.min(self.filtered.len() - 1);
        self.scroll_to_cursor = true;
        if self.viewer.is_some() {
            self.open_viewer(ctx);
        }
    }

    fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        self.fullscreen = !self.fullscreen;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
    }

    fn notify(&mut self, message: impl Into<String>, error: bool) {
        self.toast = Some(Toast {
            message: message.into(),
            error,
            born: Instant::now(),
        });
    }

    fn poll_workers(&mut self, ctx: &egui::Context) {
        let thumbs: Vec<ThumbResult> = self.thumb_loader.poll();
        for result in thumbs {
            if result.generation != self.thumb_generation {
                continue;
            }
            if let Some(meta) = result.meta {
                self.metas.insert(result.path.clone(), meta);
            }
            if let Some(image) = result.image {
                self.failed_thumbs.remove(&result.path);
                self.thumbs.insert(result.path, image, ctx);
            } else {
                self.failed_thumbs.insert(result.path);
            }
        }

        let messages = self.viewer_loader.poll();
        for message in messages {
            let ViewerMessage::Loaded {
                path,
                generation,
                result,
            } = message;

            let matches = self.viewer.as_ref().is_some_and(|viewer| {
                viewer.path == path
                    && matches!(&viewer.state, ViewState::Loading { generation: current } if *current == generation)
            });
            if !matches {
                continue;
            }

            match result {
                Ok(viewer_image) => {
                    let ViewerImage {
                        image: loaded,
                        source_size,
                    } = viewer_image;
                    let mut detail_request = None;
                    let mut installed_meta = None;

                    if let Some(viewer) = &mut self.viewer {
                        let animated = loaded.is_animated();
                        let photo = viewer.kind == MediaKind::Image;
                        let needs_detail =
                            photo && !animated && (source_size.0 > 2560 || source_size.1 > 2560);

                        viewer.state = ViewState::Image {
                            loaded,
                            texture: None,
                            frame_index: 0,
                            frame_started: Instant::now(),
                            paused: false,
                            texture_frame: usize::MAX,
                        };
                        viewer.source_size = source_size;
                        viewer.zoom = 1.0;
                        viewer.pan = Vec2::ZERO;
                        viewer.carousel_offset = 0.0;
                        viewer.carousel_target = 0.0;
                        viewer.detail = if needs_detail {
                            DetailState::Loading(generation)
                        } else {
                            DetailState::None
                        };

                        if needs_detail {
                            detail_request = Some((viewer.path.clone(), generation));
                        }
                        installed_meta = Some((viewer.path.clone(), source_size));
                    }

                    if let Some((path, source_size)) = installed_meta {
                        self.metas.insert(
                            path,
                            MediaMeta {
                                dimensions: Some(source_size),
                                duration: None,
                                has_audio: false,
                            },
                        );
                    }
                    if let Some((path, generation)) = detail_request {
                        self.detail_loader.request(path, generation);
                    }
                }
                Err(error) => {
                    if let Some(viewer) = &mut self.viewer {
                        viewer.state = ViewState::Error(error.clone());
                    }
                    self.notify(error, true);
                }
            }
        }

        let detail_messages = self.detail_loader.poll();
        for message in detail_messages {
            let DetailMessage::Loaded {
                path,
                generation,
                result,
            } = message;
            let matches = self.viewer.as_ref().is_some_and(|viewer| {
                viewer.path == path
                    && matches!(&viewer.detail, DetailState::Loading(current) if *current == generation)
            });
            if !matches {
                continue;
            }

            match result {
                Ok(detail) => {
                    let DetailImage {
                        width,
                        height,
                        tiles,
                    } = detail;
                    let mut texture_tiles = Vec::with_capacity(tiles.len());
                    for tile in tiles {
                        let texture = ctx.load_texture(
                            format!("detail:{}:{}:{}", path.display(), tile.x, tile.y),
                            tile.image,
                            TextureOptions::LINEAR,
                        );
                        texture_tiles.push(DetailTextureTile {
                            texture,
                            x: tile.x,
                            y: tile.y,
                            width: tile.width,
                            height: tile.height,
                        });
                    }
                    if let Some(viewer) = &mut self.viewer {
                        viewer.detail = DetailState::Ready(DetailTexture {
                            width,
                            height,
                            tiles: texture_tiles,
                        });
                    }
                }
                Err(_) => {
                    if let Some(viewer) = &mut self.viewer {
                        viewer.detail = DetailState::Failed;
                    }
                }
            }
        }

        let preview_messages = self.preview_loader.poll();
        for message in preview_messages {
            let PreviewMessage::Loaded {
                path,
                generation,
                result,
            } = message;
            if generation != self.preview_generation {
                continue;
            }
            self.preview_pending.remove(&path);
            match result {
                Ok(PreviewImage { image, source_size }) => {
                    let texture = ctx.load_texture(
                        format!("preview:{}", path.display()),
                        image.clone(),
                        TextureOptions::LINEAR,
                    );
                    self.previews.insert(
                        path.clone(),
                        PreviewEntry {
                            texture,
                            image,
                            source_size,
                        },
                    );
                    let meta = self.metas.entry(path).or_default();
                    meta.dimensions = Some(source_size);
                }
                Err(_) => {
                    self.failed_previews.insert(path);
                }
            }
        }
    }

    fn update_viewer_state(&mut self, ctx: &egui::Context) {
        let Some(viewer) = &mut self.viewer else {
            return;
        };
        let path = viewer.path.clone();

        match &mut viewer.state {
            ViewState::Video(player) => player.update(ctx),
            ViewState::Image {
                loaded,
                texture,
                frame_index,
                frame_started,
                paused,
                texture_frame,
            } => {
                let animated = loaded.is_animated();
                let frame_count = loaded.frame_count().max(1);

                if animated && !*paused {
                    if frame_started.elapsed().as_secs_f32() >= loaded.delay(*frame_index) {
                        *frame_index = (*frame_index + 1) % frame_count;
                        *frame_started = Instant::now();
                    }
                    ctx.request_repaint_after(Duration::from_millis(16));
                }

                if *texture_frame != *frame_index || texture.is_none() {
                    if let Some(image) = loaded.frame(*frame_index) {
                        let image = image.clone();
                        if let Some(texture) = texture.as_mut() {
                            texture.set(image, TextureOptions::LINEAR);
                        } else {
                            *texture = Some(ctx.load_texture(
                                format!("viewer:{}", path.display()),
                                image,
                                TextureOptions::LINEAR,
                            ));
                        }
                        *texture_frame = *frame_index;
                    }
                }
            }
            ViewState::Loading { .. } | ViewState::Error(_) => {}
        }
    }

    fn handle_drop(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|input| input.raw.dropped_files.clone());
        if let Some(path) = dropped.into_iter().find_map(|file| file.path) {
            self.open_path(path, ctx);
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let ctrl = ctx.input(|input| input.modifiers.ctrl);
        let shift = ctx.input(|input| input.modifiers.shift);

        if ctrl && ctx.input(|input| input.key_pressed(egui::Key::O)) {
            self.choose_folder(ctx);
            return;
        }
        if ctrl && ctx.input(|input| input.key_pressed(egui::Key::F)) {
            self.focus_search = true;
        }
        if ctx.input(|input| input.key_pressed(egui::Key::F11)) {
            self.toggle_fullscreen(ctx);
        }
        if ctx.input(|input| input.key_pressed(egui::Key::F1)) {
            self.show_help = !self.show_help;
        }

        if ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
            if self.show_help {
                self.show_help = false;
                return;
            }
            if self.viewer.is_some() {
                self.close_viewer();
                return;
            }
            if self.fullscreen {
                self.toggle_fullscreen(ctx);
                return;
            }
            if !self.search.is_empty() {
                self.search.clear();
                self.rebuild_filtered();
            }
        }

        if self.show_help {
            return;
        }

        if self.search_focused {
            if ctx.input(|input| input.key_pressed(egui::Key::Enter)) && !self.filtered.is_empty() {
                self.cursor = 0;
                self.open_viewer(ctx);
            }
            return;
        }

        if self.viewer.is_some() {
            self.handle_viewer_shortcuts(ctx, shift);
        } else {
            self.handle_grid_shortcuts(ctx);
        }
    }

    fn handle_viewer_shortcuts(&mut self, ctx: &egui::Context, shift: bool) {
        let mut navigation = 0isize;
        if ctx.input(|input| input.key_pressed(egui::Key::ArrowLeft)) {
            navigation = -1;
        }
        if ctx.input(|input| input.key_pressed(egui::Key::ArrowRight)) {
            navigation = 1;
        }
        if ctx.input(|input| input.key_pressed(egui::Key::Home)) {
            navigation = -(self.cursor as isize);
        }
        if ctx.input(|input| input.key_pressed(egui::Key::End)) && !self.filtered.is_empty() {
            navigation = self.filtered.len() as isize - 1 - self.cursor as isize;
        }

        let space = ctx.input(|input| input.key_pressed(egui::Key::Space));
        let p_key = ctx.input(|input| input.key_pressed(egui::Key::P));
        let up = ctx.input(|input| input.key_pressed(egui::Key::ArrowUp));
        let down = ctx.input(|input| input.key_pressed(egui::Key::ArrowDown));
        let page_up = ctx.input(|input| input.key_pressed(egui::Key::PageUp));
        let page_down = ctx.input(|input| input.key_pressed(egui::Key::PageDown));
        let toggle_vertical = ctx.input(|input| input.key_pressed(egui::Key::V));
        let mut toggle_vertical_requested = false;

        if let Some(viewer) = &mut self.viewer {
            match &mut viewer.state {
                ViewState::Video(player) => {
                    if space || ctx.input(|input| input.key_pressed(egui::Key::K)) {
                        player.toggle_play();
                    }
                    if ctx.input(|input| input.key_pressed(egui::Key::J)) {
                        player.seek_by(if shift { -60.0 } else { -10.0 });
                    }
                    if ctx.input(|input| input.key_pressed(egui::Key::L)) {
                        player.seek_by(if shift { 60.0 } else { 10.0 });
                    }
                    if ctx.input(|input| input.key_pressed(egui::Key::M)) {
                        player.toggle_mute();
                    }
                    if ctx.input(|input| input.key_pressed(egui::Key::R)) {
                        player.toggle_loop();
                    }
                    if ctx.input(|input| input.key_pressed(egui::Key::Comma)) {
                        if player.playing() {
                            player.toggle_play();
                        }
                        player.seek_by(-1.0 / 30.0);
                    }
                    if ctx.input(|input| input.key_pressed(egui::Key::Period)) {
                        if player.playing() {
                            player.toggle_play();
                        }
                        player.seek_by(1.0 / 30.0);
                    }
                }
                ViewState::Image { loaded, paused, .. } => {
                    if space || p_key {
                        if loaded.is_animated() {
                            *paused = !*paused;
                        } else if space {
                            navigation = 1;
                        }
                    }
                    if toggle_vertical {
                        toggle_vertical_requested = true;
                    }
                    if viewer.vertical {
                        // Match one mouse-wheel notch (about 0.15 page here).
                        let step = if page_up || page_down { 1.0 } else { 0.15 };
                        if up || page_up {
                            viewer.carousel_target -= step;
                        }
                        if down || page_down {
                            viewer.carousel_target += step;
                        }
                    } else {
                        let step = if page_up || page_down { 420.0 } else { 76.0 };
                        if viewer.zoom > 1.001 {
                            // Arrow keys scroll the viewport: Down reveals content below.
                            if up || page_up {
                                viewer.pan.y += step;
                            }
                            if down || page_down {
                                viewer.pan.y -= step;
                            }
                        }
                    }
                    if ctx.input(|input| input.key_pressed(egui::Key::Plus)) {
                        viewer.zoom = (viewer.zoom * 1.15).clamp(0.5, 8.0);
                    }
                    if ctx.input(|input| input.key_pressed(egui::Key::Minus)) {
                        viewer.zoom = (viewer.zoom / 1.15).clamp(0.5, 8.0);
                    }
                    if ctx.input(|input| input.key_pressed(egui::Key::Num0)) {
                        viewer.zoom = 1.0;
                        viewer.pan = Vec2::ZERO;
                    }
                }
                _ => {}
            }
        }

        if ctx.input(|input| input.key_pressed(egui::Key::M))
            || ctx.input(|input| input.key_pressed(egui::Key::R))
        {
            self.sync_viewer_prefs();
            self.save_settings();
        }

        if toggle_vertical_requested {
            self.toggle_vertical(ctx);
            return;
        }

        if navigation != 0 {
            self.navigate_viewer(navigation, ctx);
        }
    }

    fn handle_grid_shortcuts(&mut self, ctx: &egui::Context) {
        let cols = self.grid_cols.max(1) as isize;
        if ctx.input(|input| input.key_pressed(egui::Key::ArrowLeft)) {
            self.navigate_grid(-1);
        }
        if ctx.input(|input| input.key_pressed(egui::Key::ArrowRight)) {
            self.navigate_grid(1);
        }
        if ctx.input(|input| input.key_pressed(egui::Key::ArrowUp)) {
            self.navigate_grid(-cols);
        }
        if ctx.input(|input| input.key_pressed(egui::Key::ArrowDown)) {
            self.navigate_grid(cols);
        }
        if ctx.input(|input| input.key_pressed(egui::Key::PageUp)) {
            self.navigate_grid(-cols * 3);
        }
        if ctx.input(|input| input.key_pressed(egui::Key::PageDown)) {
            self.navigate_grid(cols * 3);
        }
        if ctx.input(|input| input.key_pressed(egui::Key::Home)) {
            self.goto_item(0, ctx);
        }
        if ctx.input(|input| input.key_pressed(egui::Key::End)) && !self.filtered.is_empty() {
            self.goto_item(self.filtered.len() - 1, ctx);
        }
        if (ctx.input(|input| input.key_pressed(egui::Key::Enter))
            || ctx.input(|input| input.key_pressed(egui::Key::Space)))
            && !self.filtered.is_empty()
        {
            self.open_viewer(ctx);
        }
    }

    fn ui_top_bar(&mut self, ctx: &egui::Context) {
        let mut open_folder = false;
        let mut search_changed = false;
        let mut new_sort = None;
        let mut toggle_help = false;
        let mut toggle_fs = false;

        egui::TopBottomPanel::top("library_top")
            .exact_height(76.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_SOFT)
                    .inner_margin(Margin::symmetric(22, 0))
                    .stroke(Stroke::new(1.0_f32, theme::LINE_SOFT)),
            )
            .show(ctx, |ui| {
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    paint_logo(ui, 36.0);
                    ui.add_space(2.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.label(
                            RichText::new("LUMEN")
                                .size(15.0)
                                .strong()
                                .color(theme::TEXT),
                        );
                        ui.label(RichText::new("GALLERY").size(8.5).color(theme::ACCENT));
                    });

                    ui.add_space(16.0);
                    let (line_rect, _) =
                        ui.allocate_exact_size(Vec2::new(1.0, 26.0), Sense::hover());
                    ui.painter()
                        .rect_filled(line_rect, CornerRadius::ZERO, theme::LINE);

                    ui.add_space(8.0);
                    let folder_label = self
                        .folder
                        .as_ref()
                        .and_then(|folder| folder.file_name())
                        .and_then(|name| name.to_str())
                        .map(str::to_owned)
                        .unwrap_or_else(|| "Open folder".to_owned());
                    if folder_button(ui, &folder_label).clicked() {
                        open_folder = true;
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::icon_button(
                            ui,
                            Icon::Fullscreen,
                            32.0,
                            "Fullscreen (F11)",
                            false,
                        )
                        .clicked()
                        {
                            toggle_fs = true;
                        }
                        if widgets::icon_button(
                            ui,
                            Icon::Info,
                            32.0,
                            "Keyboard shortcuts (F1)",
                            false,
                        )
                        .clicked()
                        {
                            toggle_help = true;
                        }

                        let mut selected = self.settings.sort;
                        egui::ComboBox::from_id_salt("sort_combo")
                            .width(94.0)
                            .selected_text(
                                RichText::new(selected.label())
                                    .size(12.5)
                                    .color(theme::TEXT_DIM),
                            )
                            .show_ui(ui, |ui| {
                                for mode in SortMode::ALL {
                                    if ui
                                        .selectable_value(&mut selected, mode, mode.label())
                                        .clicked()
                                    {
                                        new_sort = Some(mode);
                                    }
                                }
                            });

                        let search = egui::Frame::new()
                            .fill(theme::INPUT)
                            .stroke(Stroke::new(1.0_f32, theme::LINE))
                            .corner_radius(CornerRadius::same(9))
                            .inner_margin(Margin::symmetric(10, 5))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    let (icon_rect, _) = ui
                                        .allocate_exact_size(Vec2::new(15.0, 15.0), Sense::hover());
                                    widgets::paint_icon(
                                        ui.painter(),
                                        icon_rect,
                                        Icon::Search,
                                        theme::TEXT_FAINT,
                                        1.4,
                                    );
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.search)
                                            .frame(false)
                                            .hint_text("Search")
                                            .desired_width(168.0),
                                    )
                                })
                                .inner
                            });
                        let response = search.inner;
                        if response.changed() {
                            search_changed = true;
                        }
                        if self.focus_search {
                            response.request_focus();
                            self.focus_search = false;
                        }
                        self.search_focused = response.has_focus();

                        let count = self.filtered.len();
                        ui.label(
                            RichText::new(format!("{count}"))
                                .size(12.0)
                                .color(theme::TEXT_FAINT),
                        );
                    });
                });
            });

        if open_folder {
            self.choose_folder(ctx);
        }
        if let Some(mode) = new_sort {
            self.settings.sort = mode;
            sort_items(&mut self.items, mode);
            self.rebuild_filtered();
            self.save_settings();
        }
        if search_changed {
            self.rebuild_filtered();
        }
        if toggle_help {
            self.show_help = !self.show_help;
        }
        if toggle_fs {
            self.toggle_fullscreen(ctx);
        }
    }

    fn ui_bottom_bar(&mut self, ctx: &egui::Context) {
        let mut recursive_changed = false;

        egui::TopBottomPanel::bottom("library_bottom")
            .exact_height(40.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_SOFT)
                    .inner_margin(Margin::symmetric(22, 0))
                    .stroke(Stroke::new(1.0_f32, theme::LINE_SOFT)),
            )
            .show(ctx, |ui| {
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    if let Some(folder) = &self.folder {
                        let text = truncate_middle(&folder.display().to_string(), 70);
                        ui.label(RichText::new(text).size(11.0).color(theme::TEXT_FAINT));
                    }

                    let videos = self.items.iter().any(|item| item.kind.is_video());
                    if videos && ffmpeg_path().is_none() {
                        ui.label(
                            RichText::new("FFmpeg missing — video playback unavailable")
                                .size(11.0)
                                .color(theme::DANGER),
                        );
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .checkbox(&mut self.settings.recursive, "Subfolders")
                            .changed()
                        {
                            recursive_changed = true;
                        }
                        ui.add(
                            egui::Slider::new(&mut self.settings.thumb_scale, 0.75..=1.45)
                                .show_value(false),
                        )
                        .on_hover_text("Thumbnail size");
                        ui.label(RichText::new("Size").size(10.5).color(theme::TEXT_FAINT));
                        ui.label(
                            RichText::new("← → navigate   Enter open   F1 help")
                                .size(10.5)
                                .color(theme::TEXT_FAINT),
                        );
                    });
                });
            });

        if recursive_changed {
            self.rescan(ctx);
        }
    }

    fn ui_central_library(&mut self, ctx: &egui::Context) {
        let mut open_folder = false;

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme::BG)
                    .inner_margin(Margin::same(0)),
            )
            .show(ctx, |ui| {
                if let Some(error) = self.error_banner.clone() {
                    egui::Frame::new()
                        .fill(Color32::from_rgb(42, 23, 23))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(94, 42, 42)))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::symmetric(14, 10))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(error)
                                        .size(12.0)
                                        .color(Color32::from_rgb(245, 178, 172)),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if widgets::icon_button(ui, Icon::Close, 24.0, "Dismiss", false)
                                        .clicked()
                                    {
                                        self.error_banner = None;
                                    }
                                });
                            });
                        });
                    ui.add_space(10.0);
                }

                if self.folder.is_none() {
                    if welcome_screen(ui, true) {
                        open_folder = true;
                    }
                } else if self.items.is_empty() {
                    if welcome_screen(ui, false) {
                        open_folder = true;
                    }
                } else if self.filtered.is_empty() {
                    empty_search(ui, &self.search);
                    if let Some(clear) = clear_search_response(ui) {
                        if clear {
                            self.search.clear();
                            self.rebuild_filtered();
                        }
                    }
                } else {
                    self.ui_grid(ctx, ui);
                }
            });

        if open_folder {
            self.choose_folder(ctx);
        }
    }

    fn ui_grid(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let width = ui.available_width();
        let padding = 26.0;
        let gap = 16.0;
        let base = 232.0 * self.settings.thumb_scale.clamp(0.75, 1.45);
        let cols = (((width - padding * 2.0 - gap) / (base + gap)).floor() as usize).max(1);
        let tile_w = (width - padding * 2.0 - gap * (cols.saturating_sub(1) as f32)) / cols as f32;
        let tile_h = (tile_w * 0.63 + 64.0).max(160.0);
        let rows = self.filtered.len().div_ceil(cols);
        let total_height =
            padding * 2.0 + rows as f32 * tile_h + gap * rows.saturating_sub(1) as f32;
        self.grid_cols = cols;

        let mut select = None;
        let mut open = None;
        let mut visible = HashSet::new();
        let cursor = self.cursor;

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show_viewport(ui, |ui, viewport| {
                // `viewport` is relative to the content, while `content_rect` is in
                // screen space. Keep the culling math in content coordinates.
                let (content_rect, _) = ui.allocate_exact_size(
                    Vec2::new(width, total_height.max(viewport.height())),
                    Sense::hover(),
                );
                let origin = content_rect.min;

                if self.scroll_to_cursor && !self.filtered.is_empty() {
                    let row = cursor / cols;
                    let col = cursor % cols;
                    let selected = Rect::from_min_size(
                        Pos2::new(
                            origin.x + padding + col as f32 * (tile_w + gap),
                            origin.y + padding + row as f32 * (tile_h + gap),
                        ),
                        Vec2::new(tile_w, tile_h),
                    );
                    ui.scroll_to_rect(selected, Some(Align::Center));
                }

                let row_pitch = tile_h + gap;
                let start_row = (((viewport.top() - padding) / row_pitch).floor().max(0.0)
                    as usize)
                    .saturating_sub(1);
                let end_row =
                    ((((viewport.bottom() - padding) / row_pitch).ceil().max(0.0) as usize) + 2)
                        .min(rows);

                for row in start_row..end_row {
                    for col in 0..cols {
                        let index = row * cols + col;
                        if index >= self.filtered.len() {
                            break;
                        }
                        let item = self.items[self.filtered[index]].clone();
                        let rect = Rect::from_min_size(
                            Pos2::new(
                                origin.x + padding + col as f32 * (tile_w + gap),
                                origin.y + padding + row as f32 * (tile_h + gap),
                            ),
                            Vec2::new(tile_w, tile_h),
                        );

                        let texture = self.thumbs.get(&item.path);
                        if texture.is_none() && !self.failed_thumbs.contains(&item.path) {
                            self.thumb_loader.request(
                                item.path.clone(),
                                item.kind,
                                self.thumb_generation,
                            );
                        }
                        let meta = self.metas.get(&item.path).cloned();
                        let selected = index == cursor;
                        let failed = self.failed_thumbs.contains(&item.path);

                        let response = draw_card(
                            ui,
                            rect,
                            &item,
                            texture.as_ref(),
                            meta.as_ref(),
                            selected,
                            failed,
                        );
                        visible.insert(item.path.clone());

                        if response.double_clicked() {
                            open = Some(index);
                        } else if response.clicked() {
                            select = Some(index);
                        }
                    }
                }
            });

        self.scroll_to_cursor = false;
        self.thumbs.evict(&visible);

        if let Some(index) = select {
            self.cursor = index;
        }
        if let Some(index) = open {
            self.cursor = index;
            self.open_viewer(ctx);
        }
    }

    fn ui_viewer(&mut self, ctx: &egui::Context) {
        if self.ui_viewer_top(ctx) {
            return;
        }
        self.ui_viewer_bottom(ctx);
        self.ui_viewer_media(ctx);
    }

    fn ui_viewer_top(&mut self, ctx: &egui::Context) -> bool {
        let mut close = false;
        let mut help = false;
        let mut fullscreen = false;

        let item = self.current_item().cloned();
        let index_label = format!("{} / {}", self.cursor + 1, self.filtered.len().max(1));
        let title = item
            .as_ref()
            .map(|item| item.name.clone())
            .unwrap_or_else(|| "Media".to_owned());
        let subtitle = if let Some(item) = &item {
            let meta = self.metas.get(&item.path);
            meta_subtitle(item, meta)
        } else {
            String::new()
        };

        egui::TopBottomPanel::top("viewer_top")
            .exact_height(70.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_SOFT)
                    .inner_margin(Margin::symmetric(20, 0))
                    .stroke(Stroke::new(1.0_f32, theme::LINE_SOFT)),
            )
            .show(ctx, |ui| {
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    if widgets::icon_button(
                        ui,
                        Icon::ChevronLeft,
                        38.0,
                        "Back to gallery (Esc)",
                        false,
                    )
                    .clicked()
                    {
                        close = true;
                    }
                    ui.add_space(4.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(
                            RichText::new(truncate_middle(&title, 74))
                                .size(15.0)
                                .strong()
                                .color(theme::TEXT),
                        );
                        ui.label(
                            RichText::new(truncate_middle(&subtitle, 92))
                                .size(11.0)
                                .color(theme::TEXT_FAINT),
                        );
                    });

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::icon_button(ui, Icon::Close, 36.0, "Close (Esc)", false)
                            .clicked()
                        {
                            close = true;
                        }
                        if widgets::icon_button(
                            ui,
                            Icon::Fullscreen,
                            34.0,
                            "Fullscreen (F11)",
                            false,
                        )
                        .clicked()
                        {
                            fullscreen = true;
                        }
                        if widgets::icon_button(
                            ui,
                            Icon::Info,
                            34.0,
                            "Keyboard shortcuts (F1)",
                            false,
                        )
                        .clicked()
                        {
                            help = true;
                        }
                        ui.label(RichText::new(index_label).size(12.0).color(theme::TEXT_DIM));
                    });
                });
            });

        if fullscreen {
            self.toggle_fullscreen(ctx);
        }
        if help {
            self.show_help = true;
        }
        if close {
            self.close_viewer();
            return true;
        }
        false
    }

    fn ui_viewer_bottom(&mut self, ctx: &egui::Context) {
        let Some(viewer) = &self.viewer else {
            return;
        };
        let height = match &viewer.state {
            ViewState::Video(_) => 118.0,
            ViewState::Image { .. } => 74.0,
            ViewState::Loading { .. } | ViewState::Error(_) => return,
        };
        let image_item = self.current_item().cloned();
        let image_meta = self.current_meta();

        let mut prefs_changed = false;
        let mut vertical_toggle = false;

        egui::TopBottomPanel::bottom("viewer_controls")
            .exact_height(height)
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_SOFT)
                    .inner_margin(Margin::symmetric(22, 8))
                    .stroke(Stroke::new(1.0_f32, theme::LINE_SOFT)),
            )
            .show(ctx, |ui| {
                let Some(viewer) = &mut self.viewer else {
                    return;
                };
                match &mut viewer.state {
                    ViewState::Video(player) => {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format_duration(player.position()))
                                    .size(11.5)
                                    .monospace()
                                    .color(theme::TEXT_DIM),
                            );
                            let bar_width = (ui.available_width() - 122.0).max(100.0);
                            let seek = widgets::seek_bar(
                                ui,
                                bar_width,
                                player.position(),
                                player.duration(),
                            );
                            if let Some(target) = seek.target {
                                player.seek_to(target);
                            }
                            ui.label(
                                RichText::new(format_duration(player.duration()))
                                    .size(11.5)
                                    .monospace()
                                    .color(theme::TEXT_FAINT),
                            );
                        });

                        ui.horizontal(|ui| {
                            let icon = if player.playing() {
                                Icon::Pause
                            } else {
                                Icon::Play
                            };
                            if widgets::icon_button(
                                ui,
                                icon,
                                40.0,
                                if player.playing() {
                                    "Pause (Space)"
                                } else {
                                    "Play (Space)"
                                },
                                false,
                            )
                            .clicked()
                            {
                                player.toggle_play();
                            }

                            if compact_button(ui, "−30")
                                .on_hover_text("Back 30 seconds")
                                .clicked()
                            {
                                player.seek_by(-30.0);
                            }
                            if compact_button(ui, "−10")
                                .on_hover_text("Back 10 seconds (J)")
                                .clicked()
                            {
                                player.seek_by(-10.0);
                            }
                            if compact_button(ui, "+10")
                                .on_hover_text("Forward 10 seconds (L)")
                                .clicked()
                            {
                                player.seek_by(10.0);
                            }
                            if compact_button(ui, "+30")
                                .on_hover_text("Forward 30 seconds")
                                .clicked()
                            {
                                player.seek_by(30.0);
                            }

                            ui.add_space(12.0);
                            if widgets::pill(ui, "Loop", player.looping()).clicked() {
                                player.toggle_loop();
                                prefs_changed = true;
                            }

                            let mute_icon = if player.muted() || !player.has_audio() {
                                Icon::VolumeOff
                            } else {
                                Icon::VolumeOn
                            };
                            let mute_tooltip = if !player.has_audio() {
                                "No audio track"
                            } else if player.muted() {
                                "Unmute (M)"
                            } else {
                                "Mute (M)"
                            };
                            if widgets::icon_button(
                                ui,
                                mute_icon,
                                36.0,
                                mute_tooltip,
                                player.muted(),
                            )
                            .clicked()
                                && player.has_audio()
                            {
                                player.toggle_mute();
                                prefs_changed = true;
                            }

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if let Some(error) = player.audio_error() {
                                    ui.label(
                                        RichText::new(truncate_middle(error, 46))
                                            .size(10.5)
                                            .color(theme::DANGER),
                                    )
                                    .on_hover_text(error);
                                } else if player.has_audio() {
                                    ui.label(
                                        RichText::new("audio").size(10.0).color(theme::TEXT_FAINT),
                                    );
                                } else {
                                    ui.label(
                                        RichText::new("no audio")
                                            .size(10.0)
                                            .color(theme::TEXT_FAINT),
                                    );
                                }
                            });
                        });
                    }
                    ViewState::Image {
                        loaded,
                        paused,
                        frame_index,
                        ..
                    } => {
                        ui.horizontal(|ui| {
                            if let Some(item) = &image_item {
                                ui.label(
                                    RichText::new(item.extension.clone())
                                        .size(10.5)
                                        .color(theme::TEXT_FAINT),
                                );
                                if let Some(meta) = &image_meta {
                                    if let Some((w, h)) = meta.dimensions {
                                        ui.label(
                                            RichText::new(format!("{w} × {h}"))
                                                .size(11.0)
                                                .color(theme::TEXT_DIM),
                                        );
                                    }
                                }
                                ui.label(
                                    RichText::new(format_bytes(item.size))
                                        .size(10.5)
                                        .color(theme::TEXT_FAINT),
                                );
                            }

                            let frame_count = loaded.frame_count();
                            if loaded.is_animated() && !viewer.vertical {
                                let icon = if *paused { Icon::Play } else { Icon::Pause };
                                if widgets::icon_button(
                                    ui,
                                    icon,
                                    32.0,
                                    if *paused {
                                        "Play animation (P)"
                                    } else {
                                        "Pause animation (P)"
                                    },
                                    false,
                                )
                                .clicked()
                                {
                                    *paused = !*paused;
                                }
                                ui.label(
                                    RichText::new(format!(
                                        "frame {} / {}",
                                        *frame_index + 1,
                                        frame_count
                                    ))
                                    .size(10.5)
                                    .color(theme::TEXT_FAINT),
                                );
                            }

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if widgets::pill(ui, "Vertical", viewer.vertical).clicked() {
                                    vertical_toggle = true;
                                }
                                if viewer.vertical {
                                    ui.label(
                                        RichText::new("infinite · wheel / ↑↓")
                                            .size(10.0)
                                            .color(theme::TEXT_FAINT),
                                    );
                                }
                                if compact_button(ui, "Reset")
                                    .on_hover_text("Reset zoom (0)")
                                    .clicked()
                                {
                                    viewer.zoom = 1.0;
                                    viewer.pan = Vec2::ZERO;
                                }
                                if compact_button(ui, "+").clicked() {
                                    viewer.zoom = (viewer.zoom * 1.15).clamp(0.5, 8.0);
                                }
                                ui.label(
                                    RichText::new(format!("{:.0}%", viewer.zoom * 100.0))
                                        .size(11.0)
                                        .color(theme::TEXT_DIM),
                                );
                                if compact_button(ui, "−").clicked() {
                                    viewer.zoom = (viewer.zoom / 1.15).clamp(0.5, 8.0);
                                }
                            });
                        });
                    }
                    ViewState::Loading { .. } | ViewState::Error(_) => {}
                }
            });

        if prefs_changed {
            self.sync_viewer_prefs();
            self.save_settings();
        }
        if vertical_toggle {
            self.toggle_vertical(ctx);
        }
    }

    fn ui_viewer_media(&mut self, ctx: &egui::Context) {
        let infinite = self.viewer.as_ref().is_some_and(|viewer| viewer.vertical);
        let prev_enabled = infinite || self.cursor > 0;
        let next_enabled = infinite || self.cursor + 1 < self.filtered.len();
        let mut navigation = 0isize;

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme::BG)
                    .inner_margin(Margin::same(0)),
            )
            .show(ctx, |ui| {
                let full = ui.max_rect();
                let content = full.shrink2(Vec2::new(70.0, 22.0));
                let painter = ui.painter().with_clip_rect(full);

                let Some(viewer) = &mut self.viewer else {
                    return;
                };

                match &mut viewer.state {
                    ViewState::Loading { .. } => {
                        paint_loading(ui, full, "Loading media…");
                    }
                    ViewState::Error(error) => {
                        paint_error(ui, full, error);
                    }
                    ViewState::Image {
                        loaded,
                        texture,
                        paused,
                        ..
                    } => {
                        let Some(texture) = texture.as_ref() else {
                            paint_loading(ui, full, "Rendering image…");
                            return;
                        };

                        let source_size = if viewer.source_size.0 > 0 {
                            Vec2::new(viewer.source_size.0 as f32, viewer.source_size.1 as f32)
                        } else {
                            texture.size_vec2()
                        };
                        if viewer.vertical {
                            let response = ui.interact(
                                content,
                                ui.id().with("viewer_carousel_surface"),
                                Sense::click_and_drag(),
                            );
                            if response.hovered() {
                                let wheel = ctx.input(|input| input.smooth_scroll_delta.y);
                                let ctrl = ctx.input(|input| input.modifiers.ctrl);
                                if ctrl && wheel.abs() > 0.01 {
                                    viewer.zoom =
                                        (viewer.zoom * (1.0 + wheel * 0.0016)).clamp(0.5, 8.0);
                                } else if wheel.abs() > 0.01 {
                                    viewer.carousel_target -= wheel * 0.004;
                                    ctx.request_repaint();
                                }
                                if response.dragged() {
                                    ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
                                    if viewer.zoom > 1.001 {
                                        viewer.pan += response.drag_delta();
                                    } else {
                                        viewer.carousel_target -=
                                            response.drag_delta().y / content.height().max(1.0);
                                    }
                                    ctx.request_repaint();
                                }
                            }

                            let count = self.filtered.len();
                            if count == 0 {
                                return;
                            }
                            let stride = content.height();
                            let offset = viewer.carousel_offset;
                            let base_page = offset.floor() as isize;
                            let frac = offset - base_page as f32;
                            for rel in -1isize..=2 {
                                let page_rect = Rect::from_min_size(
                                    Pos2::new(
                                        content.left(),
                                        content.top() + (rel as f32 - frac) * stride,
                                    ),
                                    content.size(),
                                );
                                let page_clip = page_rect.intersect(content);
                                if !page_clip.is_positive() {
                                    continue;
                                }

                                let index = wrap_index(base_page + rel, count);
                                let item = &self.items[self.filtered[index]];
                                let entry = self.previews.get(&item.path);
                                let preview = entry.map(|entry| &entry.texture);
                                let same_as_loaded_state = item.path == viewer.path;
                                let display_texture =
                                    preview.or_else(|| same_as_loaded_state.then_some(texture));
                                let page_size = entry
                                    .map(|entry| entry.source_size)
                                    .map(|(w, h)| Vec2::new(w as f32, h as f32))
                                    .or_else(|| same_as_loaded_state.then_some(source_size));

                                let page_painter = painter.with_clip_rect(page_clip);
                                page_painter.rect_filled(page_clip, CornerRadius::ZERO, theme::BG);

                                if let (Some(display_texture), Some(page_size)) =
                                    (display_texture, page_size)
                                {
                                    let base = fit_contain(page_rect, page_size);
                                    let display_size = base.size() * viewer.zoom;
                                    let center = page_rect.center() + viewer.pan;
                                    let image_rect = Rect::from_center_size(center, display_size);
                                    let visible = image_rect.intersect(page_clip);
                                    if visible.is_positive() {
                                        paint_checkerboard(&page_painter, visible);
                                        let uv =
                                            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
                                        page_painter.image(
                                            display_texture.id(),
                                            image_rect,
                                            uv,
                                            Color32::WHITE,
                                        );
                                    }
                                } else {
                                    page_painter.text(
                                        page_rect.center(),
                                        Align2::CENTER_CENTER,
                                        "Loading…",
                                        FontId::proportional(13.0),
                                        theme::TEXT_FAINT,
                                    );
                                }

                                if item.kind == MediaKind::Video {
                                    let center = page_rect.center();
                                    page_painter.circle_filled(
                                        center,
                                        26.0,
                                        Color32::from_rgba_unmultiplied(10, 12, 15, 210),
                                    );
                                    widgets::paint_icon(
                                        &page_painter,
                                        Rect::from_center_size(center, Vec2::splat(19.0)),
                                        Icon::Play,
                                        theme::TEXT,
                                        2.0,
                                    );
                                }
                            }
                        } else {
                            let detail = &viewer.detail;
                            let base = fit_contain(content, source_size);
                            let display_size = base.size() * viewer.zoom;

                            let response = ui.interact(
                                content,
                                ui.id().with("viewer_image_surface"),
                                Sense::click_and_drag(),
                            );

                            if response.hovered() {
                                let scroll = ctx.input(|input| input.smooth_scroll_delta.y);
                                if scroll.abs() > 0.01 {
                                    viewer.zoom =
                                        (viewer.zoom * (1.0 + scroll * 0.0016)).clamp(0.5, 8.0);
                                }
                                if response.dragged() {
                                    ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
                                    viewer.pan += response.drag_delta();
                                } else {
                                    ctx.set_cursor_icon(egui::CursorIcon::Grab);
                                }
                            }
                            if response.double_clicked() {
                                viewer.zoom = 1.0;
                                viewer.pan = Vec2::ZERO;
                            }

                            if viewer.zoom <= 1.001 {
                                viewer.pan = Vec2::ZERO;
                            }

                            let max_pan = Vec2::new(
                                ((display_size.x - content.width()).max(0.0) * 0.5 + 72.0)
                                    .min(display_size.x),
                                ((display_size.y - content.height()).max(0.0) * 0.5 + 72.0)
                                    .min(display_size.y),
                            );
                            viewer.pan.x = viewer.pan.x.clamp(-max_pan.x, max_pan.x);
                            viewer.pan.y = viewer.pan.y.clamp(-max_pan.y, max_pan.y);
                            let image_rect =
                                Rect::from_center_size(content.center() + viewer.pan, display_size);
                            let visible = image_rect.intersect(content);
                            if visible.is_positive() {
                                paint_checkerboard(&painter, visible);
                                paint_image_content(&painter, image_rect, texture, detail, content);
                                painter.rect_stroke(
                                    image_rect,
                                    CornerRadius::ZERO,
                                    Stroke::new(
                                        1.0_f32,
                                        Color32::from_rgba_unmultiplied(255, 255, 255, 28),
                                    ),
                                    StrokeKind::Inside,
                                );
                            }
                        }

                        if loaded.is_animated() && !*paused {
                            ctx.request_repaint_after(Duration::from_millis(16));
                        }
                    }
                    ViewState::Video(player) => {
                        let response = ui.interact(
                            content,
                            ui.id().with("viewer_video_surface"),
                            Sense::click(),
                        );
                        if response.clicked() {
                            player.toggle_play();
                        }
                        if response.hovered() {
                            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                        }

                        if let Some(texture) = player.texture() {
                            let video_rect = fit_contain(content, texture.size_vec2());
                            painter.rect_filled(video_rect, CornerRadius::ZERO, Color32::BLACK);
                            painter.image(
                                texture.id(),
                                video_rect,
                                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                Color32::WHITE,
                            );
                            if !player.playing() {
                                let radius = 31.0;
                                painter.circle_filled(
                                    video_rect.center(),
                                    radius,
                                    Color32::from_rgba_unmultiplied(10, 12, 15, 210),
                                );
                                painter.circle_stroke(
                                    video_rect.center(),
                                    radius,
                                    Stroke::new(
                                        1.0_f32,
                                        Color32::from_rgba_unmultiplied(255, 255, 255, 55),
                                    ),
                                );
                                widgets::paint_icon(
                                    &painter,
                                    Rect::from_center_size(video_rect.center(), Vec2::splat(24.0)),
                                    Icon::Play,
                                    theme::TEXT,
                                    2.0,
                                );
                            }
                        } else if let Some(error) = player.pipe_error() {
                            paint_error(ui, full, error);
                        } else {
                            paint_loading(ui, full, "Opening video…");
                        }
                    }
                }

                let arrow_rects = [
                    Rect::from_center_size(
                        Pos2::new(full.left() + 34.0, full.center().y),
                        Vec2::splat(46.0),
                    ),
                    Rect::from_center_size(
                        Pos2::new(full.right() - 34.0, full.center().y),
                        Vec2::splat(46.0),
                    ),
                ];

                if side_arrow(ui, arrow_rects[0], Icon::ChevronLeft, prev_enabled, "prev") {
                    navigation = -1;
                }
                if side_arrow(ui, arrow_rects[1], Icon::ChevronRight, next_enabled, "next") {
                    navigation = 1;
                }
            });

        if navigation != 0 {
            self.navigate_viewer(navigation, ctx);
        }
    }

    fn ui_help(&mut self, ctx: &egui::Context) {
        if !self.show_help {
            return;
        }
        let mut close_clicked = false;
        egui::Window::new("Keyboard shortcuts")
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .frame(
                egui::Frame::new()
                    .fill(theme::PANEL)
                    .stroke(Stroke::new(1.0_f32, theme::LINE))
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(Margin::same(22)),
            )
            .show(ctx, |ui| {
                ui.set_width(800.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Keyboard shortcuts")
                            .size(22.0)
                            .strong()
                            .color(theme::TEXT),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::icon_button(ui, Icon::Close, 30.0, "Close", false).clicked() {
                            close_clicked = true;
                        }
                    });
                });
                ui.add_space(4.0);
                ui.separator();
                ui.add_space(8.0);
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.spacing_mut().interact_size.y = 18.0;
                ui.columns(2, |columns| {
                    columns[0].label(RichText::new("Move around").size(12.0).color(theme::ACCENT));
                    shortcut_row(&mut columns[0], "← / →", "Previous / next item");
                    shortcut_row(&mut columns[0], "↑ / ↓ · Home / End", "Grid navigation");
                    shortcut_row(&mut columns[0], "Enter / Space", "Open selected item");
                    shortcut_row(&mut columns[0], "Esc", "Close viewer / exit fullscreen");
                    shortcut_row(&mut columns[0], "Ctrl+O", "Open folder");
                    shortcut_row(&mut columns[0], "Ctrl+F", "Focus search");
                    shortcut_row(&mut columns[0], "F11", "Toggle fullscreen");

                    columns[0].add_space(10.0);
                    columns[0].separator();
                    columns[0].add_space(6.0);
                    columns[0].label(RichText::new("Images").size(12.0).color(theme::ACCENT));
                    shortcut_row(&mut columns[0], "+ / −", "Zoom");
                    shortcut_row(&mut columns[0], "0", "Reset zoom");
                    shortcut_row(&mut columns[0], "↑ / ↓", "Pan zoomed image / scroll a notch");
                    shortcut_row(&mut columns[0], "V", "Infinite vertical navigation");
                    shortcut_row(&mut columns[0], "P / Space", "Pause animated image");

                    columns[1].label(RichText::new("Video").size(12.0).color(theme::ACCENT));
                    shortcut_row(&mut columns[1], "Space / K", "Play or pause");
                    shortcut_row(&mut columns[1], "J / L", "Seek −10s / +10s");
                    shortcut_row(&mut columns[1], "Shift+J / L", "Seek −60s / +60s");
                    shortcut_row(&mut columns[1], ", / .", "Previous / next frame");
                    shortcut_row(&mut columns[1], "M", "Mute or unmute");
                    shortcut_row(&mut columns[1], "R", "Toggle loop");

                    columns[1].add_space(10.0);
                    columns[1].separator();
                    columns[1].add_space(6.0);
                    columns[1].label(RichText::new("Mouse").size(12.0).color(theme::ACCENT));
                    shortcut_row(&mut columns[1], "Click video", "Play or pause");
                    shortcut_row(&mut columns[1], "Drag scrubber", "Seek");
                    shortcut_row(&mut columns[1], "Wheel / drag", "Zoom / pan images");
                    shortcut_row(&mut columns[1], "Ctrl+wheel", "Zoom in vertical mode");
                });
                ui.add_space(10.0);
                ui.label(
                    RichText::new(
                        "Vertical mode keeps your zoom. Scroll continuously through items, wrapping forever.",
                    )
                    .size(10.5)
                    .color(theme::TEXT_FAINT),
                );
                ui.add_space(8.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::primary_button(ui, "Close", None).clicked() {
                        close_clicked = true;
                    }
                });
            });
        if close_clicked {
            self.show_help = false;
        }
    }

    fn ui_toast(&mut self, ctx: &egui::Context) {
        let expired = self
            .toast
            .as_ref()
            .is_some_and(|toast| toast.born.elapsed() > Duration::from_secs(4));
        if expired {
            self.toast = None;
            return;
        }
        let Some(toast) = &self.toast else {
            return;
        };

        egui::Area::new(Id::new("lumen_toast"))
            .anchor(Align2::CENTER_BOTTOM, Vec2::new(0.0, -54.0))
            .order(Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(if toast.error {
                        Color32::from_rgb(50, 26, 26)
                    } else {
                        theme::PANEL_RAISED
                    })
                    .stroke(Stroke::new(
                        1.0_f32,
                        if toast.error {
                            Color32::from_rgb(108, 48, 48)
                        } else {
                            theme::LINE
                        },
                    ))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(16, 10))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(truncate_middle(&toast.message, 120))
                                .size(12.0)
                                .color(if toast.error {
                                    Color32::from_rgb(245, 178, 172)
                                } else {
                                    theme::TEXT
                                }),
                        );
                    });
            });
        ctx.request_repaint_after(Duration::from_millis(200));
    }

    fn ui_drop_overlay(&self, ctx: &egui::Context) {
        let hovering = ctx.input(|input| !input.raw.hovered_files.is_empty());
        if !hovering {
            return;
        }
        let rect = ctx.screen_rect();
        let painter = ctx.layer_painter(egui::LayerId::new(
            Order::Foreground,
            Id::new("lumen_drop_overlay"),
        ));
        painter.rect_filled(
            rect,
            CornerRadius::ZERO,
            Color32::from_rgba_unmultiplied(6, 8, 10, 210),
        );
        painter.rect_stroke(
            rect.shrink(22.0),
            CornerRadius::same(16),
            Stroke::new(2.0_f32, theme::ACCENT),
            StrokeKind::Inside,
        );
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "Drop a folder or media file",
            FontId::proportional(24.0),
            theme::TEXT,
        );
    }

    fn save_settings(&self) {
        let Some(path) = settings_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(data) = serde_json::to_vec_pretty(&self.settings) {
            let _ = std::fs::write(path, data);
        }
    }
}

impl eframe::App for GalleryApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_drop(ctx);
        self.poll_workers(ctx);
        self.handle_shortcuts(ctx);
        self.update_viewer_state(ctx);
        self.update_vertical_navigation(ctx);
        self.ensure_vertical_previews();

        if self.viewer.is_some() {
            self.ui_viewer(ctx);
        } else {
            self.ui_top_bar(ctx);
            self.ui_central_library(ctx);
            self.ui_bottom_bar(ctx);
        }

        self.ui_help(ctx);
        self.ui_toast(ctx);
        self.ui_drop_overlay(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.sync_viewer_prefs();
        self.save_settings();
    }
}

fn settings_path() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))?;
    Some(base.join("LumenGallery").join("settings.json"))
}

fn load_settings() -> Settings {
    let Some(path) = settings_path() else {
        return Settings::default();
    };
    let Ok(data) = std::fs::read(path) else {
        return Settings::default();
    };
    serde_json::from_slice(&data).unwrap_or_default()
}

fn paint_logo(ui: &mut egui::Ui, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same((size * 0.28) as u8), theme::ACCENT);
    let inner = rect.shrink(size * 0.27);
    painter.rect_filled(inner, CornerRadius::same((size * 0.12) as u8), theme::BG);
    let bar = Vec2::new(size * 0.09, size * 0.26);
    painter.rect_filled(
        Rect::from_min_size(
            Pos2::new(rect.center().x - size * 0.15, rect.center().y - size * 0.04),
            bar,
        ),
        CornerRadius::same(2),
        theme::ACCENT,
    );
    painter.rect_filled(
        Rect::from_min_size(
            Pos2::new(rect.center().x - size * 0.15, rect.center().y + size * 0.13),
            Vec2::new(size * 0.31, size * 0.09),
        ),
        CornerRadius::same(2),
        theme::ACCENT,
    );
}

fn folder_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let display = truncate_middle(label, 30);
    let galley = ui
        .painter()
        .layout_no_wrap(display, FontId::proportional(13.0), theme::TEXT_DIM);
    let width = (galley.size().x + 74.0).min(310.0);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 38.0), Sense::click());
    let hovered = response.hovered();
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        CornerRadius::same(9),
        if hovered {
            theme::CARD_HOVER
        } else {
            theme::PANEL_RAISED
        },
    );
    painter.rect_stroke(
        rect,
        CornerRadius::same(9),
        Stroke::new(
            1.0_f32,
            if hovered {
                theme::LINE
            } else {
                theme::LINE_SOFT
            },
        ),
        StrokeKind::Inside,
    );

    let icon_rect = Rect::from_center_size(
        Pos2::new(rect.left() + 21.0, rect.center().y),
        Vec2::splat(16.0),
    );
    widgets::paint_icon(painter, icon_rect, Icon::Folder, theme::TEXT_DIM, 1.5);
    painter.galley(
        Pos2::new(rect.left() + 38.0, rect.center().y - galley.size().y * 0.5),
        galley,
        theme::TEXT_DIM,
    );
    let chevron = Rect::from_center_size(
        Pos2::new(rect.right() - 16.0, rect.center().y),
        Vec2::splat(9.0),
    );
    widgets::paint_icon(painter, chevron, Icon::ChevronRight, theme::TEXT_FAINT, 1.2);

    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("Open folder (Ctrl+O)")
}

fn compact_button(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(text).size(12.0).color(theme::TEXT_DIM))
            .fill(theme::PANEL_RAISED)
            .stroke(Stroke::new(1.0_f32, theme::LINE_SOFT))
            .corner_radius(CornerRadius::same(8))
            .min_size(Vec2::new(42.0, 30.0)),
    )
}

fn draw_card(
    ui: &mut egui::Ui,
    rect: Rect,
    item: &MediaItem,
    texture: Option<&TextureHandle>,
    meta: Option<&MediaMeta>,
    selected: bool,
    failed: bool,
) -> egui::Response {
    let response = ui.interact(rect, Id::new(("card", item.path.clone())), Sense::click());
    let hovered = response.hovered();
    let painter = ui.painter();

    let fill = if selected {
        theme::ACCENT_SOFT
    } else if hovered {
        theme::CARD_HOVER
    } else {
        theme::CARD
    };
    painter.rect_filled(rect, CornerRadius::same(12), fill);
    if selected {
        painter.rect_stroke(
            rect,
            CornerRadius::same(12),
            Stroke::new(1.5_f32, theme::ACCENT),
            StrokeKind::Inside,
        );
    } else if hovered {
        painter.rect_stroke(
            rect,
            CornerRadius::same(12),
            Stroke::new(1.0_f32, Color32::from_rgb(64, 72, 84)),
            StrokeKind::Inside,
        );
    }

    let caption_height = 54.0;
    let image_rect = Rect::from_min_max(
        Pos2::new(rect.left() + 6.0, rect.top() + 6.0),
        Pos2::new(rect.right() - 6.0, rect.bottom() - caption_height - 6.0),
    );
    painter.rect_filled(image_rect, CornerRadius::same(8), theme::INPUT);

    if let Some(texture) = texture {
        let uv = cover_uv(texture.size_vec2(), image_rect.size());
        painter.image(texture.id(), image_rect, uv, Color32::WHITE);
    } else {
        let icon = if item.kind.is_video() {
            Icon::Video
        } else if item.kind == MediaKind::Svg {
            Icon::Image
        } else {
            Icon::Image
        };
        let icon_rect = Rect::from_center_size(image_rect.center(), Vec2::splat(30.0));
        widgets::paint_icon(painter, icon_rect, icon, theme::TEXT_FAINT, 1.4);
        if failed {
            painter.text(
                Pos2::new(image_rect.center().x, image_rect.center().y + 32.0),
                Align2::CENTER_CENTER,
                "No preview",
                FontId::proportional(10.0),
                theme::TEXT_FAINT,
            );
        }
    }

    let badge_text = item.kind.badge();
    let badge_galley = painter.layout_no_wrap(
        badge_text.to_owned(),
        FontId::proportional(8.5),
        theme::TEXT,
    );
    let badge_size = badge_galley.size() + Vec2::new(10.0, 4.0);
    let badge_rect = Rect::from_min_size(
        Pos2::new(image_rect.left() + 8.0, image_rect.top() + 8.0),
        badge_size,
    );
    painter.rect_filled(
        badge_rect,
        CornerRadius::same(4),
        Color32::from_rgba_unmultiplied(8, 10, 12, 190),
    );
    painter.galley(
        badge_rect.center() - badge_galley.size() * 0.5,
        badge_galley,
        theme::TEXT,
    );

    if item.kind.is_video() {
        let center = image_rect.center();
        painter.circle_filled(
            center,
            19.0,
            Color32::from_rgba_unmultiplied(8, 10, 12, 185),
        );
        widgets::paint_icon(
            painter,
            Rect::from_center_size(center + Vec2::new(1.0, 0.0), Vec2::splat(15.0)),
            Icon::Play,
            theme::TEXT,
            1.5,
        );
        if let Some(duration) = meta.and_then(|meta| meta.duration) {
            widgets::badge(
                painter,
                image_rect,
                &format_duration(duration),
                Color32::from_rgba_unmultiplied(8, 10, 12, 190),
                theme::TEXT,
            );
        }
    }

    painter.rect_stroke(
        image_rect,
        CornerRadius::same(8),
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 12)),
        StrokeKind::Inside,
    );

    let title = truncate_middle(&item.name, ((rect.width() / 7.0) as usize).max(12));
    painter.text(
        Pos2::new(rect.left() + 12.0, image_rect.bottom() + 9.0),
        Align2::LEFT_TOP,
        title,
        FontId::proportional(13.0),
        if selected { theme::TEXT } else { theme::TEXT },
    );
    painter.text(
        Pos2::new(rect.left() + 12.0, image_rect.bottom() + 30.0),
        Align2::LEFT_TOP,
        meta_line(item, meta),
        FontId::proportional(10.0),
        theme::TEXT_FAINT,
    );

    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(item.name.clone())
}

fn meta_line(item: &MediaItem, meta: Option<&MediaMeta>) -> String {
    let mut parts = Vec::new();
    parts.push(item.extension.clone());
    if let Some(meta) = meta {
        if let Some((width, height)) = meta.dimensions {
            parts.push(format!("{width}×{height}"));
        }
        if let Some(duration) = meta.duration {
            parts.push(format_duration(duration));
        }
    }
    if parts.len() == 1 {
        parts.push(format_bytes(item.size));
    }
    parts.join("  ·  ")
}

fn meta_subtitle(item: &MediaItem, meta: Option<&MediaMeta>) -> String {
    let mut parts = vec![item.kind.badge().to_owned()];
    if let Some(meta) = meta {
        if let Some((width, height)) = meta.dimensions {
            parts.push(format!("{width} × {height}"));
        }
        if let Some(duration) = meta.duration {
            parts.push(format_duration(duration));
        }
        if meta.has_audio {
            parts.push("audio".to_owned());
        }
    }
    parts.push(format_bytes(item.size));
    parts.join("  ·  ")
}

fn cover_uv(texture: Vec2, target: Vec2) -> Rect {
    if texture.x <= 0.0 || texture.y <= 0.0 {
        return Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    }
    let scale = (target.x / texture.x).max(target.y / texture.y);
    let width = texture.x * scale;
    let height = texture.y * scale;
    let u = (target.x / width).min(1.0);
    let v = (target.y / height).min(1.0);
    Rect::from_min_max(
        Pos2::new((1.0 - u) * 0.5, (1.0 - v) * 0.5),
        Pos2::new((1.0 + u) * 0.5, (1.0 + v) * 0.5),
    )
}

fn fit_contain(content: Rect, size: Vec2) -> Rect {
    if size.x <= 0.0 || size.y <= 0.0 {
        return Rect::from_center_size(content.center(), Vec2::ZERO);
    }
    let scale = (content.width() / size.x)
        .min(content.height() / size.y)
        .max(0.0);
    Rect::from_center_size(content.center(), size * scale)
}

fn paint_image_content(
    painter: &egui::Painter,
    image_rect: Rect,
    preview: &TextureHandle,
    detail: &DetailState,
    clip: Rect,
) {
    let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    if let DetailState::Ready(detail) = detail {
        let scale_x = image_rect.width() / detail.width.max(1) as f32;
        let scale_y = image_rect.height() / detail.height.max(1) as f32;
        for tile in &detail.tiles {
            let tile_rect = Rect::from_min_size(
                Pos2::new(
                    image_rect.left() + tile.x as f32 * scale_x,
                    image_rect.top() + tile.y as f32 * scale_y,
                ),
                Vec2::new(tile.width as f32 * scale_x, tile.height as f32 * scale_y),
            );
            if tile_rect.intersects(clip) {
                painter.image(tile.texture.id(), tile_rect, uv, Color32::WHITE);
            }
        }
    } else {
        painter.image(preview.id(), image_rect, uv, Color32::WHITE);
    }
}

fn paint_checkerboard(painter: &egui::Painter, rect: Rect) {
    if !rect.is_positive() {
        return;
    }
    let cell = 28.0;
    let start_x = (rect.left() / cell).floor() * cell;
    let start_y = (rect.top() / cell).floor() * cell;
    let mut y = start_y;
    let mut row = 0;
    while y < rect.bottom() {
        let mut x = start_x;
        let mut col = 0;
        while x < rect.right() {
            let tile = Rect::from_min_size(Pos2::new(x, y), Vec2::splat(cell)).intersect(rect);
            if (row + col) % 2 == 0 {
                painter.rect_filled(tile, CornerRadius::ZERO, theme::CHECKER_A);
            } else {
                painter.rect_filled(tile, CornerRadius::ZERO, theme::CHECKER_B);
            }
            x += cell;
            col += 1;
        }
        y += cell;
        row += 1;
    }
}

fn paint_loading(ui: &mut egui::Ui, rect: Rect, text: &str) {
    let center = rect.center();
    let spinner_rect = Rect::from_center_size(center - Vec2::new(0.0, 20.0), Vec2::splat(52.0));
    ui.put(spinner_rect, egui::Spinner::new().size(30.0));
    ui.painter().text(
        center + Vec2::new(0.0, 22.0),
        Align2::CENTER_CENTER,
        text,
        FontId::proportional(12.0),
        theme::TEXT_FAINT,
    );
}

fn paint_error(ui: &mut egui::Ui, rect: Rect, error: &str) {
    let painter = ui.painter();
    let icon_rect = Rect::from_center_size(rect.center() - Vec2::new(0.0, 32.0), Vec2::splat(36.0));
    widgets::paint_icon(&painter, icon_rect, Icon::Info, theme::DANGER, 1.7);
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        "Could not open this item",
        FontId::proportional(16.0),
        theme::TEXT,
    );
    painter.text(
        rect.center() + Vec2::new(0.0, 26.0),
        Align2::CENTER_CENTER,
        truncate_middle(error, 110),
        FontId::proportional(11.5),
        theme::TEXT_FAINT,
    );
}

fn side_arrow(ui: &mut egui::Ui, rect: Rect, icon: Icon, enabled: bool, id: &str) -> bool {
    let response = ui.interact(rect, ui.id().with(id), Sense::click());
    let hovered = enabled && response.hovered();
    let painter = ui.painter();
    if enabled {
        painter.circle_filled(
            rect.center(),
            rect.width() * 0.5,
            if hovered {
                Color32::from_rgba_unmultiplied(255, 255, 255, 26)
            } else {
                Color32::from_rgba_unmultiplied(12, 14, 18, 185)
            },
        );
        painter.circle_stroke(
            rect.center(),
            rect.width() * 0.5,
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 28)),
        );
    }
    widgets::paint_icon(
        painter,
        rect.shrink(13.0),
        icon,
        if enabled {
            theme::TEXT
        } else {
            Color32::from_rgba_unmultiplied(255, 255, 255, 25)
        },
        2.0,
    );
    if enabled {
        let clicked = response.clicked();
        let _ = response.on_hover_cursor(egui::CursorIcon::PointingHand);
        clicked
    } else {
        false
    }
}

fn wrap_index(index: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    index.rem_euclid(len as isize) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vertical_navigation_wraps_in_both_directions() {
        assert_eq!(wrap_index(0, 5), 0);
        assert_eq!(wrap_index(4, 5), 4);
        assert_eq!(wrap_index(5, 5), 0);
        assert_eq!(wrap_index(6, 5), 1);
        assert_eq!(wrap_index(-1, 5), 4);
        assert_eq!(wrap_index(-5, 5), 0);
        assert_eq!(wrap_index(-6, 5), 4);
    }
}

fn shortcut_row(ui: &mut egui::Ui, keys: &str, description: &str) {
    ui.horizontal(|ui| {
        ui.add_sized(
            [150.0, 18.0],
            egui::Label::new(
                RichText::new(keys)
                    .monospace()
                    .size(11.5)
                    .color(theme::ACCENT),
            ),
        );
        ui.label(RichText::new(description).size(11.5).color(theme::TEXT_DIM));
    });
}

fn welcome_screen(ui: &mut egui::Ui, first_run: bool) -> bool {
    let mut open = false;
    let height = ui.available_height();
    ui.add_space((height * 0.13).max(36.0));
    ui.vertical_centered(|ui| {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(86.0), Sense::hover());
        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(24), theme::ACCENT);
        let inner = rect.shrink(23.0);
        painter.rect_filled(inner, CornerRadius::same(10), theme::BG);
        painter.rect_filled(
            Rect::from_min_size(
                inner.center() - Vec2::new(12.0, 2.0),
                Vec2::new(7.0, 22.0),
            ),
            CornerRadius::same(2),
            theme::ACCENT,
        );
        painter.rect_filled(
            Rect::from_min_size(
                inner.center() - Vec2::new(12.0, -13.0),
                Vec2::new(25.0, 7.0),
            ),
            CornerRadius::same(2),
            theme::ACCENT,
        );

        ui.add_space(24.0);
        ui.label(
            RichText::new(if first_run {
                "Your media, at full speed."
            } else {
                "This folder is empty."
            })
            .size(32.0)
            .strong()
            .color(theme::TEXT),
        );
        ui.add_space(8.0);
        ui.set_max_width(560.0);
        ui.label(
            RichText::new(if first_run {
                "A native Windows gallery for images, animation, and video. \
                 No browser, no web view — just fast local playback."
            } else {
                "No supported images or videos were found here. Pick another folder, \
                 or turn on subfolders in the status bar."
            })
            .size(14.0)
            .color(theme::TEXT_DIM),
        );
        ui.add_space(24.0);
        if widgets::primary_button(ui, "Open folder", Some(Icon::Folder)).clicked() {
            open = true;
        }
        ui.add_space(22.0);
        ui.label(
            RichText::new(
                "JPG · PNG · WEBP · GIF · SVG · BMP · TIFF · ICO · TGA · AVIF  ·  MP4 · MKV · WEBM · MOV · AVI",
            )
            .size(10.5)
            .color(theme::TEXT_FAINT),
        );
        ui.add_space(6.0);
        ui.label(
            RichText::new("Drag a folder anywhere into the window to open it.")
                .size(10.5)
                .color(theme::TEXT_FAINT),
        );
    });
    open
}

fn empty_search(ui: &mut egui::Ui, search: &str) {
    ui.add_space(ui.available_height() * 0.24);
    ui.vertical_centered(|ui| {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(44.0), Sense::hover());
        widgets::paint_icon(ui.painter(), rect, Icon::Search, theme::TEXT_FAINT, 1.8);
        ui.add_space(12.0);
        ui.label(
            RichText::new(format!("No matches for “{}”", search))
                .size(18.0)
                .color(theme::TEXT),
        );
        ui.add_space(4.0);
        ui.label(
            RichText::new("Try a shorter name.")
                .size(12.0)
                .color(theme::TEXT_FAINT),
        );
        ui.add_space(16.0);
    });
}

fn clear_search_response(ui: &mut egui::Ui) -> Option<bool> {
    let mut clear = None;
    ui.vertical_centered(|ui| {
        if widgets::ghost_button(ui, "Clear search").clicked() {
            clear = Some(true);
        }
    });
    clear
}
