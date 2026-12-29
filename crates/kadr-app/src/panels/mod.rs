pub mod inspector;
pub mod media_pool;
pub mod preview;
pub mod scopes;
pub mod timeline;
pub mod vu_meter;

use crate::i18n::Language;
use kadr_core::{
    AspectPreset, CaptionId, CaptionStyle, ClipAudioDsp, ClipEffectsParams, ClipId, ColorPreset,
    Command, Easing, KeyframeParam, LutGradeParams, MarkerId, MediaId, Rational, Time, TitleId,
    TitleOverlay, TitlePreset, TrackId, TransitionId, TransitionKind,
};
use kadr_media::ProxyResolution;

#[derive(Clone, Debug)]
pub struct DragAssetPayload(pub MediaId);

#[derive(Clone, Debug)]
pub struct DragTransitionPayload(pub TransitionKind);

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PoolTab {
    Media,
    Transitions,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum EditTool {
    #[default]
    Select,
    Ripple,
    Rolling,
    Slip,
    Slide,
}

impl EditTool {
    pub const ALL: [Self; 5] = [
        Self::Select,
        Self::Ripple,
        Self::Rolling,
        Self::Slip,
        Self::Slide,
    ];

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Select => "V",
            Self::Ripple => "B",
            Self::Rolling => "N",
            Self::Slip => "Y",
            Self::Slide => "U",
        }
    }

    pub const fn tooltip(self, lang: Language) -> &'static str {
        match self {
            Self::Select => lang.t("Select / Move (V)", "Выделение / Перемещение (V)"),
            Self::Ripple => lang.t("Ripple Trim (B)", "Обрезка со сдвигом — Ripple (B)"),
            Self::Rolling => lang.t("Rolling Edit (N)", "Сдвиг стыка — Rolling (N)"),
            Self::Slip => lang.t("Slip Clip (Y)", "Прокрутка контента — Slip (Y)"),
            Self::Slide => lang.t("Slide Clip (U)", "Скольжение клипа — Slide (U)"),
        }
    }
}

#[derive(Debug)]
pub enum AppAction {
    OpenImportDialog,
    OpenAiDialog,
    RelocateAsset(MediaId),
    GenerateProxy(MediaId, ProxyResolution),
    DeleteProxy(MediaId),
    AddAssetToTimeline {
        asset_id: MediaId,
        target_track: Option<TrackId>,
        at_time: Option<Time>,
    },
    ExecuteCommand(Box<dyn Command>),
    SetKeyframe {
        clip_id: ClipId,
        param: KeyframeParam,
        time: Time,
        value: f32,
        easing: Easing,
    },
    RemoveKeyframe {
        clip_id: ClipId,
        param: KeyframeParam,
        time: Time,
    },
    ClearKeyframes {
        clip_id: ClipId,
        param: KeyframeParam,
    },
    SetClipEffects {
        clip_id: ClipId,
        effects: ClipEffectsParams,
    },
    SetClipAudioDsp {
        track_id: TrackId,
        clip_id: ClipId,
        dsp: ClipAudioDsp,
    },
    SetClipSpeed {
        clip_id: ClipId,
        speed: Rational,
    },
    ApplyColorPreset(ColorPreset),
    ApplyLutGrade {
        clip_id: ClipId,
        grade: LutGradeParams,
    },
    ApplyAspectPreset(AspectPreset),
    CopyClipAttributes,
    PasteClipAttributes,
    InsertFreezeFrame {
        track_id: TrackId,
        clip_id: ClipId,
    },
    SetTransitionKind {
        track_id: TrackId,
        transition_id: TransitionId,
        kind: TransitionKind,
    },
    SelectTitle(Option<TitleId>),
    SelectCaption(Option<CaptionId>),
    AddTitlePreset(TitlePreset),
    UpdateTitle(TitleOverlay),
    RemoveTitle(TitleId),
    SetCaptionStyle(CaptionStyle),
    ToggleScopes,
    ToggleEffectsBypass,
    #[allow(dead_code)]
    CopyYouTubeChapters,
    SeekTo(Time),
    SelectClip(Option<ClipId>),
    SelectClips(Vec<ClipId>),
    ToggleSelectClip(ClipId),
    AddSelectClip(ClipId),
    SelectTransition(Option<(TrackId, TransitionId)>),
    SetEditTool(EditTool),
    SplitAtPlayhead,
    CopySelected,
    PasteAt(Option<Time>),
    DeleteSelected,
    RippleDeleteSelected,
    RemoveAudioOnly(ClipId),
    ReplaceClipAudioFromFile(ClipId),
    ReplaceClipAudioWithAsset {
        clip_id: ClipId,
        media_id: MediaId,
    },
    AddMarkerAt {
        time: Time,
        clip_id: Option<ClipId>,
    },
    EditMarkerPrompt(MarkerId),
    SetStatus(String),
}
