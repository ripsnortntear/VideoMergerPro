use std::fs;
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscodePreset {
    Fast,
    HighQuality,
    Draft,
}

impl TranscodePreset {
    pub fn label(self) -> &'static str {
        match self {
            Self::Fast => "Fast (Standard)",
            Self::HighQuality => "High Quality (Slower)",
            Self::Draft => "Draft (Smaller Size)",
        }
    }

    pub fn ffmpeg_params(self) -> (&'static str, &'static str) {
        match self {
            Self::Fast => ("fast", "23"),
            Self::HighQuality => ("slow", "18"),
            Self::Draft => ("veryfast", "28"),
        }
    }
}

#[derive(Debug, Clone)]
pub enum MergeEvent {
    Status(String),
    Progress(u8),
    Finished(Result<(), String>),
}

pub struct MergeHandle {
    pub rx: Receiver<MergeEvent>,
    cancelled: Arc<AtomicBool>,
    active_child: Arc<Mutex<Option<u32>>>,
}

impl MergeHandle {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Ok(guard) = self.active_child.lock() {
            if let Some(pid) = *guard {
                kill_pid(pid);
            }
        }
    }
}

pub fn hide_console(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

#[cfg(windows)]
fn kill_pid(pid: u32) {
    let mut cmd = Command::new("taskkill");
    cmd.args(["/PID", &pid.to_string(), "/F", "/T"]);
    hide_console(&mut cmd);
    let _ = cmd.output();
}

#[cfg(not(windows))]
fn kill_pid(pid: u32) {
    let _ = Command::new("kill").args(["-9", &pid.to_string()]).output();
}

pub fn start_merge(
    ffmpeg_path: PathBuf,
    ffprobe_path: PathBuf,
    input_files: Vec<PathBuf>,
    output_file: PathBuf,
    preset: TranscodePreset,
    ctx: egui::Context,
) -> MergeHandle {
    let (tx, rx) = mpsc::channel();
    let cancelled = Arc::new(AtomicBool::new(false));
    let active_child = Arc::new(Mutex::new(None));

    let cancelled_clone = Arc::clone(&cancelled);
    let active_child_clone = Arc::clone(&active_child);

    thread::spawn(move || {
        let send = |evt: MergeEvent| {
            let _ = tx.send(evt);
            ctx.request_repaint();
        };

        let result = run_merge_pipeline(
            &ffmpeg_path,
            &ffprobe_path,
            &input_files,
            &output_file,
            preset,
            &cancelled_clone,
            &active_child_clone,
            &send,
        );

        send(MergeEvent::Finished(result));
    });

    MergeHandle {
        rx,
        cancelled,
        active_child,
    }
}

#[allow(clippy::too_many_arguments)]
fn run_merge_pipeline<F>(
    ffmpeg_path: &Path,
    ffprobe_path: &Path,
    input_files: &[PathBuf],
    output_file: &Path,
    preset: TranscodePreset,
    cancelled: &AtomicBool,
    active_child: &Mutex<Option<u32>>,
    send: &F,
) -> Result<(), String>
where
    F: Fn(MergeEvent),
{
    send(MergeEvent::Status("Analyzing input clips...".to_string()));
    send(MergeEvent::Progress(0));

    let total_duration_ms = probe_total_duration_ms(ffprobe_path, input_files, cancelled);
    if cancelled.load(Ordering::SeqCst) {
        return Err("Merge aborted by user.".to_string());
    }

    send(MergeEvent::Status(
        "Attempting lossless stream-copy merge...".to_string(),
    ));

    match execute_stream_copy(ffmpeg_path, input_files, output_file, cancelled, active_child) {
        Ok(true) => {
            send(MergeEvent::Progress(100));
            return Ok(());
        }
        Ok(false) => {
            if cancelled.load(Ordering::SeqCst) {
                return Err("Merge aborted by user.".to_string());
            }
            send(MergeEvent::Status(
                "Codecs vary across clips. Transcoding to match...".to_string(),
            ));
        }
        Err(e) => return Err(e),
    }

    execute_transcode(
        ffmpeg_path,
        input_files,
        output_file,
        preset,
        total_duration_ms,
        cancelled,
        active_child,
        send,
    )
}

fn probe_total_duration_ms(
    ffprobe_path: &Path,
    input_files: &[PathBuf],
    cancelled: &AtomicBool,
) -> u64 {
    let mut total_ms: u64 = 0;
    for file in input_files {
        if cancelled.load(Ordering::SeqCst) {
            break;
        }
        let mut cmd = Command::new(ffprobe_path);
        cmd.args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
        ])
        .arg(file)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
        hide_console(&mut cmd);

        if let Ok(out) = cmd.output() {
            if let Ok(text) = String::from_utf8(out.stdout) {
                if let Ok(sec) = text.trim().parse::<f64>() {
                    if sec.is_finite() && sec > 0.0 {
                        total_ms += (sec * 1000.0) as u64;
                    }
                }
            }
        }
    }
    total_ms
}

fn execute_stream_copy(
    ffmpeg_path: &Path,
    input_files: &[PathBuf],
    output_file: &Path,
    cancelled: &AtomicBool,
    active_child: &Mutex<Option<u32>>,
) -> Result<bool, String> {
    let mut temp_file = tempfile::Builder::new()
        .prefix("videomerger_concat_")
        .suffix(".txt")
        .tempfile()
        .map_err(|e| format!("Failed to create temporary concat list: {e}"))?;

    for f in input_files {
        let escaped = f.to_string_lossy().replace('\'', "'\\''");
        writeln!(temp_file, "file '{escaped}'")
            .map_err(|e| format!("Failed to write concat list: {e}"))?;
    }
    temp_file
        .flush()
        .map_err(|e| format!("Failed to flush concat list: {e}"))?;

    let list_path = temp_file.into_temp_path();

    let mut cmd = Command::new(ffmpeg_path);
    cmd.args(["-y", "-f", "concat", "-safe", "0", "-i"])
        .arg(&list_path)
        .args(["-c", "copy", "-movflags", "+faststart"])
        .arg(output_file)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    hide_console(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|_| "Failed to start FFmpeg process. Check FFmpeg installation.".to_string())?;

    set_active_child(active_child, Some(&child));
    let status = child.wait();
    set_active_child(active_child, None);

    let _ = fs::remove_file(&list_path);

    if cancelled.load(Ordering::SeqCst) {
        return Err("Merge aborted by user.".to_string());
    }

    match status {
        Ok(s) if s.success() => Ok(true),
        Ok(_) => Ok(false),
        Err(e) => Err(format!("Failed waiting on FFmpeg process: {e}")),
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_transcode<F>(
    ffmpeg_path: &Path,
    input_files: &[PathBuf],
    output_file: &Path,
    preset: TranscodePreset,
    total_duration_ms: u64,
    cancelled: &AtomicBool,
    active_child: &Mutex<Option<u32>>,
    send: &F,
) -> Result<(), String>
where
    F: Fn(MergeEvent),
{
    let (preset_val, crf_val) = preset.ffmpeg_params();

    let mut cmd = Command::new(ffmpeg_path);
    cmd.arg("-y");

    let mut filter_complex = String::new();
    for (i, file) in input_files.iter().enumerate() {
        cmd.arg("-i").arg(file);
        filter_complex.push_str(&format!(
            "[{i}:v]scale=1920:1080:force_original_aspect_ratio=decrease,\
             pad=1920:1080:(ow-iw)/2:(oh-ih)/2,setsar=1[v{i}];\
             [{i}:a]aformat=sample_rates=48000:channel_layouts=stereo[a{i}];"
        ));
    }

    for i in 0..input_files.len() {
        filter_complex.push_str(&format!("[v{i}][a{i}]"));
    }
    filter_complex.push_str(&format!(
        "concat=n={}:v=1:a=1[outv][outa]",
        input_files.len()
    ));

    cmd.args([
        "-filter_complex",
        &filter_complex,
        "-map",
        "[outv]",
        "-map",
        "[outa]",
        "-c:v",
        "libx264",
        "-preset",
        preset_val,
        "-crf",
        crf_val,
        "-c:a",
        "aac",
        "-b:a",
        "192k",
        "-movflags",
        "+faststart",
    ])
    .arg(output_file)
    .stdout(Stdio::null())
    .stderr(Stdio::piped());
    hide_console(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|_| "Failed to start FFmpeg process. Check FFmpeg installation.".to_string())?;

    set_active_child(active_child, Some(&child));

    let mut last_error_output = String::new();
    if let Some(stderr) = child.stderr.take() {
        let mut reader = BufReader::new(stderr);
        let mut buf = [0u8; 4096];
        let mut pending = String::new();

        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let chunk = String::from_utf8_lossy(&buf[..n]);
                    last_error_output.push_str(&chunk);
                    if last_error_output.len() > 2000 {
                        let start = last_error_output.len() - 2000;
                        let safe_start = last_error_output.ceil_char_boundary_compat(start);
                        last_error_output = last_error_output[safe_start..].to_string();
                    }

                    pending.push_str(&chunk);
                    while let Some(pos) = pending.find(['\r', '\n']) {
                        let line = pending[..pos].to_string();
                        pending = pending[pos + 1..].to_string();
                        if let Some(pct) = parse_progress_percent(&line, total_duration_ms) {
                            send(MergeEvent::Progress(pct));
                        }
                    }
                }
                Err(_) => break,
            }
        }
    }

    let status = child.wait();
    set_active_child(active_child, None);

    if cancelled.load(Ordering::SeqCst) {
        return Err("Merge aborted by user.".to_string());
    }

    match status {
        Ok(s) if s.success() => {
            send(MergeEvent::Progress(100));
            Ok(())
        }
        Ok(s) => {
            let tail_start = last_error_output.len().saturating_sub(400);
            let safe_start = last_error_output.ceil_char_boundary_compat(tail_start);
            Err(format!(
                "Transcode failed (exit code {}):\n{}",
                s.code().unwrap_or(-1),
                &last_error_output[safe_start..]
            ))
        }
        Err(e) => Err(format!("Failed waiting on FFmpeg process: {e}")),
    }
}

fn set_active_child(slot: &Mutex<Option<u32>>, child: Option<&Child>) {
    if let Ok(mut guard) = slot.lock() {
        *guard = child.map(Child::id);
    }
}

pub fn parse_progress_percent(line: &str, total_duration_ms: u64) -> Option<u8> {
    if total_duration_ms == 0 {
        return None;
    }
    let idx = line.find("time=")?;
    let rest = &line[idx + 5..];
    let token = rest.split_whitespace().next()?;
    let mut parts = token.split(':');
    let hours: u64 = parts.next()?.parse().ok()?;
    let mins: u64 = parts.next()?.parse().ok()?;
    let secs: f64 = parts.next()?.parse().ok()?;
    if !secs.is_finite() || secs < 0.0 {
        return None;
    }
    let current_ms = hours * 3_600_000 + mins * 60_000 + (secs * 1000.0) as u64;
    let pct = ((current_ms.saturating_mul(100)) / total_duration_ms).min(99) as u8;
    Some(pct)
}

trait StrBoundaryExt {
    fn ceil_char_boundary_compat(&self, index: usize) -> usize;
}

impl StrBoundaryExt for str {
    fn ceil_char_boundary_compat(&self, mut index: usize) -> usize {
        if index >= self.len() {
            return self.len();
        }
        while !self.is_char_boundary(index) {
            index += 1;
        }
        index
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ffmpeg_time_progress() {
        let line = "frame=  120 fps= 60 q=28.0 size=    1024kB time=00:00:30.50 bitrate= 275.0kbits/s speed=2.0x";
        assert_eq!(parse_progress_percent(line, 61_000), Some(50));
        assert_eq!(parse_progress_percent(line, 30_000), Some(99));
        assert_eq!(parse_progress_percent(line, 0), None);
        assert_eq!(parse_progress_percent("no time here", 60_000), None);
    }
}
