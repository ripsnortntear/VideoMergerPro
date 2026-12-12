use crate::merge_engine::hide_console;
use serde::Deserialize;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const PREVIEW_FPS: f64 = 20.0;
const MAX_PREVIEW_WIDTH: u32 = 640;

#[derive(Debug, Clone, Default)]
pub struct ClipMetadata {
    pub duration_secs: f64,
    pub width: u32,
    pub height: u32,
    pub video_codec: String,
    pub audio_codec: String,
}

impl ClipMetadata {
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if self.width > 0 && self.height > 0 {
            parts.push(format!("{}x{}", self.width, self.height));
        }
        if !self.video_codec.is_empty() {
            parts.push(self.video_codec.clone());
        }
        if !self.audio_codec.is_empty() {
            parts.push(self.audio_codec.clone());
        }
        parts.join("  •  ")
    }
}

#[derive(Debug)]
pub enum PreviewEvent {
    Metadata(ClipMetadata),
    Frame {
        width: usize,
        height: usize,
        rgba: Vec<u8>,
        position_secs: f64,
    },
    PlaybackEnded,
}

pub struct PreviewPlayer {
    current_path: Option<PathBuf>,
    metadata: ClipMetadata,
    playing: bool,
    position_secs: f64,
    stop_flag: Option<Arc<AtomicBool>>,
    rx: Option<Receiver<PreviewEvent>>,
    texture: Option<egui::TextureHandle>,
}

impl Default for PreviewPlayer {
    fn default() -> Self {
        Self {
            current_path: None,
            metadata: ClipMetadata::default(),
            playing: false,
            position_secs: 0.0,
            stop_flag: None,
            rx: None,
            texture: None,
        }
    }
}

impl Drop for PreviewPlayer {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

impl PreviewPlayer {
    pub fn is_playing(&self) -> bool {
        self.playing
    }

    pub fn position_secs(&self) -> f64 {
        self.position_secs
    }

    pub fn duration_secs(&self) -> f64 {
        self.metadata.duration_secs
    }

    pub fn metadata(&self) -> &ClipMetadata {
        &self.metadata
    }

    pub fn texture(&self) -> Option<&egui::TextureHandle> {
        self.texture.as_ref()
    }

    pub fn has_clip(&self) -> bool {
        self.current_path.is_some()
    }

    pub fn load_clip(
        &mut self,
        ffmpeg: &Path,
        ffprobe: &Path,
        path: PathBuf,
        ctx: egui::Context,
    ) {
        self.stop_worker();
        self.current_path = Some(path.clone());
        self.metadata = ClipMetadata::default();
        self.playing = false;
        self.position_secs = 0.0;
        self.texture = None;

        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop);
        let ffmpeg = ffmpeg.to_path_buf();
        let ffprobe = ffprobe.to_path_buf();

        thread::spawn(move || {
            let meta = probe_clip(&ffprobe, &path);
            if stop_clone.load(Ordering::SeqCst) {
                return;
            }
            let (pw, ph) = preview_dimensions(meta.width, meta.height);
            let _ = tx.send(PreviewEvent::Metadata(meta));
            ctx.request_repaint();

            if let Some(rgba) = decode_single_frame(&ffmpeg, &path, 0.0, pw, ph) {
                if !stop_clone.load(Ordering::SeqCst) {
                    let _ = tx.send(PreviewEvent::Frame {
                        width: pw as usize,
                        height: ph as usize,
                        rgba,
                        position_secs: 0.0,
                    });
                    ctx.request_repaint();
                }
            }
        });

        self.stop_flag = Some(stop);
        self.rx = Some(rx);
    }

    pub fn toggle_play(&mut self, ffmpeg: &Path, ctx: egui::Context) {
        if self.playing {
            self.pause();
        } else {
            self.play(ffmpeg, ctx);
        }
    }

    pub fn play(&mut self, ffmpeg: &Path, ctx: egui::Context) {
        let Some(path) = self.current_path.clone() else {
            return;
        };

        if self.metadata.duration_secs > 0.0
            && self.position_secs >= self.metadata.duration_secs - 0.1
        {
            self.position_secs = 0.0;
        }

        self.stop_worker();
        self.playing = true;

        let (pw, ph) = preview_dimensions(self.metadata.width, self.metadata.height);
        let start_pos = self.position_secs;
        let ffmpeg = ffmpeg.to_path_buf();
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop);

        thread::spawn(move || {
            stream_frames(&ffmpeg, &path, start_pos, pw, ph, &stop_clone, &tx, &ctx);
        });

        self.stop_flag = Some(stop);
        self.rx = Some(rx);
    }

    pub fn pause(&mut self) {
        self.playing = false;
        self.stop_worker();
    }

    pub fn stop(&mut self) {
        self.playing = false;
        self.position_secs = 0.0;
        self.stop_worker();
    }

    pub fn clear(&mut self) {
        self.stop();
        self.current_path = None;
        self.metadata = ClipMetadata::default();
        self.texture = None;
    }

    pub fn seek(&mut self, ffmpeg: &Path, secs: f64, ctx: egui::Context) {
        let clamped = secs.clamp(0.0, self.metadata.duration_secs.max(0.0));
        self.position_secs = clamped;

        if self.playing {
            self.play(ffmpeg, ctx);
            return;
        }

        let Some(path) = self.current_path.clone() else {
            return;
        };
        self.stop_worker();

        let (pw, ph) = preview_dimensions(self.metadata.width, self.metadata.height);
        let ffmpeg = ffmpeg.to_path_buf();
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop);

        thread::spawn(move || {
            if let Some(rgba) = decode_single_frame(&ffmpeg, &path, clamped, pw, ph) {
                if !stop_clone.load(Ordering::SeqCst) {
                    let _ = tx.send(PreviewEvent::Frame {
                        width: pw as usize,
                        height: ph as usize,
                        rgba,
                        position_secs: clamped,
                    });
                    ctx.request_repaint();
                }
            }
        });

        self.stop_flag = Some(stop);
        self.rx = Some(rx);
    }

    pub fn poll(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.rx.as_ref() else {
            return;
        };

        let mut latest_frame = None;
        let mut ended = false;

        while let Ok(evt) = rx.try_recv() {
            match evt {
                PreviewEvent::Metadata(meta) => {
                    self.metadata = meta;
                }
                PreviewEvent::Frame {
                    width,
                    height,
                    rgba,
                    position_secs,
                } => {
                    self.position_secs = position_secs;
                    latest_frame = Some((width, height, rgba));
                }
                PreviewEvent::PlaybackEnded => {
                    ended = true;
                }
            }
        }

        if let Some((w, h, rgba)) = latest_frame {
            let color_image = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
            match &mut self.texture {
                Some(tex) => tex.set(color_image, egui::TextureOptions::LINEAR),
                None => {
                    self.texture = Some(ctx.load_texture(
                        "clip_preview_frame",
                        color_image,
                        egui::TextureOptions::LINEAR,
                    ));
                }
            }
        }

        if ended {
            self.playing = false;
            self.stop_worker();
        }
    }

    fn stop_worker(&mut self) {
        if let Some(flag) = self.stop_flag.take() {
            flag.store(true, Ordering::SeqCst);
        }
        self.rx = None;
    }
}

fn preview_dimensions(src_w: u32, src_h: u32) -> (u32, u32) {
    if src_w == 0 || src_h == 0 {
        return (640, 360);
    }
    let scale = (MAX_PREVIEW_WIDTH as f64 / src_w as f64).min(1.0);
    let w = ((src_w as f64 * scale) as u32 / 2 * 2).max(2);
    let h = ((src_h as f64 * scale) as u32 / 2 * 2).max(2);
    (w, h)
}

#[derive(Deserialize)]
struct FfprobeOutput {
    format: Option<FfprobeFormat>,
    streams: Option<Vec<FfprobeStream>>,
}

#[derive(Deserialize)]
struct FfprobeFormat {
    duration: Option<String>,
}

#[derive(Deserialize)]
struct FfprobeStream {
    codec_type: Option<String>,
    codec_name: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
}

fn probe_clip(ffprobe: &Path, path: &Path) -> ClipMetadata {
    let mut cmd = Command::new(ffprobe);
    cmd.args([
        "-v",
        "quiet",
        "-print_format",
        "json",
        "-show_format",
        "-show_streams",
    ])
    .arg(path)
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    hide_console(&mut cmd);

    let Ok(out) = cmd.output() else {
        return ClipMetadata::default();
    };
    let Ok(parsed) = serde_json::from_slice::<FfprobeOutput>(&out.stdout) else {
        return ClipMetadata::default();
    };

    let mut meta = ClipMetadata::default();
    if let Some(fmt) = parsed.format {
        if let Some(d) = fmt.duration {
            meta.duration_secs = d.parse::<f64>().unwrap_or(0.0).max(0.0);
        }
    }
    if let Some(streams) = parsed.streams {
        for s in streams {
            match s.codec_type.as_deref() {
                Some("video") if meta.video_codec.is_empty() => {
                    meta.video_codec = s.codec_name.unwrap_or_default();
                    meta.width = s.width.unwrap_or(0);
                    meta.height = s.height.unwrap_or(0);
                }
                Some("audio") if meta.audio_codec.is_empty() => {
                    meta.audio_codec = s.codec_name.unwrap_or_default();
                }
                _ => {}
            }
        }
    }
    meta
}

fn decode_single_frame(
    ffmpeg: &Path,
    path: &Path,
    pos_secs: f64,
    width: u32,
    height: u32,
) -> Option<Vec<u8>> {
    let mut cmd = Command::new(ffmpeg);
    cmd.args([
        "-ss",
        &format!("{pos_secs:.3}"),
        "-i",
    ])
    .arg(path)
    .args([
        "-frames:v",
        "1",
        "-vf",
        &format!("scale={width}:{height}:flags=fast_bilinear"),
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgba",
        "-v",
        "error",
        "pipe:1",
    ])
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    hide_console(&mut cmd);

    let out = cmd.output().ok()?;
    let expected = (width as usize) * (height as usize) * 4;
    if out.stdout.len() >= expected {
        Some(out.stdout[..expected].to_vec())
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn stream_frames(
    ffmpeg: &Path,
    path: &Path,
    start_pos: f64,
    width: u32,
    height: u32,
    stop: &AtomicBool,
    tx: &mpsc::Sender<PreviewEvent>,
    ctx: &egui::Context,
) {
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-ss", &format!("{start_pos:.3}"), "-i"])
        .arg(path)
        .args([
            "-vf",
            &format!("scale={width}:{height}:flags=fast_bilinear,fps={PREVIEW_FPS}"),
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-v",
            "error",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    hide_console(&mut cmd);

    let Ok(mut child) = cmd.spawn() else {
        let _ = tx.send(PreviewEvent::PlaybackEnded);
        ctx.request_repaint();
        return;
    };

    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        let _ = tx.send(PreviewEvent::PlaybackEnded);
        ctx.request_repaint();
        return;
    };

    let frame_bytes = (width as usize) * (height as usize) * 4;
    let frame_interval = Duration::from_secs_f64(1.0 / PREVIEW_FPS);
    let started_at = Instant::now();
    let mut frame_index: u64 = 0;

    loop {
        if stop.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            return;
        }

        let mut buf = vec![0u8; frame_bytes];
        if stdout.read_exact(&mut buf).is_err() {
            break;
        }

        let target_time = frame_interval.mul_f64(frame_index as f64);
        let elapsed = started_at.elapsed();
        if target_time > elapsed {
            let wait = target_time - elapsed;
            if wait > Duration::from_millis(2) {
                thread::sleep(wait);
            }
        }

        if stop.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            return;
        }

        let pos = start_pos + (frame_index as f64 / PREVIEW_FPS);
        frame_index += 1;

        if tx
            .send(PreviewEvent::Frame {
                width: width as usize,
                height: height as usize,
                rgba: buf,
                position_secs: pos,
            })
            .is_err()
        {
            let _ = child.kill();
            let _ = child.wait();
            return;
        }
        ctx.request_repaint();
    }

    let _ = child.wait();
    let _ = tx.send(PreviewEvent::PlaybackEnded);
    ctx.request_repaint();
}

pub fn format_time(secs: f64) -> String {
    let total = secs.max(0.0) as u64;
    let hours = total / 3600;
    let mins = (total % 3600) / 60;
    let s = total % 60;
    if hours > 0 {
        format!("{hours:02}:{mins:02}:{s:02}")
    } else {
        format!("{mins:02}:{s:02}")
    }
}
