use crate::i18n::Language;
use crate::panels::AppAction;
use kadr_core::{
    AddTrack, Clip, ClipPropsSnapshot, LinkClips, Project, RemoveTrack, SetClipProps,
    SetTrackFlags, Time, Track, TrackKind, UnlinkClips,
};

pub(super) fn show_track_header_context_menu(
    hdr_menu: &egui::Response,
    trk: &Track,
    project: &Project,
    lang: Language,
    actions: &mut Vec<AppAction>,
) {
    hdr_menu.context_menu(|ui| {
        if ui
            .button(if trk.muted {
                lang.t("Unmute Track", "Включить дорожку")
            } else {
                lang.t("Mute Track", "Заглушить дорожку")
            })
            .clicked()
        {
            actions.push(AppAction::ExecuteCommand(Box::new(SetTrackFlags::new(
                trk.id,
                Some(!trk.muted),
                None,
                None,
            ))));
            ui.close();
        }
        if ui
            .button(if trk.solo {
                lang.t("Unsolo Track", "Снять соло")
            } else {
                lang.t("Solo Track", "Соло дорожки")
            })
            .clicked()
        {
            actions.push(AppAction::ExecuteCommand(Box::new(SetTrackFlags::new(
                trk.id,
                None,
                None,
                Some(!trk.solo),
            ))));
            ui.close();
        }
        if ui
            .button(if trk.locked {
                lang.t("Unlock Track", "Разблокировать дорожку")
            } else {
                lang.t("Lock Track", "Заблокировать дорожку")
            })
            .clicked()
        {
            actions.push(AppAction::ExecuteCommand(Box::new(SetTrackFlags::new(
                trk.id,
                None,
                Some(!trk.locked),
                None,
            ))));
            ui.close();
        }
        ui.separator();
        if ui
            .button(lang.t("Add Video Track", "Добавить видеодорожку"))
            .clicked()
        {
            let n = project.timeline.video_tracks.len() + 1;
            actions.push(AppAction::ExecuteCommand(Box::new(AddTrack::new(
                TrackKind::Video,
                format!("V{n}"),
            ))));
            ui.close();
        }
        if ui
            .button(lang.t("Add Audio Track", "Добавить аудиодорожку"))
            .clicked()
        {
            let n = project.timeline.audio_tracks.len() + 1;
            actions.push(AppAction::ExecuteCommand(Box::new(AddTrack::new(
                TrackKind::Audio,
                format!("A{n}"),
            ))));
            ui.close();
        }
        let can_remove = !trk.locked
            && match trk.kind {
                TrackKind::Video => project.timeline.video_tracks.len() > 1,
                TrackKind::Audio => project.timeline.audio_tracks.len() > 1,
            };
        if ui
            .add_enabled(
                can_remove,
                egui::Button::new(lang.t("Remove Track", "Удалить дорожку")),
            )
            .clicked()
        {
            actions.push(AppAction::ExecuteCommand(Box::new(RemoveTrack::new(
                trk.id,
            ))));
            ui.close();
        }
    });
}

pub(super) fn show_clip_context_menu(
    b_resp: &egui::Response,
    clip: &Clip,
    trk_kind: TrackKind,
    ctx: &super::TimelineCtx<'_>,
    actions: &mut Vec<AppAction>,
) {
    let is_selected = ctx.selected_clips.contains(&clip.id);
    let selected_clips = ctx.selected_clips;
    let playhead = ctx.playhead;
    let lang = ctx.lang;
    b_resp.context_menu(|ui| {
        if !is_selected {
            actions.push(AppAction::SelectClip(Some(clip.id)));
        }
        if ui
            .button(lang.t("Split at Playhead (S)", "Разрезать по курсору (S)"))
            .clicked()
        {
            actions.push(AppAction::SplitAtPlayhead);
            ui.close();
        }
        if ui
            .button(lang.t("Copy (Ctrl+C)", "Копировать (Ctrl+C)"))
            .clicked()
        {
            actions.push(AppAction::CopySelected);
            ui.close();
        }
        ui.separator();
        if ui.button(lang.t("Delete (Del)", "Удалить (Del)")).clicked() {
            actions.push(AppAction::DeleteSelected);
            ui.close();
        }
        if ui
            .button(lang.t(
                "Ripple Delete (Shift+Del)",
                "Удалить со сдвигом (Shift+Del)",
            ))
            .clicked()
        {
            actions.push(AppAction::RippleDeleteSelected);
            ui.close();
        }
        ui.separator();
        if clip.link.is_some() {
            if ui
                .button(lang.t("Unlink Clips", "Развязать клипы"))
                .clicked()
            {
                actions.push(AppAction::ExecuteCommand(Box::new(UnlinkClips::new(vec![
                    clip.id,
                ]))));
                ui.close();
            }
        } else if selected_clips.len() >= 2
            && ui
                .button(lang.t("Link Selected Clips", "Связать выбранные"))
                .clicked()
        {
            actions.push(AppAction::ExecuteCommand(Box::new(LinkClips::new(
                selected_clips.iter().copied().collect(),
            ))));
            ui.close();
        }
        if ui
            .button(lang.t("Add Clip Marker", "Добавить маркер на клип"))
            .clicked()
        {
            let src_t = if clip.contains(playhead) {
                clip.timeline_to_source(playhead)
            } else {
                clip.source_in + clip.source_duration().scale(kadr_core::Rational::new(1, 2))
            };
            actions.push(AppAction::AddMarkerAt {
                time: src_t,
                clip_id: Some(clip.id),
            });
            ui.close();
        }
        if trk_kind == TrackKind::Video
            && ui
                .button(lang.t("Reset Transform", "Сбросить трансформацию"))
                .clicked()
        {
            actions.push(AppAction::ExecuteCommand(Box::new(SetClipProps::new(
                clip.id,
                ClipPropsSnapshot {
                    transform: Default::default(),
                    opacity: 1.0,
                    audio: clip.audio,
                    color_adjust: clip.color_adjust(),
                },
                None,
            ))));
            ui.close();
        }
    });
}

pub(super) fn show_empty_canvas_context_menu(
    bg_resp: &egui::Response,
    rmb_time: Time,
    lang: Language,
    actions: &mut Vec<AppAction>,
) {
    bg_resp.context_menu(|ui| {
        if ui
            .button(lang.t("Paste Clips Here (Ctrl+V)", "Вставить клипы сюда (Ctrl+V)"))
            .clicked()
        {
            actions.push(AppAction::PasteAt(Some(rmb_time)));
            ui.close();
        }
        if ui
            .button(lang.t("Add Marker Here (M)", "Добавить маркер здесь (M)"))
            .clicked()
        {
            actions.push(AppAction::AddMarkerAt {
                time: rmb_time,
                clip_id: None,
            });
            ui.close();
        }
    });
}
