use std::collections::VecDeque;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use egui::{TextureHandle, TextureOptions};

use crate::audio::AudioEngine;
use crate::loader::decode_video_frame;
use crate::media::{ffmpeg_path, hidden_command, probe_video, target_video_size, VideoInfo};

const STREAM_FPS: f64 = 30.0;
const QUEUE_FRAMES: usize = 8;

struct Frame {
    data: Vec<u8>,
    pts: f64,
}

struct FramePipe {
    queue: Arc<(Mutex<VecDeque<Frame>>, Condvar)>,
    stop: Arc<AtomicBool>,
    error: Arc<Mutex<Option<String>>>,
    child: Arc<Mutex<Option<Child>>>,
}

impl FramePipe {
    fn new(path: &Path, start: f64, width: u32, height: u32) -> Result<Self> {
        let ffmpeg = ffmpeg_path().context(
            "FFmpeg was not found, so video playback is unavailable. Install FFmpeg and make sure \
             ffmpeg.exe is on PATH, or place ffmpeg.exe next to this app.",
        )?;

        let filter = format!(
            "fps={STREAM_FPS},scale={width}:{height}:force_original_aspect_ratio=decrease:flags=bicubic,\
             pad={width}:{height}:(ow-iw)/2:(oh-ih)/2:color=black"
        );

        let mut command = hidden_command(&ffmpeg);
        command
            .arg("-nostdin")
            .arg("-hide_banner")
            .arg("-loglevel")
            .arg("error");
        if start > 0.01 {
            command.arg("-ss").arg(format!("{start:.3}"));
        }
        command
            .arg("-i")
            .arg(path)
            .arg("-an")
            .arg("-sn")
            .arg("-dn")
            .arg("-vf")
            .arg(filter)
            .arg("-pix_fmt")
            .arg("rgba")
            .arg("-f")
            .arg("rawvideo")
            .arg("pipe:1")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = command
            .spawn()
            .with_context(|| format!("Could not start FFmpeg ({})", ffmpeg.display()))?;
        let stdout = child.stdout.take().context("No video output from FFmpeg")?;
        let stderr = child.stderr.take();
        let child_slot = Arc::new(Mutex::new(Some(child)));
        let queue = Arc::new((Mutex::new(VecDeque::<Frame>::new()), Condvar::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let error = Arc::new(Mutex::new(None));

        if let Some(mut stderr) = stderr {
            let error = error.clone();
            let stop = stop.clone();
            thread::spawn(move || {
                let mut reader = BufReader::new(&mut stderr);
                let mut text = String::new();
                let _ = reader.read_to_string(&mut text);
                if !stop.load(Ordering::Relaxed) && !text.trim().is_empty() {
                    if let Ok(mut slot) = error.lock() {
                        *slot = Some(text.trim().to_owned());
                    }
                }
            });
        }

        let reader_queue = queue.clone();
        let reader_stop = stop.clone();
        let frame_size = width as usize * height as usize * 4;
        thread::Builder::new()
            .name("lumen-video".to_owned())
            .spawn(move || {
                let mut reader = BufReader::with_capacity(frame_size * 2, stdout);
                let mut frame_index = 0u64;
                loop {
                    if reader_stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let mut data = vec![0u8; frame_size];
                    if reader.read_exact(&mut data).is_err() {
                        break;
                    }
                    let frame = Frame {
                        data,
                        pts: start + frame_index as f64 / STREAM_FPS,
                    };
                    frame_index += 1;

                    let (lock, cvar) = &*reader_queue;
                    let mut queue = match lock.lock() {
                        Ok(queue) => queue,
                        Err(_) => break,
                    };
                    while queue.len() >= QUEUE_FRAMES && !reader_stop.load(Ordering::Relaxed) {
                        let (next, timeout) =
                            match cvar.wait_timeout(queue, Duration::from_millis(80)) {
                                Ok(result) => result,
                                Err(_) => return,
                            };
                        queue = next;
                        if timeout.timed_out() && queue.len() >= QUEUE_FRAMES {
                            // Keep FFmpeg back-pressured, but remain responsive to stop/seek.
                        }
                    }
                    if reader_stop.load(Ordering::Relaxed) {
                        break;
                    }
                    queue.push_back(frame);
                    cvar.notify_all();
                }

                let (_, cvar) = &*reader_queue;
                cvar.notify_all();
            })
            .context("Could not start the video reader thread")?;

        Ok(Self {
            queue,
            stop,
            error,
            child: child_slot,
        })
    }

    fn take_for(&self, position: f64) -> Option<Frame> {
        let (lock, cvar) = &*self.queue;
        let mut queue = lock.lock().ok()?;
        let mut chosen = None;
        while let Some(front) = queue.front() {
            if front.pts <= position + 0.025 {
                chosen = queue.pop_front();
            } else {
                break;
            }
        }
        if chosen.is_some() {
            cvar.notify_all();
        }
        chosen
    }

    fn error(&self) -> Option<String> {
        self.error.lock().ok().and_then(|error| error.clone())
    }
}

impl Drop for FramePipe {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let (_, cvar) = &*self.queue;
        cvar.notify_all();
        if let Ok(mut slot) = self.child.lock() {
            if let Some(mut child) = slot.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

pub struct VideoPlayer {
    path: PathBuf,
    info: VideoInfo,
    position: f64,
    playing: bool,
    muted: bool,
    looping: bool,
    audio: Option<AudioEngine>,
    audio_error: Option<String>,
    pipe: Option<FramePipe>,
    pipe_error: Option<String>,
    current: Option<Frame>,
    texture: Option<TextureHandle>,
    texture_pts: f64,
    output_width: u32,
    output_height: u32,
    last_tick: Instant,
}

impl VideoPlayer {
    pub fn new(path: &Path, muted: bool, looping: bool) -> Result<Self> {
        let info = probe_video(path)?;
        let (output_width, output_height) = target_video_size(info.width, info.height);
        let audio = if info.has_audio {
            AudioEngine::new(path, 0.0, true, muted).ok()
        } else {
            None
        };
        let audio_error = if info.has_audio && audio.is_none() {
            Some("Audio output is unavailable for this file.".to_owned())
        } else {
            None
        };
        let pipe = FramePipe::new(path, 0.0, output_width, output_height)?;

        Ok(Self {
            path: path.to_path_buf(),
            info,
            position: 0.0,
            playing: true,
            muted,
            looping,
            audio,
            audio_error,
            pipe: Some(pipe),
            pipe_error: None,
            current: None,
            texture: None,
            texture_pts: -1.0,
            output_width,
            output_height,
            last_tick: Instant::now(),
        })
    }

    pub fn update(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        let delta = now.duration_since(self.last_tick).as_secs_f64().min(0.25);
        self.last_tick = now;

        if self.playing {
            let mut detach_audio = false;

            if let Some(audio) = &self.audio {
                if let Some(error) = audio.error() {
                    self.audio_error = Some(error);
                    detach_audio = true;
                } else if audio.is_finished()
                    && self.info.duration > 0.5
                    && audio.position() < self.info.duration - 0.15
                {
                    detach_audio = true;
                } else {
                    self.position = audio.position();
                }
            }

            if detach_audio {
                self.audio = None;
            }

            if self.audio.is_none() {
                self.position += delta;
            }

            if self.info.duration > 0.0 && self.position >= self.info.duration - 0.008 {
                if self.looping {
                    self.position = 0.0;
                    self.restart(0.0);
                } else {
                    self.position = self.info.duration;
                    self.playing = false;
                    if let Some(audio) = &self.audio {
                        audio.set_playing(false);
                    }
                }
            }
        }

        if let Some(pipe) = &self.pipe {
            if let Some(error) = pipe.error() {
                self.pipe_error = Some(error);
            }
            if let Some(frame) = pipe.take_for(self.position) {
                self.current = Some(frame);
            }
        }

        self.upload_current(ctx);

        if self.playing {
            if self.info.duration > 0.0 && self.position >= self.info.duration {
                ctx.request_repaint();
            } else {
                ctx.request_repaint_after(Duration::from_millis(8));
            }
        }
    }

    fn upload_current(&mut self, ctx: &egui::Context) {
        let Some(frame) = &self.current else {
            return;
        };
        if self.texture_pts == frame.pts && self.texture.is_some() {
            return;
        }
        let Some(image) = decode_video_frame(&frame.data, self.output_width, self.output_height)
        else {
            return;
        };
        if let Some(texture) = &mut self.texture {
            texture.set(image, TextureOptions::LINEAR);
        } else {
            self.texture = Some(ctx.load_texture(
                format!("video:{}", self.path.display()),
                image,
                TextureOptions::LINEAR,
            ));
        }
        self.texture_pts = frame.pts;
    }

    pub fn texture(&self) -> Option<&TextureHandle> {
        self.texture.as_ref()
    }

    pub fn duration(&self) -> f64 {
        self.info.duration
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.info.width, self.info.height)
    }

    pub fn position(&self) -> f64 {
        self.position
    }

    pub fn playing(&self) -> bool {
        self.playing
    }

    pub fn muted(&self) -> bool {
        self.muted
    }

    pub fn looping(&self) -> bool {
        self.looping
    }

    pub fn has_audio(&self) -> bool {
        self.info.has_audio
    }

    pub fn audio_error(&self) -> Option<&str> {
        self.audio_error.as_deref()
    }

    pub fn pipe_error(&self) -> Option<&str> {
        self.pipe_error.as_deref()
    }

    pub fn toggle_play(&mut self) {
        if self.playing {
            self.playing = false;
            if let Some(audio) = &self.audio {
                audio.set_playing(false);
            }
        } else {
            if self.info.duration > 0.0 && self.position >= self.info.duration - 0.01 {
                self.restart(0.0);
            }
            self.playing = true;
            if let Some(audio) = &self.audio {
                audio.set_playing(true);
            }
            self.last_tick = Instant::now();
        }
    }

    pub fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        if let Some(audio) = &self.audio {
            audio.set_muted(self.muted);
        }
    }

    pub fn toggle_loop(&mut self) {
        self.looping = !self.looping;
    }

    pub fn seek_by(&mut self, delta: f64) {
        if self.info.duration <= 0.0 {
            return;
        }
        let target = (self.position + delta).clamp(0.0, self.info.duration);
        self.seek_to(target);
    }

    pub fn seek_to(&mut self, target: f64) {
        if self.info.duration > 0.0 {
            self.position = target.clamp(0.0, self.info.duration);
        } else {
            self.position = target.max(0.0);
        }
        self.restart(self.position);
    }

    fn restart(&mut self, start: f64) {
        self.current = None;
        self.texture_pts = -1.0;
        self.pipe_error = None;
        self.pipe = None;

        match FramePipe::new(&self.path, start, self.output_width, self.output_height) {
            Ok(pipe) => self.pipe = Some(pipe),
            Err(error) => self.pipe_error = Some(error.to_string()),
        }

        if let Some(audio) = &mut self.audio {
            audio.seek(start);
            audio.set_playing(self.playing);
            audio.set_muted(self.muted);
        }
        self.last_tick = Instant::now();
    }
}
