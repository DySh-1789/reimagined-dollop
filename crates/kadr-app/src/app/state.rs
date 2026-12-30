use crate::dialogs::ai::AiDialogState;
use crate::dialogs::command_palette::CommandPaletteState;
use crate::dialogs::export::ExportDialogState;
use crate::panels::inspector::InspectorTab;
use crate::panels::preview::{PreviewGizmoState, PreviewQuality};
use crate::panels::scopes::ScopesState;
use crossbeam_channel::{Receiver, Sender, unbounded};
use egui::TextureHandle;
use kadr_audio::WaveformCache;
use kadr_core::{ClipId, MarkerColor, MarkerId, MediaId, MemoryBudgetPreset, Project};
use kadr_media::ProxyStatus;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

pub struct CliOptions {
    pub open_project: Option<PathBuf>,
    pub seek_secs: Option<f64>,
    pub screenshot_path: Option<PathBuf>,
}

pub(super) struct ScreenshotRunner {
    pub(super) out_path: PathBuf,
    pub(super) frames_seen: u32,
    pub(super) requested: bool,
    pub(super) done: Arc<AtomicBool>,
}

pub(super) struct RecoveryPrompt {
    pub(super) main_path: Option<PathBuf>,
    pub(super) autosave_path: PathBuf,
}

pub(super) struct MarkerEditPrompt {
    pub(super) marker_id: MarkerId,
    pub(super) label: String,
    pub(super) color: MarkerColor,
    pub(super) focus_input: bool,
}

/// Project file path, dirty/autosave tracking, background autosave channel, and close-guard flag.
pub(super) struct ProjectSession {
    pub(super) project_path: Option<PathBuf>,
    /// True whenever the project has edits not explicitly saved to the main `.kadr` file.
    pub(super) unsaved_changes: bool,
    /// True when the latest edits have not yet been flushed to `.autosave`.
    pub(super) autosave_dirty: bool,
    pub(super) edit_revision: u64,
    pub(super) autosave_in_flight: Arc<AtomicBool>,
    pub(super) autosave_result_tx: Sender<(u64, Result<(), String>)>,
    pub(super) autosave_result_rx: Receiver<(u64, Result<(), String>)>,
    pub(super) autosave_handle: Option<std::thread::JoinHandle<()>>,
    pub(super) last_autosave: Instant,
    pub(super) allow_close: bool,
}

impl ProjectSession {
    pub(super) fn new(project_path: Option<PathBuf>) -> Self {
        let (autosave_result_tx, autosave_result_rx) = unbounded();
        Self {
            project_path,
            unsaved_changes: false,
            autosave_dirty: false,
            edit_revision: 0,
            autosave_in_flight: Arc::new(AtomicBool::new(false)),
            autosave_result_tx,
            autosave_result_rx,
            autosave_handle: None,
            last_autosave: Instant::now(),
            allow_close: false,
        }
    }

    pub(super) fn join_autosave(&mut self) {
        if let Some(handle) = self.autosave_handle.take() {
            let _ = handle.join();
        }
    }
}

/// User-persisted performance, VRAM, hardware decode/encode, and proxy playback preferences.
pub(super) struct PerformanceSettings {
    pub(super) memory_preset: MemoryBudgetPreset,
    pub(super) compact_vram_pref: bool,
    pub(super) compact_vram: bool,
    pub(super) hw_decode_enabled: bool,
    pub(super) hw_proxy_encode: bool,
    pub(super) use_proxies: bool,
}

/// GPU preview viewport state, overlays, scopes, render cache invalidation, status toast, and screenshots.
pub(super) struct ViewportState {
    pub(super) preview_tex_id: egui::TextureId,
    pub(super) preview_dims: (u32, u32),
    pub(super) preview_target_dims: (u32, u32),
    pub(super) preview_quality: PreviewQuality,
    /// Preview display zoom (`None` = Fit, `Some(0.5)` = 50%, `Some(1.0)` = 100%).
    pub(super) preview_zoom: Option<f32>,
    pub(super) preview_muted: bool,
    pub(super) show_gizmos: bool,
    pub(super) show_safe_margins: bool,
    pub(super) show_rule_of_thirds: bool,
    pub(super) scopes: ScopesState,
    pub(super) gizmo_state: PreviewGizmoState,
    pub(super) last_rendered_hash: u64,
    pub(super) last_rendered_rev: u64,
    pub(super) status_msg: Option<(String, Instant)>,
    pub(super) screenshot: Option<ScreenshotRunner>,
}

/// Persistent UI panel state (Inspector active tab and docked Subtitles & AI workbench state).
#[derive(Default)]
pub(super) struct UiPanelState {
    pub(super) inspector_tab: InspectorTab,
    pub(super) captions_editor: crate::panels::captions_editor::CaptionsEditorState,
}

/// UI-side media caches: GPU thumbnails, scrub strips, proxy statuses, waveforms, and missing set.
#[derive(Default)]
pub(super) struct MediaUiCaches {
    pub(super) thumbnails: HashMap<MediaId, TextureHandle>,
    pub(super) scrub_strips: HashMap<MediaId, (TextureHandle, u32)>,
    pub(super) proxy_statuses: HashMap<MediaId, ProxyStatus>,
    pub(super) waveforms: WaveformCache,
    pub(super) missing_media: HashSet<MediaId>,
    pub(super) pending_audio_replace: Option<(ClipId, PathBuf)>,
}

impl MediaUiCaches {
    pub(super) fn retain_for_project(&mut self, project: &Project) {
        self.thumbnails
            .retain(|id, _| project.media.assets.contains_key(id));
        self.scrub_strips
            .retain(|id, _| project.media.assets.contains_key(id));
        self.proxy_statuses
            .retain(|id, _| project.media.assets.contains_key(id));
        self.waveforms
            .entries
            .retain(|id, _| project.media.assets.contains_key(id));
        self.missing_media
            .retain(|id| project.media.assets.contains_key(id));
    }

    pub(super) fn clear_media_caches(&mut self) {
        self.thumbnails.clear();
        self.scrub_strips.clear();
        self.proxy_statuses.clear();
        self.waveforms.entries.clear();
        self.missing_media.clear();
        self.pending_audio_replace = None;
    }
}

/// Active modal dialogs and overlay prompts.
pub(super) struct DialogState {
    pub(super) command_palette: CommandPaletteState,
    pub(super) marker_edit: Option<MarkerEditPrompt>,
    pub(super) export_dialog: Option<ExportDialogState>,
    pub(super) ai_dialog: AiDialogState,
    pub(super) recovery_prompt: Option<RecoveryPrompt>,
    pub(super) close_confirm_open: bool,
}
