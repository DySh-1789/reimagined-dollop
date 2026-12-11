pub mod inspector;
pub mod media_pool;
pub mod preview;
pub mod timeline;

use kadr_core::{ClipId, Command, MediaId, Time, TrackId, TransitionId, TransitionKind};

#[derive(Clone, Debug)]
pub struct DragAssetPayload(pub MediaId);

#[derive(Clone, Debug)]
pub struct DragTransitionPayload(pub TransitionKind);

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PoolTab {
    Media,
    Transitions,
}

#[derive(Debug)]
pub enum AppAction {
    OpenImportDialog,
    RelocateAsset(MediaId),
    AddAssetToTimeline {
        asset_id: MediaId,
        target_track: Option<TrackId>,
        at_time: Option<Time>,
    },
    ExecuteCommand(Box<dyn Command>),
    SelectClip(Option<ClipId>),
    SelectTransition(Option<(TrackId, TransitionId)>),
    SetStatus(String),
}
