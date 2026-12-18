use super::KadrApp;
use crate::media_workers::ProxyWorkerEvent;
use egui::{ColorImage, TextureOptions};
use kadr_core::{ClipId, ImportMedia, MediaAsset, MediaId, RelocateMedia};
use kadr_media::{ProxyResolution, ProxyStatus, find_existing_proxy};
use std::path::PathBuf;
use std::time::{Duration, Instant};

impl KadrApp {
    pub(super) fn refresh_missing_media(&mut self) {
        self.media_caches.missing_media.clear();
        for asset in self.project.media.assets.values() {
            if !asset.path.exists() {
                self.media_caches.missing_media.insert(asset.id);
            }
        }
        if !self.media_caches.missing_media.is_empty() {
            let n = self.media_caches.missing_media.len();
            self.set_status(format!(
                "{n} {}",
                self.lang.t(
                    "media file(s) missing — see Media Pool to relocate",
                    "медиафайл(ов) не найдено — укажите путь в пуле медиа",
                )
            ));
        }
    }

    pub(super) fn scan_cached_proxies(&mut self) {
        self.media_caches.proxy_statuses.clear();
        self.playback.clear_proxy_paths();
        let assets: Vec<MediaAsset> = self.project.media.assets.values().cloned().collect();
        for asset in assets {
            if asset.video.is_some()
                && !asset.is_image
                && !self.media_caches.missing_media.contains(&asset.id)
                && let Some((res, path)) = find_existing_proxy(&asset.path)
            {
                self.playback.set_proxy_path(asset.id, Some(path.clone()));
                self.media_caches.proxy_statuses.insert(
                    asset.id,
                    ProxyStatus::Ready {
                        path,
                        resolution: res,
                    },
                );
            }
        }
    }

    fn scan_proxy_for_asset(&mut self, asset: &MediaAsset) {
        if asset.video.is_some()
            && !asset.is_image
            && asset.path.exists()
            && let Some((res, path)) = find_existing_proxy(&asset.path)
        {
            self.playback.set_proxy_path(asset.id, Some(path.clone()));
            self.media_caches.proxy_statuses.insert(
                asset.id,
                ProxyStatus::Ready {
                    path,
                    resolution: res,
                },
            );
        }
    }

    pub(super) fn spawn_asset_analysis(&self, ctx: egui::Context, asset: MediaAsset) {
        self.media_workers
            .enqueue_analysis(ctx, asset, self.project.settings.sample_rate);
    }

    pub(super) fn import_paths(&mut self, ctx: &egui::Context, paths: &[PathBuf]) {
        if paths.is_empty() {
            return;
        }
        self.set_status(format!(
            "{} {}...",
            self.lang.t("Importing", "Импорт"),
            paths.len()
        ));
        for path in paths.iter().cloned() {
            self.media_workers.enqueue_import(ctx.clone(), path);
        }
    }

    pub(super) fn open_import_dialog(&mut self, ctx: &egui::Context) {
        if let Some(files) = rfd::FileDialog::new()
            .add_filter(
                "Media Files",
                &[
                    "mp4", "mov", "mkv", "webm", "avi", "wav", "mp3", "aac", "flac", "ogg", "m4a",
                    "opus", "png", "jpg", "jpeg", "webp", "bmp",
                ],
            )
            .pick_files()
        {
            self.import_paths(ctx, &files);
        }
    }

    pub(super) fn open_replace_audio_dialog(&mut self, ctx: &egui::Context, clip_id: ClipId) {
        let Some(path) = rfd::FileDialog::new()
            .set_title(self.lang.t(
                "Select replacement audio file",
                "Выберите файл для замены звука",
            ))
            .add_filter(
                "Audio / Video",
                &[
                    "mp3", "wav", "flac", "aac", "m4a", "ogg", "opus", "mp4", "mov", "mkv", "webm",
                    "avi",
                ],
            )
            .pick_file()
        else {
            return;
        };

        if let Some(existing_id) = self
            .project
            .media
            .assets
            .values()
            .find(|a| a.path == path)
            .map(|a| a.id)
        {
            self.replace_clip_audio_with_asset(clip_id, existing_id);
            return;
        }

        self.media_caches.pending_audio_replace = Some((clip_id, path.clone()));
        self.set_status(self.lang.t(
            "Importing replacement audio...",
            "Импорт нового аудиофайла...",
        ));
        self.media_workers.enqueue_import(ctx.clone(), path);
    }

    pub(super) fn relocate_asset(&mut self, ctx: &egui::Context, media_id: MediaId) {
        let Some(existing_name) = self.project.media.get(media_id).map(|a| a.name.clone()) else {
            return;
        };
        if let Some(new_path) = rfd::FileDialog::new()
            .set_title(format!(
                "{}: {existing_name}",
                self.lang.t("Locate missing file", "Укажите пропавший файл")
            ))
            .pick_file()
        {
            self.set_status(format!(
                "{} {existing_name}...",
                self.lang
                    .t("Probing relocated file for", "Анализ файла для")
            ));
            self.media_workers
                .enqueue_relocate(ctx.clone(), media_id, new_path);
        }
    }

    pub(super) fn generate_proxy_for(
        &mut self,
        ctx: &egui::Context,
        media_id: MediaId,
        res: ProxyResolution,
    ) {
        let Some(asset) = self.project.media.get(media_id).cloned() else {
            return;
        };
        if asset.video.is_none()
            || asset.is_image
            || self.media_caches.missing_media.contains(&media_id)
        {
            return;
        }
        let name = asset.name.clone();
        self.media_caches.proxy_statuses.insert(
            media_id,
            ProxyStatus::Generating {
                progress: 0.0,
                resolution: res,
            },
        );
        self.media_workers
            .enqueue_proxy(ctx.clone(), asset, res, self.perf.hw_proxy_encode);
        self.set_status(format!(
            "{} ({}) — {name}...",
            self.lang.t("Generating proxy", "Создание прокси"),
            res.label()
        ));
    }

    pub(super) fn delete_proxy_for(&mut self, media_id: MediaId) {
        if let Some(path) = self.project.media.get(media_id).map(|a| a.path.clone()) {
            // Cancel any in-flight or queued proxy transcode for this asset FIRST, then serialize
            // on-disk deletion through the proxy worker so a rapid re-generation cannot race with it.
            self.media_workers.cancel_proxy_for(media_id);
            self.media_workers.enqueue_proxy_delete(path);
            self.media_caches.proxy_statuses.remove(&media_id);
            self.playback.set_proxy_path(media_id, None);
            self.set_status(self.lang.t("Proxy deleted", "Прокси удалён"));
        }
    }

    /// Drains bounded async thumbnail, scrub-strip, waveform, proxy, import, and relocate
    /// completions while not locked by an active export or recovery modal.
    pub(super) fn drain_media_workers(&mut self, ctx: &egui::Context) {
        const UPLOAD_BUDGET: Duration = Duration::from_micros(2_000);
        const MAX_THUMBS_PER_FRAME: usize = 4;
        const MAX_STRIPS_PER_FRAME: usize = 2;

        let upload_start = Instant::now();
        let mut thumbs_uploaded = 0usize;
        let mut budget_hit = false;
        while thumbs_uploaded < MAX_THUMBS_PER_FRAME {
            if thumbs_uploaded > 0 && upload_start.elapsed() >= UPLOAD_BUDGET {
                budget_hit = true;
                break;
            }
            let Ok((id, thumb)) = self.media_workers.try_recv_thumb() else {
                break;
            };
            if self.project.media.assets.contains_key(&id) {
                let img = ColorImage::from_rgba_unmultiplied(
                    [thumb.width as usize, thumb.height as usize],
                    &thumb.rgba8,
                );
                let tex = ctx.load_texture(format!("thumb_{}", id.0), img, TextureOptions::LINEAR);
                self.media_caches.thumbnails.insert(id, tex);
                thumbs_uploaded += 1;
            }
        }
        let mut strips_uploaded = 0usize;
        while strips_uploaded < MAX_STRIPS_PER_FRAME {
            if (thumbs_uploaded > 0 || strips_uploaded > 0)
                && upload_start.elapsed() >= UPLOAD_BUDGET
            {
                budget_hit = true;
                break;
            }
            let Ok((id, strip)) = self.media_workers.try_recv_scrub() else {
                break;
            };
            if self.project.media.assets.contains_key(&id) {
                let img = ColorImage::from_rgba_unmultiplied(
                    [strip.total_width() as usize, strip.frame_height as usize],
                    &strip.rgba8,
                );
                let tex = ctx.load_texture(format!("scrub_{}", id.0), img, TextureOptions::LINEAR);
                self.media_caches
                    .scrub_strips
                    .insert(id, (tex, strip.frame_count));
                strips_uploaded += 1;
            }
        }
        if budget_hit
            || thumbs_uploaded == MAX_THUMBS_PER_FRAME
            || strips_uploaded == MAX_STRIPS_PER_FRAME
        {
            ctx.request_repaint();
        }
        while let Ok((id, peaks)) = self.media_workers.try_recv_wave() {
            if self.project.media.assets.contains_key(&id) {
                self.media_caches.waveforms.entries.insert(id, peaks);
            }
        }
        while let Ok(ev) = self.media_workers.try_recv_proxy() {
            match ev {
                ProxyWorkerEvent::Progress {
                    media_id,
                    resolution,
                    progress,
                } => {
                    if self.project.media.assets.contains_key(&media_id) {
                        self.media_caches.proxy_statuses.insert(
                            media_id,
                            ProxyStatus::Generating {
                                progress,
                                resolution,
                            },
                        );
                    }
                }
                ProxyWorkerEvent::Ready {
                    media_id,
                    resolution,
                    path,
                } => {
                    if self.project.media.assets.contains_key(&media_id) {
                        self.playback.set_proxy_path(media_id, Some(path.clone()));
                        self.media_caches
                            .proxy_statuses
                            .insert(media_id, ProxyStatus::Ready { path, resolution });
                        let name = self
                            .project
                            .media
                            .get(media_id)
                            .map(|a| a.name.clone())
                            .unwrap_or_default();
                        self.set_status(format!(
                            "{} ({}) — {name}",
                            self.lang.t("Proxy ready", "Прокси готов"),
                            resolution.label()
                        ));
                    }
                }
                ProxyWorkerEvent::Failed { media_id, error } => {
                    if self.project.media.assets.contains_key(&media_id) {
                        self.media_caches
                            .proxy_statuses
                            .insert(media_id, ProxyStatus::Failed(error.clone()));
                        self.set_status(format!(
                            "{}: {error}",
                            self.lang.t("Proxy failed", "Ошибка прокси")
                        ));
                    }
                }
            }
        }

        let mut imported_count = 0usize;
        let mut last_imported_name = None;
        let mut audio_replace_ready: Option<(ClipId, MediaId)> = None;
        while let Ok(res) = self.media_workers.try_recv_import() {
            match res {
                Ok(asset) => {
                    let name = asset.name.clone();
                    let imported_id = asset.id;
                    let imported_path = asset.path.clone();
                    let asset_copy = asset.clone();
                    match self
                        .history
                        .execute(&mut self.project, Box::new(ImportMedia::new(asset)))
                    {
                        Ok(()) => {
                            self.scan_proxy_for_asset(&asset_copy);
                            self.spawn_asset_analysis(ctx.clone(), asset_copy);
                            imported_count += 1;
                            last_imported_name = Some(name);
                            if let Some((target_clip, expected_path)) =
                                &self.media_caches.pending_audio_replace
                                && *expected_path == imported_path
                            {
                                audio_replace_ready = Some((*target_clip, imported_id));
                                self.media_caches.pending_audio_replace = None;
                            }
                        }
                        Err(e) => {
                            if let Some((_, expected_path)) =
                                &self.media_caches.pending_audio_replace
                                && *expected_path == imported_path
                            {
                                self.media_caches.pending_audio_replace = None;
                            }
                            self.set_status(format!(
                                "{}: {e}",
                                self.lang.t("Import blocked", "Импорт заблокирован")
                            ));
                        }
                    }
                }
                Err((path, err)) => {
                    if let Some((_, expected_path)) = &self.media_caches.pending_audio_replace
                        && *expected_path == path
                    {
                        self.media_caches.pending_audio_replace = None;
                    }
                    self.set_status(format!(
                        "{} {}: {err}",
                        self.lang.t("Failed to import", "Не удалось импортировать"),
                        path.display()
                    ));
                }
            }
        }
        if imported_count > 0 {
            self.sync_after_project_change();
            if imported_count == 1
                && let Some(name) = last_imported_name
            {
                self.set_status(format!(
                    "{} {name}",
                    self.lang.t("Imported", "Импортирован")
                ));
            } else {
                self.set_status(format!(
                    "{} {imported_count}",
                    self.lang.t("Imported files:", "Импортировано файлов:")
                ));
            }
        }
        if let Some((target_clip, media_id)) = audio_replace_ready {
            self.replace_clip_audio_with_asset(target_clip, media_id);
        }
        while let Ok(res) = self.media_workers.try_recv_relocate() {
            match res {
                Ok((media_id, probed)) => {
                    let new_name = probed.name.clone();
                    let probed_copy = probed.clone();
                    let before_rev = self.history.revision();
                    self.execute_command(Box::new(RelocateMedia::new(media_id, probed)));
                    if self.history.revision() != before_rev {
                        self.media_caches.thumbnails.remove(&media_id);
                        self.media_caches.scrub_strips.remove(&media_id);
                        self.media_caches.waveforms.entries.remove(&media_id);
                        self.media_caches.proxy_statuses.remove(&media_id);
                        self.media_workers.cancel_proxy_for(media_id);
                        self.playback.set_proxy_path(media_id, None);
                        self.refresh_missing_media();
                        self.scan_proxy_for_asset(&probed_copy);
                        self.spawn_asset_analysis(ctx.clone(), probed_copy);
                        self.set_status(format!(
                            "{} {new_name}",
                            self.lang.t("Relocated", "Восстановлен")
                        ));
                    }
                }
                Err((_media_id, path, err)) => {
                    self.set_status(format!(
                        "{} {}: {err}",
                        self.lang
                            .t("Relocate failed for", "Не удалось восстановить"),
                        path.display()
                    ));
                }
            }
        }
    }
}
