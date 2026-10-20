use std::collections::VecDeque;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::SampleFormat;

use crate::media::{ffmpeg_path, hidden_command};

struct DecoderControl {
    generation: u64,
    child: Option<Child>,
}

struct Shared {
    ring: Mutex<VecDeque<f32>>,
    rate: u32,
    capacity_samples: usize,
    base: AtomicU64,
    consumed_frames: AtomicU64,
    playing: AtomicBool,
    muted: AtomicBool,
    eof: AtomicBool,
    finished: AtomicBool,
    generation: AtomicU64,
    error: Mutex<Option<String>>,
}

impl Shared {
    fn position(&self) -> f64 {
        let base = f64::from_bits(self.base.load(Ordering::Relaxed));
        base + self.consumed_frames.load(Ordering::Relaxed) as f64 / self.rate as f64
    }

    fn error(&self) -> Option<String> {
        self.error.lock().ok().and_then(|error| error.clone())
    }
}

pub struct AudioEngine {
    shared: Arc<Shared>,
    control: Arc<Mutex<DecoderControl>>,
    _stream: cpal::Stream,
    ffmpeg: PathBuf,
    path: PathBuf,
    rate: u32,
}

impl AudioEngine {
    pub fn new(path: &Path, start: f64, playing: bool, muted: bool) -> Result<Self> {
        let ffmpeg = ffmpeg_path().context(
            "FFmpeg was not found, so video audio is unavailable. Install FFmpeg and make sure \
             ffmpeg.exe is on PATH.",
        )?;

        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .context("No audio output device is available.")?;
        let supported = device
            .default_output_config()
            .context("Could not query the audio output format.")?;
        let sample_format = supported.sample_format();
        let config: cpal::StreamConfig = supported.into();
        let rate = config.sample_rate.0;
        let channels = config.channels as usize;

        let shared = Arc::new(Shared {
            ring: Mutex::new(VecDeque::new()),
            rate,
            capacity_samples: (rate as usize).saturating_mul(2).saturating_mul(3),
            base: AtomicU64::new(start.to_bits()),
            consumed_frames: AtomicU64::new(0),
            playing: AtomicBool::new(playing),
            muted: AtomicBool::new(muted),
            eof: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            error: Mutex::new(None),
        });

        let error_sink = shared.clone();
        let error_callback = move |error: cpal::StreamError| {
            if let Ok(mut slot) = error_sink.error.lock() {
                *slot = Some(format!("Audio device error: {error}"));
            }
            error_sink.finished.store(true, Ordering::Relaxed);
        };

        let stream = match sample_format {
            SampleFormat::F32 => {
                let callback = shared.clone();
                let error_callback = error_callback.clone();
                let mut scratch = Vec::<f32>::new();
                let channels = channels;
                device.build_output_stream(
                    &config,
                    move |data: &mut [f32], _| fill_f32(&callback, data, channels, &mut scratch),
                    error_callback,
                    None,
                )?
            }
            SampleFormat::I16 => {
                let callback = shared.clone();
                let error_callback = error_callback.clone();
                let mut scratch = Vec::<f32>::new();
                let channels = channels;
                device.build_output_stream(
                    &config,
                    move |data: &mut [i16], _| fill_i16(&callback, data, channels, &mut scratch),
                    error_callback,
                    None,
                )?
            }
            SampleFormat::U16 => {
                let callback = shared.clone();
                let error_callback = error_callback.clone();
                let mut scratch = Vec::<f32>::new();
                let channels = channels;
                device.build_output_stream(
                    &config,
                    move |data: &mut [u16], _| fill_u16(&callback, data, channels, &mut scratch),
                    error_callback,
                    None,
                )?
            }
            SampleFormat::I32 => {
                let callback = shared.clone();
                let error_callback = error_callback.clone();
                let mut scratch = Vec::<f32>::new();
                let channels = channels;
                device.build_output_stream(
                    &config,
                    move |data: &mut [i32], _| fill_i32(&callback, data, channels, &mut scratch),
                    error_callback,
                    None,
                )?
            }
            other => bail!("Unsupported audio sample format: {other:?}"),
        };

        let engine = Self {
            shared,
            control: Arc::new(Mutex::new(DecoderControl {
                generation: 0,
                child: None,
            })),
            _stream: stream,
            ffmpeg,
            path: path.to_path_buf(),
            rate,
        };
        engine.start_decoder(start)?;
        engine
            ._stream
            .play()
            .context("Could not start audio output")?;
        Ok(engine)
    }

    pub fn position(&self) -> f64 {
        self.shared.position()
    }

    pub fn set_playing(&self, playing: bool) {
        self.shared.playing.store(playing, Ordering::Relaxed);
    }

    pub fn set_muted(&self, muted: bool) {
        self.shared.muted.store(muted, Ordering::Relaxed);
    }

    pub fn is_finished(&self) -> bool {
        self.shared.finished.load(Ordering::Relaxed)
            || (self.shared.eof.load(Ordering::Relaxed)
                && self
                    .shared
                    .ring
                    .lock()
                    .map(|ring| ring.is_empty())
                    .unwrap_or(true))
    }

    pub fn error(&self) -> Option<String> {
        self.shared.error()
    }

    pub fn seek(&mut self, start: f64) {
        self.shared.base.store(start.to_bits(), Ordering::Relaxed);
        self.shared.consumed_frames.store(0, Ordering::Relaxed);
        self.shared.eof.store(false, Ordering::Relaxed);
        self.shared.finished.store(false, Ordering::Relaxed);
        if let Ok(mut ring) = self.shared.ring.lock() {
            ring.clear();
        }
        if let Err(error) = self.start_decoder(start) {
            if let Ok(mut slot) = self.shared.error.lock() {
                *slot = Some(error.to_string());
            }
        }
    }

    fn start_decoder(&self, start: f64) -> Result<()> {
        let (generation, old_child) = {
            let mut control = self
                .control
                .lock()
                .map_err(|_| anyhow::anyhow!("Audio decoder state is poisoned."))?;
            let old = control.child.take();
            control.generation = control.generation.wrapping_add(1);
            (control.generation, old)
        };

        if let Some(mut child) = old_child {
            let _ = child.kill();
            let _ = child.wait();
        }

        self.shared.generation.store(generation, Ordering::SeqCst);
        self.shared.eof.store(false, Ordering::Relaxed);
        self.shared.finished.store(false, Ordering::Relaxed);
        if let Ok(mut error) = self.shared.error.lock() {
            *error = None;
        }
        if let Ok(mut ring) = self.shared.ring.lock() {
            ring.clear();
        }

        let mut command = hidden_command(&self.ffmpeg);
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
            .arg(&self.path)
            .arg("-map")
            .arg("0:a:0")
            .arg("-vn")
            .arg("-sn")
            .arg("-dn")
            .arg("-ac")
            .arg("2")
            .arg("-ar")
            .arg(self.rate.to_string())
            .arg("-f")
            .arg("f32le")
            .arg("-acodec")
            .arg("pcm_f32le")
            .arg("pipe:1")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = command
            .spawn()
            .with_context(|| format!("Could not start FFmpeg audio ({})", self.ffmpeg.display()))?;
        let stdout = child.stdout.take().context("No audio output from FFmpeg")?;
        let child_stderr = child.stderr.take();
        if let Some(mut stderr) = child_stderr {
            let shared = self.shared.clone();
            thread::spawn(move || {
                let mut reader = BufReader::new(&mut stderr);
                let mut text = String::new();
                let _ = reader.read_to_string(&mut text);
                if !text.trim().is_empty() && shared.generation.load(Ordering::SeqCst) == generation
                {
                    if let Ok(mut slot) = shared.error.lock() {
                        *slot = Some(text.trim().to_owned());
                    }
                }
            });
        }

        {
            let mut control = self
                .control
                .lock()
                .map_err(|_| anyhow::anyhow!("Audio decoder state is poisoned."))?;
            if control.generation == generation {
                control.child = Some(child);
            } else {
                let _ = child.kill();
            }
        }

        let shared = self.shared.clone();
        thread::Builder::new()
            .name("lumen-audio".to_owned())
            .spawn(move || read_audio(stdout, shared, generation))
            .context("Could not start the audio reader thread")?;

        Ok(())
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.shared.playing.store(false, Ordering::Relaxed);
        self.shared.generation.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut control) = self.control.lock() {
            if let Some(mut child) = control.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

fn read_audio(mut stdout: impl Read, shared: Arc<Shared>, generation: u64) {
    let mut reader = BufReader::with_capacity(64 * 1024, &mut stdout);
    let mut byte_buffer = vec![0u8; 32 * 1024];

    loop {
        if shared.generation.load(Ordering::SeqCst) != generation {
            return;
        }

        let mut filled = 0usize;
        let mut reached_eof = false;
        while filled < byte_buffer.len() {
            match reader.read(&mut byte_buffer[filled..]) {
                Ok(0) => {
                    reached_eof = true;
                    break;
                }
                Ok(count) => filled += count,
                Err(_) => {
                    reached_eof = true;
                    break;
                }
            }
        }

        if filled >= 4 {
            let usable = filled / 4 * 4;
            let mut samples = Vec::with_capacity(usable / 4);
            for chunk in byte_buffer[..usable].chunks_exact(4) {
                samples.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
            }

            let mut offset = 0usize;
            while offset < samples.len() {
                if shared.generation.load(Ordering::SeqCst) != generation {
                    return;
                }

                let pushed = {
                    let mut ring = match shared.ring.lock() {
                        Ok(ring) => ring,
                        Err(_) => return,
                    };
                    if shared.generation.load(Ordering::SeqCst) != generation {
                        return;
                    }
                    let space = shared.capacity_samples.saturating_sub(ring.len());
                    if space == 0 {
                        0
                    } else {
                        let take = space.min(samples.len() - offset);
                        ring.extend(samples[offset..offset + take].iter().copied());
                        take
                    }
                };

                if pushed == 0 {
                    thread::sleep(Duration::from_millis(4));
                } else {
                    offset += pushed;
                }
            }
        }

        if reached_eof {
            if shared.generation.load(Ordering::SeqCst) == generation {
                shared.eof.store(true, Ordering::Relaxed);
            }
            return;
        }
    }
}

fn render_stereo(shared: &Shared, frames: usize, scratch: &mut Vec<f32>) -> usize {
    scratch.clear();
    scratch.resize(frames * 2, 0.0);

    if !shared.playing.load(Ordering::Relaxed) {
        return 0;
    }

    let muted = shared.muted.load(Ordering::Relaxed);
    let mut ring = match shared.ring.lock() {
        Ok(ring) => ring,
        Err(_) => return 0,
    };
    let available_frames = ring.len() / 2;
    let take = available_frames.min(frames);
    for index in 0..take {
        let left = ring.pop_front().unwrap_or(0.0);
        let right = ring.pop_front().unwrap_or(0.0);
        if muted {
            scratch[index * 2] = 0.0;
            scratch[index * 2 + 1] = 0.0;
        } else {
            scratch[index * 2] = left.clamp(-1.0, 1.0);
            scratch[index * 2 + 1] = right.clamp(-1.0, 1.0);
        }
    }
    shared
        .consumed_frames
        .fetch_add(take as u64, Ordering::Relaxed);

    if take == 0 && shared.eof.load(Ordering::Relaxed) && ring.is_empty() {
        shared.finished.store(true, Ordering::Relaxed);
    }
    take
}

fn fill_f32(shared: &Shared, data: &mut [f32], channels: usize, scratch: &mut Vec<f32>) {
    let frames = data.len() / channels.max(1);
    let filled = render_stereo(shared, frames, scratch);
    for frame in 0..frames {
        let left = scratch.get(frame * 2).copied().unwrap_or(0.0);
        let right = scratch.get(frame * 2 + 1).copied().unwrap_or(0.0);
        let base = frame * channels;
        for channel in 0..channels {
            data[base + channel] = if channel == 0 {
                left
            } else if channel == 1 {
                right
            } else {
                0.0
            };
        }
    }
    if filled < frames {
        // Already zero-filled by the scratch buffer.
    }
}

fn fill_i16(shared: &Shared, data: &mut [i16], channels: usize, scratch: &mut Vec<f32>) {
    let frames = data.len() / channels.max(1);
    let _ = render_stereo(shared, frames, scratch);
    for frame in 0..frames {
        let left = scratch.get(frame * 2).copied().unwrap_or(0.0);
        let right = scratch.get(frame * 2 + 1).copied().unwrap_or(0.0);
        let base = frame * channels;
        for channel in 0..channels {
            let sample = if channel == 0 {
                left
            } else if channel == 1 {
                right
            } else {
                0.0
            };
            data[base + channel] = (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
        }
    }
}

fn fill_u16(shared: &Shared, data: &mut [u16], channels: usize, scratch: &mut Vec<f32>) {
    let frames = data.len() / channels.max(1);
    let _ = render_stereo(shared, frames, scratch);
    for frame in 0..frames {
        let left = scratch.get(frame * 2).copied().unwrap_or(0.0);
        let right = scratch.get(frame * 2 + 1).copied().unwrap_or(0.0);
        let base = frame * channels;
        for channel in 0..channels {
            let sample = if channel == 0 {
                left
            } else if channel == 1 {
                right
            } else {
                0.0
            };
            data[base + channel] = ((sample.clamp(-1.0, 1.0) * 0.5 + 0.5) * u16::MAX as f32) as u16;
        }
    }
}

fn fill_i32(shared: &Shared, data: &mut [i32], channels: usize, scratch: &mut Vec<f32>) {
    let frames = data.len() / channels.max(1);
    let _ = render_stereo(shared, frames, scratch);
    for frame in 0..frames {
        let left = scratch.get(frame * 2).copied().unwrap_or(0.0);
        let right = scratch.get(frame * 2 + 1).copied().unwrap_or(0.0);
        let base = frame * channels;
        for channel in 0..channels {
            let sample = if channel == 0 {
                left
            } else if channel == 1 {
                right
            } else {
                0.0
            };
            data[base + channel] = (sample.clamp(-1.0, 1.0) * i32::MAX as f32) as i32;
        }
    }
}
