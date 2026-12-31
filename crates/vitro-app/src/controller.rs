//! Pure-Rust viewer orchestration controller translating UI actions, pointer input,
//! and asynchronous [`AppEvent`]s into [`AppState`] updates and [`AppCommand`]s.

use std::path::PathBuf;
use std::sync::Arc;

use vitro_core::{
    AppCommand, AppEvent, AppState, ChannelMode, DecodePriority, DecodedImage, ImageSourceFormat,
    ToastKind, Viewport, VitroConfig,
};

use crate::shortcuts::Action;

/// Holds the live [`AppState`] plus the currently loaded [`DecodedImage`] (retained for
/// instant cursor pixel probing, clipboard `Ctrl+C` copy, and animated frame stepping).
pub struct AppController {
    pub state: AppState,
    pub current_image: Option<Arc<DecodedImage>>,
    pub last_cursor_px: [f32; 2],
    pub prefetch_window: usize,
    pub pending_hot_reload: bool,
}

impl AppController {
    pub fn new(config: VitroConfig, viewport: Viewport, dpi: u32) -> Self {
        Self {
            state: AppState::new(config, viewport, dpi),
            current_image: None,
            last_cursor_px: viewport.center(),
            prefetch_window: 2,
            pending_hot_reload: false,
        }
    }

    /// Initiates Phase 0 opening of a single file path (before folder scan runs in Phase 1).
    pub fn open_initial_file(&mut self, path: PathBuf) -> Vec<AppCommand> {
        let gen = self.state.folder.set_single_active(path.clone());
        vec![AppCommand::DecodeFile {
            path,
            generation: gen,
            priority: DecodePriority::Immediate,
            load_exif: false, // Phase 0: never pay EXIF cost until Inspector activates
        }]
    }

    /// Applies a semantic [`Action`] and returns any follow-up commands for Win32/Decode/GFX.
    pub fn dispatch_action(&mut self, action: Action) -> Vec<AppCommand> {
        let mut cmds = Vec::new();
        let vp = self.state.viewport;

        match action {
            Action::ZoomIn => {
                self.state.camera.zoom_by_at(1.25, self.last_cursor_px, vp);
                cmds.push(AppCommand::RequestRedraw);
            }
            Action::ZoomOut => {
                self.state.camera.zoom_by_at(0.8, self.last_cursor_px, vp);
                cmds.push(AppCommand::RequestRedraw);
            }
            Action::FitToViewport => {
                self.state.camera.fit_to_viewport(vp, false);
                cmds.push(AppCommand::RequestRedraw);
            }
            Action::ToggleFitActual => {
                self.state
                    .camera
                    .toggle_fit_actual(vp, Some(self.last_cursor_px));
                cmds.push(AppCommand::RequestRedraw);
            }
            Action::PrevImage => {
                if let Some((_, path, gen)) = self.state.folder.step(-1, true) {
                    let path = path.to_path_buf();
                    cmds.extend(self.request_active_and_prefetch(path, gen));
                    cmds.push(AppCommand::RequestRedraw);
                }
            }
            Action::NextImage => {
                if let Some((_, path, gen)) = self.state.folder.step(1, true) {
                    let path = path.to_path_buf();
                    cmds.extend(self.request_active_and_prefetch(path, gen));
                    cmds.push(AppCommand::RequestRedraw);
                }
            }
            Action::FirstImage => {
                if let Some((_, path, gen)) = self.state.folder.jump_to(0) {
                    let path = path.to_path_buf();
                    cmds.extend(self.request_active_and_prefetch(path, gen));
                    cmds.push(AppCommand::RequestRedraw);
                }
            }
            Action::LastImage => {
                let last = self.state.folder.len().saturating_sub(1);
                if let Some((_, path, gen)) = self.state.folder.jump_to(last) {
                    let path = path.to_path_buf();
                    cmds.extend(self.request_active_and_prefetch(path, gen));
                    cmds.push(AppCommand::RequestRedraw);
                }
            }
            Action::TogglePin => {
                self.state.hud.pinned_on_top = !self.state.hud.pinned_on_top;
                let pinned = self.state.hud.pinned_on_top;
                self.state.hud.show_toast(
                    if pinned { "Pinned on top" } else { "Unpinned" },
                    ToastKind::Info,
                );
                cmds.push(AppCommand::SetAlwaysOnTop(pinned));
                cmds.push(AppCommand::RequestRedraw);
            }
            Action::ToggleFullscreen => {
                self.state.hud.fullscreen = !self.state.hud.fullscreen;
                cmds.push(AppCommand::SetFullscreen(self.state.hud.fullscreen));
                cmds.push(AppCommand::RequestRedraw);
            }
            Action::ToggleSettings => {
                self.state.hud.context_menu_open = false;
                self.state.hud.keybinds_open = false;
                self.state.hud.settings_open = !self.state.hud.settings_open;
                self.state.hud.on_pointer_activity();
                cmds.push(AppCommand::RequestRedraw);
            }
            Action::ToggleKeybinds => {
                self.state.hud.context_menu_open = false;
                self.state.hud.settings_open = false;
                self.state.hud.keybinds_open = !self.state.hud.keybinds_open;
                cmds.push(AppCommand::RequestRedraw);
            }
            Action::ToggleFilmstrip => {
                self.state.hud.filmstrip_open = !self.state.hud.filmstrip_open;
                self.state.hud.filmstrip_scroll = 0.0;
                if let Some(cmd) = self.queue_visible_filmstrip_thumbs() {
                    cmds.push(cmd);
                }
                cmds.push(AppCommand::RequestRedraw);
            }
            Action::AdjustUiScale(delta) => {
                let next = ((self.state.config.ui_scale + delta) * 20.0).round() / 20.0;
                self.state.config.ui_scale = next.clamp(0.75, 1.75);
                self.state.hud.ui_scale_preview = None;
                let _ = self.state.config.save_to_default_path();
                self.state.hud.show_toast(
                    format!("UI Scale {:.0}%", self.state.config.ui_scale * 100.0),
                    ToastKind::Info,
                );
                cmds.push(AppCommand::RequestRedraw);
            }
            Action::ResetUiScale => {
                self.state.config.ui_scale = 1.0;
                self.state.hud.ui_scale_preview = None;
                let _ = self.state.config.save_to_default_path();
                self.state.hud.show_toast("UI Scale 100%", ToastKind::Info);
                cmds.push(AppCommand::RequestRedraw);
            }
            Action::CyclePanMode => {
                let next = self.state.config.pan_mode.next();
                self.state.config.pan_mode = next;
                self.state.camera.set_pan_mode(next, self.state.viewport);
                let _ = self.state.config.save_to_default_path();
                self.state
                    .hud
                    .show_toast(format!("Panning: {}", next.label()), ToastKind::Info);
                cmds.push(AppCommand::RequestRedraw);
            }
            Action::CycleBackdrop => {
                self.state.hud.cycle_backdrop();
                cmds.push(AppCommand::RequestRedraw);
            }
            Action::DismissOrClose => {
                if self.state.hud.zoom_popover_open {
                    self.state.hud.zoom_popover_open = false;
                    cmds.push(AppCommand::RequestRedraw);
                } else if self.state.hud.keybinds_open {
                    self.state.hud.keybinds_open = false;
                    cmds.push(AppCommand::RequestRedraw);
                } else if self.state.hud.context_menu_open {
                    self.state.hud.context_menu_open = false;
                    cmds.push(AppCommand::RequestRedraw);
                } else if self.state.hud.settings_open {
                    self.state.hud.settings_open = false;
                    cmds.push(AppCommand::RequestRedraw);
                } else if self.state.inspector.open {
                    self.state.inspector.close_drawer();
                    cmds.push(AppCommand::RequestRedraw);
                } else {
                    cmds.push(AppCommand::CloseWindow);
                }
            }
            Action::DeleteToRecycleBin => {
                if let (Some(idx), Some(path)) = (
                    self.state.folder.current_index(),
                    self.state.folder.current_path().map(PathBuf::from),
                ) {
                    cmds.push(AppCommand::DeleteToRecycleBin {
                        path,
                        folder_index: idx,
                    });
                }
            }
            Action::Undo => {
                if let Some((_, undo_cmd)) = self.state.undo.pop_undo() {
                    cmds.push(AppCommand::ExecuteUndo { command: undo_cmd });
                } else {
                    self.state
                        .hud
                        .show_toast("Nothing to undo", ToastKind::Info);
                    cmds.push(AppCommand::RequestRedraw);
                }
            }
            Action::CullSlot(slot_key) => {
                cmds.extend(self.trigger_cull_slot(slot_key));
            }
            Action::FlagPick => {
                let flag_slot = self.state.config.flag_slot;
                cmds.extend(self.trigger_cull_slot(flag_slot));
            }
            Action::CopyImage => {
                cmds.push(AppCommand::CopyImageToClipboard);
            }
            Action::PasteImage => {
                cmds.push(AppCommand::PasteImageFromClipboard);
            }
            Action::CopyFilePath => {
                if let Some(path) = self
                    .state
                    .active_image
                    .as_ref()
                    .and_then(|m| m.source_path.as_ref())
                {
                    let text = path.display().to_string();
                    cmds.push(AppCommand::CopyTextToClipboard {
                        text,
                        toast: "Copied file path".to_string(),
                    });
                }
            }
            Action::CopyCursorPixel => {
                self.update_cursor_probe(self.last_cursor_px);
                if let Some(sample) = self.state.inspector.cursor_probe {
                    let text = if sample.is_hdr {
                        format!("rgba({})", sample.to_float_string())
                    } else {
                        sample.to_hex_rgba()
                    };
                    let toast = format!("Copied {text}");
                    self.state.hud.show_toast(toast.clone(), ToastKind::Success);
                    cmds.push(AppCommand::CopyTextToClipboard { text, toast });
                    cmds.push(AppCommand::RequestRedraw);
                }
            }
            Action::RotateCw90 => {
                cmds.push(AppCommand::RotateActiveImageCw90);
            }
            Action::RotateCcw90 => {
                cmds.push(AppCommand::RotateActiveImageCcw90);
            }
            Action::FlipHorizontal => {
                cmds.push(AppCommand::FlipActiveImageHorizontal);
            }
            Action::FlipVertical => {
                cmds.push(AppCommand::FlipActiveImageVertical);
            }
            Action::PrintImage => {
                cmds.push(AppCommand::PrintActiveFile);
            }
            Action::SaveOrExportImage => {
                cmds.push(AppCommand::SaveOrExportActiveImage);
            }
            Action::TogglePlayPause => {
                if self
                    .state
                    .active_image
                    .as_ref()
                    .is_some_and(|m| m.is_animated)
                {
                    self.state.hud.playback_paused = !self.state.hud.playback_paused;
                    let label = if self.state.hud.playback_paused {
                        "Paused"
                    } else {
                        "Playing"
                    };
                    self.state.hud.show_toast(label, ToastKind::Info);
                    cmds.push(AppCommand::RequestRedraw);
                }
            }
            Action::PrevAnimFrame => {
                self.step_animation_frame(-1);
                cmds.push(AppCommand::RequestRedraw);
            }
            Action::NextAnimFrame => {
                self.step_animation_frame(1);
                cmds.push(AppCommand::RequestRedraw);
            }
            Action::ToggleInspector => {
                let opened = self.state.inspector.toggle_drawer();
                if opened {
                    cmds.extend(self.request_inspector_hydration());
                }
                cmds.push(AppCommand::RequestRedraw);
            }
            Action::ToggleChannel(ch) => {
                let next = self.state.inspector.toggle_channel(ch);
                self.state
                    .hud
                    .show_toast(format!("Channel: {}", next.label()), ToastKind::Info);
                cmds.push(AppCommand::RequestRedraw);
            }
            Action::ToggleTiling3x3 => {
                let on = self.state.inspector.toggle_tiling();
                self.state.hud.show_toast(
                    if on {
                        "3x3 Seamless Tiling: ON"
                    } else {
                        "3x3 Seamless Tiling: OFF"
                    },
                    ToastKind::Info,
                );
                cmds.push(AppCommand::RequestRedraw);
            }
            Action::PrevMipLevel => {
                let mip = self.state.inspector.step_mip(-1);
                self.state.hud.show_toast(
                    format!("Mip {mip} / {}", self.state.inspector.max_mip_level),
                    ToastKind::Info,
                );
                cmds.push(AppCommand::RequestRedraw);
            }
            Action::NextMipLevel => {
                let mip = self.state.inspector.step_mip(1);
                self.state.hud.show_toast(
                    format!("Mip {mip} / {}", self.state.inspector.max_mip_level),
                    ToastKind::Info,
                );
                cmds.push(AppCommand::RequestRedraw);
            }
            Action::CycleToneMap => {
                let tm = self.state.inspector.cycle_tone_map();
                self.state
                    .hud
                    .show_toast(format!("Tone Map: {}", tm.label()), ToastKind::Info);
                cmds.push(AppCommand::RequestRedraw);
            }
            Action::AdjustEv(delta) => {
                self.state.inspector.adjust_ev(delta);
                self.state.hud.show_toast(
                    format!("EV {:+.2}", self.state.inspector.ev_exposure),
                    ToastKind::Info,
                );
                if self.state.inspector.open {
                    cmds.push(AppCommand::ComputeHistogram {
                        generation: self.state.folder.generation(),
                    });
                }
                cmds.push(AppCommand::RequestRedraw);
            }
            Action::AdjustGamma(delta) => {
                self.state.inspector.adjust_gamma(delta);
                self.state.hud.show_toast(
                    format!("Gamma {:.2}", self.state.inspector.gamma),
                    ToastKind::Info,
                );
                cmds.push(AppCommand::RequestRedraw);
            }
            Action::ResetInspector => {
                self.state.inspector.reset_adjustments();
                self.state
                    .hud
                    .show_toast("Inspector reset", ToastKind::Info);
                cmds.push(AppCommand::RequestRedraw);
            }
        }

        cmds
    }

    /// Processes an asynchronous [`AppEvent`] from decode/win32/gfx workers.
    pub fn handle_event(&mut self, event: AppEvent) -> Vec<AppCommand> {
        let mut cmds = Vec::new();
        match event {
            AppEvent::ImageDecoded { generation, image } => {
                // Drop stale decodes superseded by rapid arrow-key scrubbing.
                if generation < self.state.folder.generation() {
                    return cmds;
                }
                let is_first = self.current_image.is_none();
                let preserve_camera = self.pending_hot_reload;
                self.pending_hot_reload = false;
                if preserve_camera {
                    let meta = vitro_core::ActiveImageMeta::from_decoded(&image);
                    self.state.inspector.configure_for_image(
                        meta.mip_count,
                        meta.is_hdr,
                        self.state.monitor_is_hdr,
                    );
                    self.state.active_image = Some(meta);
                    self.state
                        .hud
                        .show_toast("Reloaded modified file", ToastKind::Info);
                } else {
                    self.state.on_image_loaded(&image, true);
                }
                let opened_inspector = self.state.inspector.open;
                let source_path = image.source_path.clone();
                self.current_image = Some(image);
                self.update_cursor_probe(self.last_cursor_px);

                if opened_inspector {
                    cmds.extend(self.request_inspector_hydration());
                }
                if is_first {
                    if let Some(path) = self.state.folder.current_path().map(PathBuf::from) {
                        cmds.push(AppCommand::ScanFolder { active_file: path });
                    }
                }
                if let Some(path) = source_path {
                    cmds.push(AppCommand::WatchFile { path });
                }
                cmds.push(AppCommand::RequestRedraw);
            }
            AppEvent::DecodeFailed {
                generation,
                path,
                error,
            } => {
                if generation >= self.state.folder.generation() {
                    let name = path
                        .as_deref()
                        .and_then(|p| p.file_name())
                        .and_then(|n| n.to_str())
                        .unwrap_or("image");
                    self.state
                        .hud
                        .show_toast(format!("Failed to load {name}: {error}"), ToastKind::Error);
                    cmds.push(AppCommand::RequestRedraw);
                }
            }
            AppEvent::FolderScanned {
                entries,
                active_index,
            } => {
                self.state.folder.set_entries(entries, active_index);
                cmds.extend(self.queue_prefetch_commands());
                if let Some(cmd) = self.queue_visible_filmstrip_thumbs() {
                    cmds.push(cmd);
                }
                cmds.push(AppCommand::RequestRedraw);
            }
            AppEvent::ExifLoaded { generation, exif } => {
                if generation == self.state.folder.generation() {
                    if let Some(meta) = &mut self.state.active_image {
                        meta.exif = Some(exif);
                    }
                    cmds.push(AppCommand::RequestRedraw);
                }
            }
            AppEvent::HistogramComputed {
                generation,
                histogram,
            } => {
                if generation == self.state.folder.generation() {
                    self.state.inspector.histogram = Some(*histogram);
                    cmds.push(AppCommand::RequestRedraw);
                }
            }
            AppEvent::FileOpCompleted { action, message } => {
                let removed_idx = match &action {
                    vitro_core::FileAction::RecycleDelete { folder_index, .. }
                    | vitro_core::FileAction::CullMove { folder_index, .. } => Some(*folder_index),
                    vitro_core::FileAction::CullCopy { .. } => None,
                };
                self.state.undo.push(action);
                let clean_msg = message
                    .trim_end_matches(" (Ctrl+Z to undo)")
                    .trim_end_matches(" — press Ctrl+Z to undo")
                    .to_string();
                self.state
                    .hud
                    .show_undo_toast(clean_msg, ToastKind::Success);

                if let Some(idx) = removed_idx {
                    if let Some((_, next_path, gen)) = self.state.folder.remove_at(idx) {
                        let next_path = next_path.to_path_buf();
                        cmds.extend(self.request_active_and_prefetch(next_path, gen));
                    } else {
                        self.current_image = None;
                        self.state.active_image = None;
                        self.state.inspector.cursor_probe = None;
                        self.state.inspector.histogram = None;
                        cmds.push(AppCommand::ClearImage);
                    }
                }
                cmds.push(AppCommand::RequestRedraw);
            }
            AppEvent::UndoCompleted {
                restored_path,
                folder_index,
                message,
            } => {
                self.state.hud.show_toast(message, ToastKind::Success);
                if let Some(path) = restored_path {
                    let idx = folder_index.unwrap_or_else(|| self.state.folder.len());
                    let (_, p, gen) = self.state.folder.insert_and_select(idx, path);
                    let p = p.to_path_buf();
                    cmds.extend(self.request_active_and_prefetch(p, gen));
                }
                cmds.push(AppCommand::RequestRedraw);
            }
            AppEvent::FileOpFailed { message } => {
                self.state.hud.show_toast(message, ToastKind::Error);
                cmds.push(AppCommand::RequestRedraw);
            }
            AppEvent::ClipboardImageReady {
                width,
                height,
                rgba8,
            } => {
                let gen = self.state.folder.bump_generation();
                let img = DecodedImage::from_rgba8(
                    width,
                    height,
                    rgba8,
                    ImageSourceFormat::Clipboard,
                    true,
                );
                self.state.on_image_loaded(&img, true);
                self.current_image = Some(Arc::new(img));
                self.state.hud.show_toast(
                    format!("Pasted {width}x{height} from clipboard"),
                    ToastKind::Success,
                );
                if self.state.inspector.open {
                    cmds.push(AppCommand::ComputeHistogram { generation: gen });
                }
                cmds.push(AppCommand::RequestRedraw);
            }
            AppEvent::IpcOpenFile { path } => {
                let gen = self.state.folder.set_single_active(path.clone());
                cmds.push(AppCommand::CancelStaleDecodes {
                    min_generation: gen,
                });
                cmds.push(AppCommand::DecodeFile {
                    path: path.clone(),
                    generation: gen,
                    priority: DecodePriority::Immediate,
                    load_exif: self.state.inspector.open,
                });
                cmds.push(AppCommand::ScanFolder {
                    active_file: path.clone(),
                });
                cmds.push(AppCommand::WatchFile { path });
            }
            AppEvent::FileModified { path } => {
                let is_active = self
                    .state
                    .active_image
                    .as_ref()
                    .and_then(|m| m.source_path.as_deref())
                    .is_some_and(|p| p == path.as_path());
                if is_active {
                    let gen = self.state.folder.bump_generation();
                    self.pending_hot_reload = true;
                    cmds.push(AppCommand::DecodeFile {
                        path,
                        generation: gen,
                        priority: DecodePriority::Immediate,
                        load_exif: self.state.inspector.open,
                    });
                }
            }
            AppEvent::DisplayHdrChanged { is_hdr, .. } => {
                self.state.monitor_is_hdr = is_hdr;
                if let Some(meta) = &self.state.active_image {
                    self.state
                        .inspector
                        .configure_for_image(meta.mip_count, meta.is_hdr, is_hdr);
                }
                cmds.push(AppCommand::RequestRedraw);
            }
            AppEvent::WindowResized { width, height, dpi } => {
                self.state.viewport = Viewport::new(width as f32, height as f32);
                self.state.dpi = dpi.max(96);
                self.state
                    .camera
                    .on_viewport_resize(self.state.viewport, true);
                cmds.push(AppCommand::RequestRedraw);
            }
            AppEvent::UpdateStatusChanged { status, silent } => {
                match &status {
                    vitro_core::UpdateStatus::Available { version, .. } => {
                        self.state.hud.show_toast(
                            format!("Update v{version} available in Settings"),
                            ToastKind::Info,
                        );
                    }
                    vitro_core::UpdateStatus::UpToDate if !silent => {
                        self.state
                            .hud
                            .show_toast("Vitro is up to date", ToastKind::Success);
                    }
                    vitro_core::UpdateStatus::Failed(err) if !silent => {
                        self.state
                            .hud
                            .show_toast(format!("Update check failed: {err}"), ToastKind::Error);
                    }
                    vitro_core::UpdateStatus::Installing { version } => {
                        self.state.hud.show_toast(
                            format!("Installing v{version}, restarting…"),
                            ToastKind::Success,
                        );
                        cmds.push(AppCommand::CloseWindow);
                    }
                    _ => {}
                }
                self.state.hud.update_status = status;
                cmds.push(AppCommand::RequestRedraw);
            }
            AppEvent::ThumbnailReady { path, thumb } => {
                if self.state.filmstrip_thumbs.len() >= 96 {
                    // Evict thumbnails farthest from the active folder index instead of clearing all.
                    let entries = self.state.folder.entries();
                    let cur = self.state.folder.current_index().unwrap_or(0);
                    let keep_start = cur.saturating_sub(32);
                    let keep_end = (cur + 32).min(entries.len().saturating_sub(1));
                    let keep: std::collections::HashSet<&PathBuf> = if entries.is_empty() {
                        std::collections::HashSet::new()
                    } else {
                        entries[keep_start..=keep_end].iter().collect()
                    };
                    self.state.filmstrip_thumbs.retain(|k, _| keep.contains(k));
                    if self.state.filmstrip_thumbs.len() >= 96 {
                        self.state.filmstrip_thumbs.clear();
                    }
                }
                self.state.filmstrip_thumbs.insert(path, thumb);
                cmds.push(AppCommand::RequestRedraw);
            }
        }
        cmds
    }

    /// Jumps directly to a folder index (e.g. clicking a Filmstrip thumbnail).
    pub fn jump_to_folder_index(&mut self, idx: usize) -> Vec<AppCommand> {
        let mut cmds = Vec::new();
        if let Some((_, path, gen)) = self.state.folder.jump_to(idx) {
            let path = path.to_path_buf();
            cmds.extend(self.request_active_and_prefetch(path, gen));
            if let Some(tcmd) = self.queue_visible_filmstrip_thumbs() {
                cmds.push(tcmd);
            }
            cmds.push(AppCommand::RequestRedraw);
        }
        cmds
    }

    /// Queues background thumbnail decodes for the window around the active folder index.
    pub fn queue_visible_filmstrip_thumbs(&self) -> Option<AppCommand> {
        if !self.state.hud.filmstrip_open || self.state.folder.is_empty() {
            return None;
        }
        let entries = self.state.folder.entries();
        let center = self.state.folder.current_index().unwrap_or(0);
        let start = center.saturating_sub(14);
        let end = (center + 14).min(entries.len().saturating_sub(1));
        let mut paths = Vec::new();
        for p in &entries[start..=end] {
            if !self.state.filmstrip_thumbs.contains_key(p) {
                paths.push(p.clone());
            }
        }
        if paths.is_empty() {
            None
        } else {
            Some(AppCommand::RequestThumbnails { paths })
        }
    }

    /// Updates cursor pixel position and refreshes the live Option 2 cursor probe readout
    /// (supports RGBA8, BGRA8, RGBA16F HDR, and single-block BC1–BC7 mip probing via `vitro-decode`).
    pub fn update_cursor_probe(&mut self, screen_xy: [f32; 2]) {
        self.last_cursor_px = screen_xy;
        self.state.hud.on_pointer_activity();

        if let Some(img) = &self.current_image {
            let [ix, iy] = self
                .state
                .camera
                .screen_to_image(screen_xy, self.state.viewport);
            if ix >= 0.0 && iy >= 0.0 {
                let mip = self
                    .state
                    .inspector
                    .mip_level
                    .min(img.mip_count().saturating_sub(1));
                let scale = (1u32 << mip.min(16)) as f32;
                let px = (ix / scale).floor() as u32;
                let py = (iy / scale).floor() as u32;
                self.state.inspector.cursor_probe = vitro_decode::probe_pixel(img, px, py, mip);
                return;
            }
        }
        self.state.inspector.cursor_probe = None;
    }

    /// Steps animated GIF/WebP frame by `delta` (`+1` or `-1`) and pauses automatic playback.
    fn step_animation_frame(&mut self, delta: isize) {
        let Some(count) = self
            .current_image
            .as_ref()
            .and_then(|img| img.animation.as_ref())
            .map(|a| a.frame_count())
        else {
            return;
        };
        if count <= 1 {
            return;
        }
        self.state.hud.playback_paused = true;
        let next = (self.state.hud.current_anim_frame as isize + delta).rem_euclid(count as isize);
        self.state.hud.current_anim_frame = next as usize;
        self.state.hud.anim_elapsed_ms = 0.0;
    }

    fn trigger_cull_slot(&mut self, slot_key: u8) -> Vec<AppCommand> {
        let Some(slot) = self.state.config.cull_slot(slot_key).cloned() else {
            self.state.hud.show_toast(
                format!("Cull slot {slot_key} not configured"),
                ToastKind::Warning,
            );
            return vec![AppCommand::RequestRedraw];
        };
        let (Some(idx), Some(source)) = (
            self.state.folder.current_index(),
            self.state.folder.current_path().map(PathBuf::from),
        ) else {
            return Vec::new();
        };
        let dest_dir = slot.resolve_destination_dir(&source);
        vec![AppCommand::CullFile {
            source,
            dest_dir,
            mode: slot.mode,
            slot: slot.key,
            folder_index: idx,
        }]
    }

    fn request_active_and_prefetch(&self, path: PathBuf, generation: u64) -> Vec<AppCommand> {
        let mut cmds = vec![
            AppCommand::CancelStaleDecodes {
                min_generation: generation,
            },
            AppCommand::DecodeFile {
                path,
                generation,
                priority: DecodePriority::Immediate,
                load_exif: self.state.inspector.open,
            },
        ];
        cmds.extend(self.queue_prefetch_commands());
        cmds
    }

    fn queue_prefetch_commands(&self) -> Vec<AppCommand> {
        let gen = self.state.folder.generation();
        self.state
            .folder
            .prefetch_targets(self.prefetch_window)
            .into_iter()
            .map(|(_, path)| AppCommand::DecodeFile {
                path,
                generation: gen,
                priority: DecodePriority::Prefetch,
                load_exif: false,
            })
            .collect()
    }

    pub(crate) fn request_inspector_hydration(&self) -> Vec<AppCommand> {
        let mut cmds = Vec::new();
        let gen = self.state.folder.generation();
        if let Some(meta) = &self.state.active_image {
            if meta.exif.is_none() {
                if let Some(path) = &meta.source_path {
                    cmds.push(AppCommand::LoadExif {
                        path: path.clone(),
                        generation: gen,
                    });
                }
            }
            if self.state.inspector.histogram.is_none() {
                cmds.push(AppCommand::ComputeHistogram { generation: gen });
            }
        }
        cmds
    }

    /// True if either the inspector drawer is open or a channel swizzle is active.
    #[inline]
    pub fn inspector_context_active(&self) -> bool {
        self.state.inspector.open || self.state.inspector.channel_mode != ChannelMode::Rgb
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vitro_core::FileAction;

    #[test]
    fn phase0_to_phase1_scrub_delete_undo_and_lazy_inspector_flow() {
        let mut ctrl =
            AppController::new(VitroConfig::default(), Viewport::new(1920.0, 1080.0), 96);

        // Phase 0 open: Inspector remains uninitialized (0ms cost)
        let init_cmds = ctrl.open_initial_file(PathBuf::from(r"C:\pics\img2.png"));
        assert_eq!(init_cmds.len(), 1);
        assert!(!ctrl.state.inspector.initialized);

        // Simulate decoded PNG arrival -> triggers Phase 1 folder scan
        let mut img = DecodedImage::from_rgba8(
            2,
            2,
            vec![
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
            ],
            ImageSourceFormat::Png,
            true,
        );
        img.source_path = Some(PathBuf::from(r"C:\pics\img2.png"));

        let gen = ctrl.state.folder.generation();
        let ev_cmds = ctrl.handle_event(AppEvent::ImageDecoded {
            generation: gen,
            image: Arc::new(img),
        });
        assert!(ev_cmds
            .iter()
            .any(|c| matches!(c, AppCommand::ScanFolder { .. })));
        assert!(!ctrl.state.inspector.initialized);

        // Simulate FolderScanned with 3 files
        let scan_cmds = ctrl.handle_event(AppEvent::FolderScanned {
            entries: vec![
                PathBuf::from(r"C:\pics\img1.png"),
                PathBuf::from(r"C:\pics\img2.png"),
                PathBuf::from(r"C:\pics\img10.png"),
            ],
            active_index: Some(1),
        });
        assert!(scan_cmds.iter().any(|c| matches!(
            c,
            AppCommand::DecodeFile {
                priority: DecodePriority::Prefetch,
                ..
            }
        )));

        // Delete -> FileOpCompleted -> Undo restores entry
        let del_cmds = ctrl.dispatch_action(Action::DeleteToRecycleBin);
        assert!(del_cmds.iter().any(|c| matches!(
            c,
            AppCommand::DeleteToRecycleBin {
                folder_index: 1,
                ..
            }
        )));

        ctrl.handle_event(AppEvent::FileOpCompleted {
            action: FileAction::RecycleDelete {
                original_path: PathBuf::from(r"C:\pics\img2.png"),
                folder_index: 1,
            },
            message: "Deleted img2.png".into(),
        });
        assert_eq!(ctrl.state.folder.len(), 2);

        let undo_cmds = ctrl.dispatch_action(Action::Undo);
        assert!(undo_cmds
            .iter()
            .any(|c| matches!(c, AppCommand::ExecuteUndo { .. })));

        // Toggle Option 2 Inspector -> requests lazy EXIF + GPU histogram
        let insp_cmds = ctrl.dispatch_action(Action::ToggleInspector);
        assert!(ctrl.state.inspector.initialized);
        assert!(ctrl.state.inspector.open);
        assert!(insp_cmds
            .iter()
            .any(|c| matches!(c, AppCommand::LoadExif { .. })));
        assert!(insp_cmds
            .iter()
            .any(|c| matches!(c, AppCommand::ComputeHistogram { .. })));

        // Esc closes inspector first, second Esc closes window
        let esc1 = ctrl.dispatch_action(Action::DismissOrClose);
        assert!(!ctrl.state.inspector.open);
        assert!(!esc1.iter().any(|c| matches!(c, AppCommand::CloseWindow)));

        let esc2 = ctrl.dispatch_action(Action::DismissOrClose);
        assert!(esc2.iter().any(|c| matches!(c, AppCommand::CloseWindow)));
    }

    #[test]
    fn deleting_last_image_emits_clear_image_command() {
        let mut ctrl = AppController::new(VitroConfig::default(), Viewport::new(1280.0, 720.0), 96);
        let path = PathBuf::from(r"C:\solo\only.png");
        let _ = ctrl.open_initial_file(path.clone());
        let gen = ctrl.state.folder.generation();
        let mut img =
            DecodedImage::from_rgba8(1, 1, vec![10, 20, 30, 255], ImageSourceFormat::Png, false);
        img.source_path = Some(path.clone());
        ctrl.handle_event(AppEvent::ImageDecoded {
            generation: gen,
            image: Arc::new(img),
        });
        assert!(ctrl.current_image.is_some());

        let cmds = ctrl.handle_event(AppEvent::FileOpCompleted {
            action: FileAction::RecycleDelete {
                original_path: path,
                folder_index: 0,
            },
            message: "Deleted only.png".into(),
        });
        assert!(ctrl.current_image.is_none());
        assert!(ctrl.state.active_image.is_none());
        assert!(cmds.iter().any(|c| matches!(c, AppCommand::ClearImage)));
    }

    #[test]
    fn navigation_emits_immediate_redraw_and_filmstrip_evicts_distant_thumbs() {
        let mut ctrl =
            AppController::new(VitroConfig::default(), Viewport::new(1920.0, 1080.0), 96);
        let entries: Vec<PathBuf> = (0..130)
            .map(|i| PathBuf::from(format!(r"C:\album\img_{i:03}.jpg")))
            .collect();
        ctrl.handle_event(AppEvent::FolderScanned {
            entries: entries.clone(),
            active_index: Some(60),
        });

        let next_cmds = ctrl.dispatch_action(Action::NextImage);
        assert!(
            next_cmds
                .iter()
                .any(|c| matches!(c, AppCommand::RequestRedraw)),
            "NextImage must emit RequestRedraw for instant title/index feedback"
        );
        let prefetch_count = next_cmds
            .iter()
            .filter(|c| {
                matches!(
                    c,
                    AppCommand::DecodeFile {
                        priority: DecodePriority::Prefetch,
                        ..
                    }
                )
            })
            .count();
        assert!(
            prefetch_count <= 2,
            "prefetch fanout should stay tight (<= 2), got {prefetch_count}"
        );

        // Flood 110 filmstrip thumbnails -> distant entries evict while nearby entries remain
        for p in entries.iter().take(110) {
            let thumb = Arc::new(vitro_core::FilmstripThumb {
                width: 96,
                height: 64,
                rgba8: vec![0u8; 96 * 64 * 4],
            });
            ctrl.handle_event(AppEvent::ThumbnailReady {
                path: p.clone(),
                thumb,
            });
        }
        assert!(
            ctrl.state.filmstrip_thumbs.len() <= 96,
            "filmstrip_thumbs exceeded cap: {}",
            ctrl.state.filmstrip_thumbs.len()
        );
        assert!(
            ctrl.state.filmstrip_thumbs.contains_key(&entries[61]),
            "active photo thumbnail should remain resident after distant eviction"
        );
    }
}
