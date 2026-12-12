use crate::ffmpeg_manager::{
    self, FFmpegDownloadEvent, FFmpegDownloadHandle, FFmpegPaths,
};
use crate::merge_engine::{self, MergeEvent, MergeHandle, TranscodePreset};
use crate::preview::{self, PreviewPlayer};
use crate::updater::{
    self, UpdateCheckResult, UpdateDownloadEvent, UpdateDownloadHandle, UpdateInfo, APP_VERSION,
};
use crate::video_list::{format_size, VideoList, VALID_EXTENSIONS};

use eframe::egui;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::mpsc::Receiver;

#[derive(Debug, Default, Serialize, Deserialize)]
struct AppSettings {
    dark_mode: bool,
}

fn settings_path() -> Option<PathBuf> {
    directories::ProjectDirs::from("com", "MediaTools", "Video Merger Pro")
        .map(|dirs| dirs.config_dir().join("settings.json"))
}

fn load_settings() -> AppSettings {
    let Some(path) = settings_path() else {
        return AppSettings::default();
    };
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_settings(settings: &AppSettings) {
    if let Some(path) = settings_path() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(settings) {
            let _ = std::fs::write(path, json);
        }
    }
}

enum ActiveModal {
    Message {
        title: String,
        body: String,
    },
    About,
    ConfirmOverwrite {
        output_path: PathBuf,
    },
    FFmpegPrompt,
    FFmpegDownloading {
        status: String,
        received: u64,
        total: u64,
    },
    UpdatePrompt(UpdateInfo),
    UpdateDownloading {
        version: String,
        received: u64,
        total: u64,
    },
}

pub struct VideoMergerApp {
    video_list: VideoList,
    selected_index: Option<usize>,
    dragging_index: Option<usize>,

    output_path: String,
    preset: TranscodePreset,
    progress_percent: u8,
    status_text: String,
    dark_mode: bool,

    ffmpeg_paths: Option<FFmpegPaths>,
    ffmpeg_download: Option<FFmpegDownloadHandle>,

    merge_handle: Option<MergeHandle>,
    preview_player: PreviewPlayer,

    update_check_rx: Option<Receiver<(bool, UpdateCheckResult)>>,
    update_download: Option<UpdateDownloadHandle>,

    modal: Option<ActiveModal>,
    startup_initialized: bool,
}

impl VideoMergerApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let settings = load_settings();
        apply_theme(&cc.egui_ctx, settings.dark_mode);

        let ffmpeg_paths = ffmpeg_manager::detect_ffmpeg();
        let (status_text, initial_modal) = match &ffmpeg_paths {
            Some(paths) => (
                format!("FFmpeg detected: {}", paths.ffmpeg.display()),
                None,
            ),
            None => (
                "Warning: FFmpeg is missing. Merging is disabled until available.".to_string(),
                Some(ActiveModal::FFmpegPrompt),
            ),
        };

        Self {
            video_list: VideoList::new(),
            selected_index: None,
            dragging_index: None,
            output_path: String::new(),
            preset: TranscodePreset::Fast,
            progress_percent: 0,
            status_text,
            dark_mode: settings.dark_mode,
            ffmpeg_paths,
            ffmpeg_download: None,
            merge_handle: None,
            preview_player: PreviewPlayer::default(),
            update_check_rx: None,
            update_download: None,
            modal: initial_modal,
            startup_initialized: false,
        }
    }

    fn is_merging(&self) -> bool {
        self.merge_handle.is_some()
    }

    fn poll_background_tasks(&mut self, ctx: &egui::Context) {
        if !self.startup_initialized {
            self.startup_initialized = true;
            self.update_check_rx = Some(updater::check_for_updates(false, ctx.clone()));
        }

        // Poll preview player
        self.preview_player.poll(ctx);

        // Poll merge engine
        let mut merge_done = false;
        if let Some(handle) = &self.merge_handle {
            while let Ok(evt) = handle.rx.try_recv() {
                match evt {
                    MergeEvent::Status(s) => self.status_text = s,
                    MergeEvent::Progress(p) => self.progress_percent = p,
                    MergeEvent::Finished(res) => {
                        merge_done = true;
                        match res {
                            Ok(()) => {
                                self.progress_percent = 100;
                                self.status_text = "Merge operation complete.".to_string();
                                self.modal = Some(ActiveModal::Message {
                                    title: "Done".to_string(),
                                    body: "Video files were successfully merged!".to_string(),
                                });
                            }
                            Err(err) => {
                                self.status_text = format!("Process stopped: {err}");
                                self.modal = Some(ActiveModal::Message {
                                    title: "Merge Error".to_string(),
                                    body: err,
                                });
                            }
                        }
                    }
                }
            }
        }
        if merge_done {
            self.merge_handle = None;
        }

        // Poll FFmpeg download
        let mut ffmpeg_done = false;
        if let Some(handle) = &self.ffmpeg_download {
            while let Ok(evt) = handle.rx.try_recv() {
                match evt {
                    FFmpegDownloadEvent::Status(msg) => {
                        if let Some(ActiveModal::FFmpegDownloading { status, .. }) = &mut self.modal
                        {
                            *status = msg;
                        }
                    }
                    FFmpegDownloadEvent::Progress { received, total } => {
                        if let Some(ActiveModal::FFmpegDownloading {
                            received: r,
                            total: t,
                            ..
                        }) = &mut self.modal
                        {
                            *r = received;
                            *t = total;
                        }
                    }
                    FFmpegDownloadEvent::Finished(res) => {
                        ffmpeg_done = true;
                        match res {
                            Ok(paths) => {
                                self.status_text =
                                    format!("FFmpeg detected: {}", paths.ffmpeg.display());
                                self.ffmpeg_paths = Some(paths);
                                self.modal = Some(ActiveModal::Message {
                                    title: "Success".to_string(),
                                    body: "FFmpeg configured successfully.".to_string(),
                                });
                            }
                            Err(err) => {
                                self.status_text = "Error: FFmpeg configuration failed.".to_string();
                                self.modal = Some(ActiveModal::Message {
                                    title: "Setup Failed".to_string(),
                                    body: format!("Could not set up FFmpeg:\n{err}"),
                                });
                            }
                        }
                    }
                }
            }
        }
        if ffmpeg_done {
            self.ffmpeg_download = None;
        }

        // Poll update check
        let mut check_done = false;
        if let Some(rx) = &self.update_check_rx {
            if let Ok((manual, res)) = rx.try_recv() {
                check_done = true;
                match res {
                    UpdateCheckResult::Available(info) => {
                        if self.modal.is_none() || manual {
                            self.modal = Some(ActiveModal::UpdatePrompt(info));
                        }
                    }
                    UpdateCheckResult::UpToDate(ver) => {
                        if manual {
                            self.modal = Some(ActiveModal::Message {
                                title: "Up to Date".to_string(),
                                body: format!("You are running the latest version (v{ver})."),
                            });
                        }
                    }
                    UpdateCheckResult::Failed(err) => {
                        if manual {
                            self.modal = Some(ActiveModal::Message {
                                title: "Update Check".to_string(),
                                body: format!("Unable to check for updates:\n{err}"),
                            });
                        }
                    }
                }
            }
        }
        if check_done {
            self.update_check_rx = None;
        }

        // Poll update download
        let mut update_done = false;
        if let Some(handle) = &self.update_download {
            while let Ok(evt) = handle.rx.try_recv() {
                match evt {
                    UpdateDownloadEvent::Progress { received, total } => {
                        if let Some(ActiveModal::UpdateDownloading {
                            received: r,
                            total: t,
                            ..
                        }) = &mut self.modal
                        {
                            *r = received;
                            *t = total;
                        }
                    }
                    UpdateDownloadEvent::Finished(res) => {
                        update_done = true;
                        match res {
                            Ok(installer_path) => {
                                self.modal = None;
                                if let Err(e) = updater::launch_installer_and_exit(&installer_path) {
                                    self.modal = Some(ActiveModal::Message {
                                        title: "Update Error".to_string(),
                                        body: e,
                                    });
                                }
                            }
                            Err(err) => {
                                self.modal = Some(ActiveModal::Message {
                                    title: "Update Error".to_string(),
                                    body: err,
                                });
                            }
                        }
                    }
                }
            }
        }
        if update_done {
            self.update_download = None;
        }
    }

    fn handle_file_drops(&mut self, ctx: &egui::Context) {
        if self.is_merging() {
            return;
        }

        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });

        if !dropped.is_empty() {
            let was_empty = self.video_list.is_empty();
            let added = self.video_list.add_paths(dropped);
            if added > 0 && was_empty {
                self.select_clip(Some(0), ctx);
            }
        }
    }

    fn select_clip(&mut self, idx: Option<usize>, ctx: &egui::Context) {
        self.selected_index = idx;
        if let Some(i) = idx {
            if let Some(item) = self.video_list.get(i) {
                if let Some(paths) = &self.ffmpeg_paths {
                    self.preview_player.load_clip(
                        &paths.ffmpeg,
                        &paths.ffprobe,
                        item.file_path.clone(),
                        ctx.clone(),
                    );
                }
                return;
            }
        }
        self.preview_player.clear();
    }

    fn add_videos_dialog(&mut self, ctx: &egui::Context) {
        if let Some(files) = rfd::FileDialog::new()
            .set_title("Select Video Files")
            .add_filter("Video Files", VALID_EXTENSIONS)
            .pick_files()
        {
            let was_empty = self.video_list.is_empty();
            let added = self.video_list.add_paths(files);
            if added > 0 && was_empty {
                self.select_clip(Some(0), ctx);
            }
        }
    }

    fn add_folder_dialog(&mut self, ctx: &egui::Context) {
        if let Some(folder) = rfd::FileDialog::new()
            .set_title("Select Folder Containing Videos")
            .pick_folder()
        {
            let was_empty = self.video_list.is_empty();
            let added = self.video_list.add_paths([folder]);
            if added > 0 && was_empty {
                self.select_clip(Some(0), ctx);
            }
        }
    }

    fn browse_output_dialog(&mut self) {
        if let Some(mut path) = rfd::FileDialog::new()
            .set_title("Select Destination Video")
            .add_filter("MP4 Video", &["mp4"])
            .save_file()
        {
            let has_mp4 = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("mp4"))
                .unwrap_or(false);
            if !has_mp4 {
                let mut s = path.as_os_str().to_os_string();
                s.push(".mp4");
                path = PathBuf::from(s);
            }
            self.output_path = path.to_string_lossy().to_string();
        }
    }

    fn try_start_merge(&mut self, ctx: &egui::Context) {
        if self.ffmpeg_paths.is_none() {
            if let Some(paths) = ffmpeg_manager::detect_ffmpeg() {
                self.ffmpeg_paths = Some(paths);
            } else {
                self.modal = Some(ActiveModal::FFmpegPrompt);
                return;
            }
        }

        if self.video_list.len() < 2 {
            self.modal = Some(ActiveModal::Message {
                title: "Insufficient Files".to_string(),
                body: "Please add at least two videos to merge.".to_string(),
            });
            return;
        }

        let trimmed = self.output_path.trim();
        if trimmed.is_empty() {
            self.modal = Some(ActiveModal::Message {
                title: "Output Path Missing".to_string(),
                body: "Please specify an output file destination.".to_string(),
            });
            return;
        }

        let out_path = PathBuf::from(trimmed);
        let abs_out = std::fs::canonicalize(&out_path).unwrap_or_else(|_| out_path.clone());
        let out_key = abs_out.to_string_lossy().to_lowercase();

        for in_file in self.video_list.file_paths() {
            let abs_in = std::fs::canonicalize(&in_file).unwrap_or(in_file);
            if abs_in.to_string_lossy().to_lowercase() == out_key {
                self.modal = Some(ActiveModal::Message {
                    title: "Invalid Output Path".to_string(),
                    body: "Output file cannot overwrite one of the input video files.".to_string(),
                });
                return;
            }
        }

        if out_path.exists() {
            self.modal = Some(ActiveModal::ConfirmOverwrite {
                output_path: out_path,
            });
            return;
        }

        self.begin_merge(out_path, ctx);
    }

    fn begin_merge(&mut self, output_path: PathBuf, ctx: &egui::Context) {
        let Some(paths) = self.ffmpeg_paths.clone() else {
            return;
        };

        self.preview_player.stop();
        self.progress_percent = 0;

        let handle = merge_engine::start_merge(
            paths.ffmpeg,
            paths.ffprobe,
            self.video_list.file_paths(),
            output_path,
            self.preset,
            ctx.clone(),
        );
        self.merge_handle = Some(handle);
    }

    fn render_menu_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("menu_bar").show(ctx, |ui| {
            egui::menu::bar(ui, |ui| {
                ui.menu_button("File", |ui| {
                    let enabled = !self.is_merging();
                    if ui
                        .add_enabled(enabled, egui::Button::new("Add Videos..."))
                        .clicked()
                    {
                        ui.close_menu();
                        self.add_videos_dialog(ctx);
                    }
                    if ui
                        .add_enabled(enabled, egui::Button::new("Add Folder..."))
                        .clicked()
                    {
                        ui.close_menu();
                        self.add_folder_dialog(ctx);
                    }
                    ui.separator();
                    if ui
                        .add_enabled(enabled && !self.video_list.is_empty(), egui::Button::new("Clear All"))
                        .clicked()
                    {
                        ui.close_menu();
                        self.video_list.clear();
                        self.select_clip(None, ctx);
                    }
                    ui.separator();
                    if ui.button("Exit").clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });

                ui.menu_button("View", |ui| {
                    let label = if self.dark_mode {
                        "Switch to Light Theme"
                    } else {
                        "Switch to Dark Theme"
                    };
                    if ui.button(label).clicked() {
                        self.dark_mode = !self.dark_mode;
                        apply_theme(ctx, self.dark_mode);
                        save_settings(&AppSettings {
                            dark_mode: self.dark_mode,
                        });
                        ui.close_menu();
                    }
                });

                ui.menu_button("Help", |ui| {
                    if ui.button("Check for Updates...").clicked() {
                        ui.close_menu();
                        self.update_check_rx = Some(updater::check_for_updates(true, ctx.clone()));
                    }
                    ui.separator();
                    if ui.button("About Video Merger Pro").clicked() {
                        ui.close_menu();
                        self.modal = Some(ActiveModal::About);
                    }
                });
            });
        });
    }

    fn render_left_panel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let merging = self.is_merging();

        ui.label(
            egui::RichText::new("Source Video Clips (Drag or use ▲/▼ to reorder):")
                .strong()
                .size(13.5),
        );
        ui.add_space(4.0);

        let list_bg = if self.dark_mode {
            egui::Color32::from_rgb(30, 32, 36)
        } else {
            egui::Color32::WHITE
        };
        let border_color = if self.dark_mode {
            egui::Color32::from_rgb(65, 70, 78)
        } else {
            egui::Color32::from_rgb(206, 212, 218)
        };

        let mut click_select: Option<usize> = None;
        let mut reorder: Option<(usize, usize)> = None;

        let available_h = (ui.available_height() - 62.0).max(160.0);
        egui::Frame::none()
            .fill(list_bg)
            .stroke(egui::Stroke::new(1.0_f32, border_color))
            .rounding(egui::Rounding::same(4.0))
            .inner_margin(egui::Margin::same(6.0))
            .show(ui, |ui| {
                ui.set_min_height(available_h);
                ui.set_max_height(available_h);
                ui.set_width(ui.available_width());

                if self.video_list.is_empty() {
                    ui.centered_and_justified(|ui| {
                        ui.label(
                            egui::RichText::new(
                                "Drop video files or folders here,\nor click \"Add Videos...\" below.",
                            )
                            .weak(),
                        );
                    });
                } else {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            for (idx, item) in self.video_list.items().iter().enumerate() {
                                let is_selected = self.selected_index == Some(idx);
                                let mb = item.file_size_bytes as f64 / (1024.0 * 1024.0);
                                let label = format!("{}. {} ({:.1} MB)", idx + 1, item.file_name, mb);

                                let row_resp = ui
                                    .add_enabled(
                                        !merging,
                                        egui::SelectableLabel::new(is_selected, label),
                                    )
                                    .on_hover_text(item.file_path.to_string_lossy());

                                if row_resp.clicked() {
                                    click_select = Some(idx);
                                }

                                // Drag-to-reorder within list
                                if !merging {
                                    if row_resp.drag_started() {
                                        self.dragging_index = Some(idx);
                                    }
                                    if let Some(drag_idx) = self.dragging_index {
                                        if row_resp.hovered() && drag_idx != idx {
                                            ui.painter().hline(
                                                row_resp.rect.x_range(),
                                                if idx < drag_idx {
                                                    row_resp.rect.top()
                                                } else {
                                                    row_resp.rect.bottom()
                                                },
                                                egui::Stroke::new(
                                                    2.0_f32,
                                                    egui::Color32::from_rgb(13, 110, 253),
                                                ),
                                            );
                                            if ui.input(|i| i.pointer.any_released()) {
                                                reorder = Some((drag_idx, idx));
                                            }
                                        }
                                    }
                                }
                            }

                            if ui.input(|i| i.pointer.any_released()) {
                                self.dragging_index = None;
                            }
                        });
                }
            });

        if let Some((from, to)) = reorder {
            if self.video_list.move_item(from, to) {
                self.selected_index = Some(to);
            }
            self.dragging_index = None;
        } else if let Some(idx) = click_select {
            self.select_clip(Some(idx), ctx);
        }

        ui.add_space(4.0);
        let summary = if self.video_list.is_empty() {
            "No clips loaded.".to_string()
        } else {
            format!(
                "Total Clips: {} | Combined Size: {}",
                self.video_list.len(),
                format_size(self.video_list.total_size_bytes())
            )
        };
        ui.label(egui::RichText::new(summary).small().weak());

        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(!merging, egui::Button::new("Add Videos..."))
                .clicked()
            {
                self.add_videos_dialog(ctx);
            }
            if ui
                .add_enabled(!merging, egui::Button::new("Add Folder..."))
                .clicked()
            {
                self.add_folder_dialog(ctx);
            }

            let can_remove = !merging && self.selected_index.is_some();
            if ui
                .add_enabled(can_remove, egui::Button::new("Remove"))
                .clicked()
            {
                if let Some(idx) = self.selected_index {
                    self.video_list.remove(idx);
                    if self.video_list.is_empty() {
                        self.select_clip(None, ctx);
                    } else {
                        let next = idx.min(self.video_list.len() - 1);
                        self.select_clip(Some(next), ctx);
                    }
                }
            }

            if ui
                .add_enabled(
                    !merging && !self.video_list.is_empty(),
                    egui::Button::new("Clear All"),
                )
                .clicked()
            {
                self.video_list.clear();
                self.select_clip(None, ctx);
            }

            let can_up = !merging && self.selected_index.is_some_and(|i| i > 0);
            let can_down = !merging
                && self
                    .selected_index
                    .is_some_and(|i| i + 1 < self.video_list.len());

            if ui
                .add_enabled(can_up, egui::Button::new("▲"))
                .on_hover_text("Move selected clip up")
                .clicked()
            {
                if let Some(idx) = self.selected_index {
                    if self.video_list.move_item(idx, idx - 1) {
                        self.selected_index = Some(idx - 1);
                    }
                }
            }

            if ui
                .add_enabled(can_down, egui::Button::new("▼"))
                .on_hover_text("Move selected clip down")
                .clicked()
            {
                if let Some(idx) = self.selected_index {
                    if self.video_list.move_item(idx, idx + 1) {
                        self.selected_index = Some(idx + 1);
                    }
                }
            }
        });
    }

    fn render_right_panel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Clip Preview:").strong().size(13.5));
            let meta_summary = self.preview_player.metadata().summary();
            if !meta_summary.is_empty() {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(egui::RichText::new(meta_summary).small().weak());
                });
            }
        });
        ui.add_space(4.0);

        let viewport_h = (ui.available_height() - 42.0).max(200.0);
        let viewport_w = ui.available_width();

        egui::Frame::none()
            .fill(egui::Color32::BLACK)
            .rounding(egui::Rounding::same(4.0))
            .show(ui, |ui| {
                let (rect, _resp) = ui.allocate_exact_size(
                    egui::vec2(viewport_w, viewport_h),
                    egui::Sense::hover(),
                );

                if let Some(tex) = self.preview_player.texture() {
                    let tex_size = tex.size_vec2();
                    if tex_size.x > 0.0 && tex_size.y > 0.0 {
                        let scale = (rect.width() / tex_size.x).min(rect.height() / tex_size.y);
                        let draw_size = tex_size * scale;
                        let draw_rect = egui::Rect::from_center_size(rect.center(), draw_size);
                        ui.painter().image(
                            tex.id(),
                            draw_rect,
                            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                            egui::Color32::WHITE,
                        );
                    }
                } else {
                    let msg = if self.preview_player.has_clip() {
                        "Loading preview..."
                    } else {
                        "Select a clip to preview"
                    };
                    ui.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        msg,
                        egui::FontId::proportional(14.0),
                        egui::Color32::from_gray(160),
                    );
                }
            });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let can_control =
                self.preview_player.has_clip() && self.ffmpeg_paths.is_some() && !self.is_merging();
            let play_label = if self.preview_player.is_playing() {
                "Pause"
            } else {
                "Play"
            };
            if ui
                .add_enabled(
                    can_control,
                    egui::Button::new(play_label).min_size(egui::vec2(58.0, 24.0)),
                )
                .clicked()
            {
                if let Some(paths) = &self.ffmpeg_paths {
                    self.preview_player.toggle_play(&paths.ffmpeg, ctx.clone());
                }
            }

            let duration = self.preview_player.duration_secs().max(0.001);
            let mut pos = self.preview_player.position_secs();
            let slider_w = (ui.available_width() - 105.0).max(80.0);

            ui.spacing_mut().slider_width = slider_w;
            let slider_resp = ui.add_enabled(
                can_control && self.preview_player.duration_secs() > 0.0,
                egui::Slider::new(&mut pos, 0.0..=duration).show_value(false),
            );
            if slider_resp.changed() {
                if let Some(paths) = &self.ffmpeg_paths {
                    self.preview_player.seek(&paths.ffmpeg, pos, ctx.clone());
                }
            }

            let time_text = format!(
                "{} / {}",
                preview::format_time(self.preview_player.position_secs()),
                preview::format_time(self.preview_player.duration_secs())
            );
            ui.label(egui::RichText::new(time_text).monospace().size(12.0));
        });
    }

    fn render_bottom_controls(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let merging = self.is_merging();

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Output File:").strong());
            let edit_w = (ui.available_width() - 95.0).max(160.0);
            ui.add_enabled(
                !merging,
                egui::TextEdit::singleline(&mut self.output_path)
                    .desired_width(edit_w)
                    .hint_text("Select output file path (*.mp4)..."),
            );
            if ui
                .add_enabled(!merging, egui::Button::new("Browse..."))
                .clicked()
            {
                self.browse_output_dialog();
            }
        });

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Transcode Preset:").strong());
            ui.add_enabled_ui(!merging, |ui| {
                egui::ComboBox::from_id_salt("transcode_preset_combo")
                    .selected_text(self.preset.label())
                    .width(165.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.preset,
                            TranscodePreset::Fast,
                            TranscodePreset::Fast.label(),
                        );
                        ui.selectable_value(
                            &mut self.preset,
                            TranscodePreset::HighQuality,
                            TranscodePreset::HighQuality.label(),
                        );
                        ui.selectable_value(
                            &mut self.preset,
                            TranscodePreset::Draft,
                            TranscodePreset::Draft.label(),
                        );
                    });
            });

            let bar_w = (ui.available_width() - 210.0).max(120.0);
            ui.add(
                egui::ProgressBar::new(self.progress_percent as f32 / 100.0)
                    .desired_width(bar_w)
                    .show_percentage(),
            );

            let merge_btn = egui::Button::new(
                egui::RichText::new("Merge Videos")
                    .strong()
                    .color(egui::Color32::WHITE),
            )
            .fill(egui::Color32::from_rgb(0, 120, 212))
            .min_size(egui::vec2(115.0, 28.0));

            let can_merge = !merging && self.ffmpeg_paths.is_some();
            if ui.add_enabled(can_merge, merge_btn).clicked() {
                self.try_start_merge(ctx);
            }

            if ui
                .add_enabled(
                    merging,
                    egui::Button::new("Cancel").min_size(egui::vec2(72.0, 28.0)),
                )
                .clicked()
            {
                if let Some(handle) = &self.merge_handle {
                    self.status_text = "Aborting merge...".to_string();
                    handle.cancel();
                }
            }
        });

        ui.add_space(6.0);
        ui.label(egui::RichText::new(&self.status_text).small().weak());
    }

    fn render_modals(&mut self, ctx: &egui::Context) {
        let mut close_modal = false;
        let mut start_ffmpeg_dl = false;
        let mut cancel_ffmpeg_dl = false;
        let mut overwrite_target: Option<PathBuf> = None;
        let mut start_update_dl: Option<UpdateInfo> = None;
        let mut cancel_update_dl = false;

        if let Some(modal) = &self.modal {
            // Dim backdrop
            let screen = ctx.screen_rect();
            egui::Area::new(egui::Id::new("modal_backdrop"))
                .order(egui::Order::Middle)
                .fixed_pos(screen.min)
                .show(ctx, |ui| {
                    ui.allocate_response(screen.size(), egui::Sense::click());
                    ui.painter().rect_filled(
                        screen,
                        0.0,
                        egui::Color32::from_black_alpha(110),
                    );
                });

            match modal {
                ActiveModal::Message { title, body } => {
                    egui::Window::new(title)
                        .collapsible(false)
                        .resizable(false)
                        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                        .order(egui::Order::Foreground)
                        .show(ctx, |ui| {
                            ui.set_min_width(340.0);
                            ui.set_max_width(480.0);
                            ui.label(body);
                            ui.add_space(12.0);
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button("OK").clicked() {
                                    close_modal = true;
                                }
                            });
                        });
                }
                ActiveModal::About => {
                    egui::Window::new("About Video Merger Pro")
                        .collapsible(false)
                        .resizable(false)
                        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                        .order(egui::Order::Foreground)
                        .show(ctx, |ui| {
                            ui.set_min_width(360.0);
                            ui.heading(format!("Video Merger Pro v{APP_VERSION}"));
                            ui.add_space(4.0);
                            ui.label("Built in native Rust with egui & FFmpeg.");
                            ui.add_space(6.0);
                            ui.label(
                                "A fast, standalone utility to merge video streams seamlessly \
                                 using lossless stream-copying and dynamic 1080p FFmpeg \
                                 transcoding fallback.",
                            );
                            ui.add_space(6.0);
                            ui.hyperlink_to(
                                "github.com/ripsnortntear/VideoMergerPro",
                                "https://github.com/ripsnortntear/VideoMergerPro",
                            );
                            ui.add_space(12.0);
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button("Close").clicked() {
                                    close_modal = true;
                                }
                            });
                        });
                }
                ActiveModal::ConfirmOverwrite { output_path } => {
                    egui::Window::new("Overwrite File?")
                        .collapsible(false)
                        .resizable(false)
                        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                        .order(egui::Order::Foreground)
                        .show(ctx, |ui| {
                            ui.set_min_width(360.0);
                            ui.label(format!(
                                "The output file already exists:\n{}\n\nDo you want to overwrite it?",
                                output_path.display()
                            ));
                            ui.add_space(12.0);
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button("No").clicked() {
                                    close_modal = true;
                                }
                                if ui.button("Yes, Overwrite").clicked() {
                                    overwrite_target = Some(output_path.clone());
                                    close_modal = true;
                                }
                            });
                        });
                }
                ActiveModal::FFmpegPrompt => {
                    egui::Window::new("FFmpeg Required")
                        .collapsible(false)
                        .resizable(false)
                        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                        .order(egui::Order::Foreground)
                        .show(ctx, |ui| {
                            ui.set_min_width(380.0);
                            ui.label(
                                "FFmpeg was not detected on your system.\n\n\
                                 Would you like Video Merger Pro to automatically download and \
                                 configure a 64-bit Windows FFmpeg build from official sources?",
                            );
                            ui.add_space(12.0);
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button("Not Now").clicked() {
                                    close_modal = true;
                                }
                                if ui.button("Download FFmpeg").clicked() {
                                    start_ffmpeg_dl = true;
                                }
                            });
                        });
                }
                ActiveModal::FFmpegDownloading {
                    status,
                    received,
                    total,
                } => {
                    egui::Window::new("Setting Up FFmpeg")
                        .collapsible(false)
                        .resizable(false)
                        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                        .order(egui::Order::Foreground)
                        .show(ctx, |ui| {
                            ui.set_min_width(380.0);
                            ui.label(status);
                            ui.add_space(6.0);
                            if *total > 0 {
                                let frac = (*received as f32 / *total as f32).clamp(0.0, 1.0);
                                let mb_r = *received as f64 / (1024.0 * 1024.0);
                                let mb_t = *total as f64 / (1024.0 * 1024.0);
                                ui.add(
                                    egui::ProgressBar::new(frac)
                                        .text(format!("{mb_r:.1} MB / {mb_t:.1} MB ({:.0}%)", frac * 100.0)),
                                );
                            } else {
                                ui.add(egui::ProgressBar::new(0.0).animate(true));
                            }
                            ui.add_space(10.0);
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button("Cancel").clicked() {
                                    cancel_ffmpeg_dl = true;
                                }
                            });
                        });
                }
                ActiveModal::UpdatePrompt(info) => {
                    egui::Window::new("Update Available")
                        .collapsible(false)
                        .resizable(false)
                        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                        .order(egui::Order::Foreground)
                        .show(ctx, |ui| {
                            ui.set_min_width(400.0);
                            ui.set_max_width(500.0);
                            ui.label(
                                egui::RichText::new(format!(
                                    "A new version ({}) of Video Merger Pro is available!",
                                    info.version
                                ))
                                .strong(),
                            );
                            ui.add_space(6.0);
                            egui::ScrollArea::vertical()
                                .max_height(180.0)
                                .show(ui, |ui| {
                                    let notes = if info.release_notes.trim().is_empty() {
                                        "Bug fixes and improvements."
                                    } else {
                                        &info.release_notes
                                    };
                                    ui.label(notes);
                                });
                            ui.add_space(12.0);
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button("Later").clicked() {
                                    close_modal = true;
                                }
                                if ui.button("Download & Install").clicked() {
                                    start_update_dl = Some(info.clone());
                                }
                            });
                        });
                }
                ActiveModal::UpdateDownloading {
                    version,
                    received,
                    total,
                } => {
                    egui::Window::new(format!("Downloading Update ({version})"))
                        .collapsible(false)
                        .resizable(false)
                        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                        .order(egui::Order::Foreground)
                        .show(ctx, |ui| {
                            ui.set_min_width(380.0);
                            if *total > 0 {
                                let frac = (*received as f32 / *total as f32).clamp(0.0, 1.0);
                                let mb_r = *received as f64 / (1024.0 * 1024.0);
                                let mb_t = *total as f64 / (1024.0 * 1024.0);
                                ui.label(format!(
                                    "Downloading update: {mb_r:.1} MB / {mb_t:.1} MB ({:.0}%)",
                                    frac * 100.0
                                ));
                                ui.add_space(6.0);
                                ui.add(egui::ProgressBar::new(frac).show_percentage());
                            } else {
                                let mb_r = *received as f64 / (1024.0 * 1024.0);
                                ui.label(if *received > 0 {
                                    format!("Downloaded {mb_r:.1} MB...")
                                } else {
                                    "Connecting to server...".to_string()
                                });
                                ui.add_space(6.0);
                                ui.add(egui::ProgressBar::new(0.0).animate(true));
                            }
                            ui.add_space(10.0);
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button("Cancel").clicked() {
                                    cancel_update_dl = true;
                                }
                            });
                        });
                }
            }
        }

        if close_modal {
            self.modal = None;
        }
        if let Some(target) = overwrite_target {
            self.begin_merge(target, ctx);
        }
        if start_ffmpeg_dl {
            self.ffmpeg_download = Some(ffmpeg_manager::start_ffmpeg_download(ctx.clone()));
            self.modal = Some(ActiveModal::FFmpegDownloading {
                status: "Connecting to FFmpeg build repository...".to_string(),
                received: 0,
                total: 0,
            });
        }
        if cancel_ffmpeg_dl {
            if let Some(handle) = &self.ffmpeg_download {
                handle.cancel();
            }
        }
        if let Some(info) = start_update_dl {
            let suggested = if info.asset_name.is_empty() {
                format!("VideoMergerPro_Setup_{}.exe", info.version)
            } else {
                info.asset_name
            };
            self.update_download = Some(updater::start_update_download(
                info.download_url,
                suggested,
                ctx.clone(),
            ));
            self.modal = Some(ActiveModal::UpdateDownloading {
                version: info.version,
                received: 0,
                total: 0,
            });
        }
        if cancel_update_dl {
            if let Some(handle) = &self.update_download {
                handle.cancel();
            }
        }
    }
}

impl eframe::App for VideoMergerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_background_tasks(ctx);
        self.handle_file_drops(ctx);

        self.render_menu_bar(ctx);

        egui::CentralPanel::default()
            .frame(
                egui::Frame::central_panel(&ctx.style())
                    .inner_margin(egui::Margin::same(16.0)),
            )
            .show(ctx, |ui| {
                let bottom_reserved = 96.0;
                let top_h = (ui.available_height() - bottom_reserved).max(260.0);

                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), top_h),
                    egui::Layout::left_to_right(egui::Align::Min),
                    |ui| {
                        let total_w = ui.available_width();
                        let spacing = 16.0;
                        let left_w = ((total_w - spacing) * 0.45).max(280.0);
                        let right_w = (total_w - spacing - left_w).max(300.0);

                        ui.allocate_ui_with_layout(
                            egui::vec2(left_w, top_h),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| self.render_left_panel(ui, ctx),
                        );

                        ui.add_space(spacing);

                        ui.allocate_ui_with_layout(
                            egui::vec2(right_w, top_h),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| self.render_right_panel(ui, ctx),
                        );
                    },
                );

                ui.separator();
                self.render_bottom_controls(ui, ctx);
            });

        // Visual feedback when dragging files over the window
        if !ctx.input(|i| i.raw.hovered_files.is_empty()) && !self.is_merging() {
            let screen = ctx.screen_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::new("drop_overlay"),
            ));
            painter.rect_filled(screen, 0.0, egui::Color32::from_rgba_unmultiplied(13, 110, 253, 45));
            painter.rect_stroke(
                screen.shrink(8.0),
                8.0,
                egui::Stroke::new(3.0_f32, egui::Color32::from_rgb(13, 110, 253)),
            );
            painter.text(
                screen.center(),
                egui::Align2::CENTER_CENTER,
                "Drop video files or folders to add to queue",
                egui::FontId::proportional(20.0),
                egui::Color32::WHITE,
            );
        }

        self.render_modals(ctx);
    }
}

fn apply_theme(ctx: &egui::Context, dark: bool) {
    let mut visuals = if dark {
        egui::Visuals::dark()
    } else {
        let mut v = egui::Visuals::light();
        v.panel_fill = egui::Color32::from_rgb(248, 249, 250);
        v.window_fill = egui::Color32::WHITE;
        v.extreme_bg_color = egui::Color32::WHITE;
        v.selection.bg_fill = egui::Color32::from_rgb(13, 110, 253);
        v.selection.stroke = egui::Stroke::new(1.0_f32, egui::Color32::WHITE);
        v
    };
    visuals.widgets.active.rounding = egui::Rounding::same(4.0);
    visuals.widgets.hovered.rounding = egui::Rounding::same(4.0);
    visuals.widgets.inactive.rounding = egui::Rounding::same(4.0);
    ctx.set_visuals(visuals);
}
