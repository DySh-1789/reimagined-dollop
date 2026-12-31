use crate::wgpu;
use kadr_core::{ColorInfo, PixelFormat, VideoFrame};
use std::collections::HashMap;

pub struct UploadedFrame {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub color: ColorInfo,
    pub p0: wgpu::TextureView,
    pub p1: wgpu::TextureView,
    pub p2: wgpu::TextureView,
    /// `true` when `p0`/`p1`/`p2` came straight from `FrameUploader`'s cached frame map without
    /// re-uploading or reallocating textures, allowing `Compositor` to reuse cached `BindGroup`s.
    pub cache_hit: bool,
}

const MAX_UPLOAD_POOL_BYTES: usize = 64 * 1024 * 1024;
const STALE_BUCKET_FRAMES: u64 = 4;

type PlaneKey = (u32, u32, wgpu::TextureFormat);

struct PooledTex {
    tex: wgpu::Texture,
    view: wgpu::TextureView,
    bytes: usize,
    last_used_frame: u64,
}

struct CachedFrame {
    width: u32,
    height: u32,
    format: PixelFormat,
    planes: Vec<(PlaneKey, PooledTex)>,
    bytes: usize,
    last_used_frame: u64,
}

pub struct FrameUploader {
    dummy_view: wgpu::TextureView,
    _dummy_tex: wgpu::Texture,
    dummy_uv_view: wgpu::TextureView,
    _dummy_uv_tex: wgpu::Texture,
    free_pool: HashMap<PlaneKey, Vec<PooledTex>>,
    cached_frames: HashMap<u64, CachedFrame>,
    scratch_used: Vec<(PlaneKey, PooledTex)>,
    cur_scratch_bytes: usize,
    pooled_bytes: usize,
    frame_seq: u64,
    upload_count: u64,
    cache_hit_count: u64,
    eviction_gen: u64,
}

impl FrameUploader {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let dummy_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kadr_dummy_1x1"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &dummy_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &[128u8],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(1),
                rows_per_image: Some(1),
            },
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
        let dummy_view = dummy_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let dummy_uv_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kadr_dummy_uv_1x1"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rg8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &dummy_uv_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &[128u8, 128u8],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(2),
                rows_per_image: Some(1),
            },
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
        let dummy_uv_view = dummy_uv_tex.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            dummy_view,
            _dummy_tex: dummy_tex,
            dummy_uv_view,
            _dummy_uv_tex: dummy_uv_tex,
            free_pool: HashMap::new(),
            cached_frames: HashMap::new(),
            scratch_used: Vec::new(),
            cur_scratch_bytes: 0,
            pooled_bytes: 0,
            frame_seq: 0,
            upload_count: 0,
            cache_hit_count: 0,
            eviction_gen: 0,
        }
    }

    pub fn pooled_bytes(&self) -> usize {
        self.pooled_bytes
    }

    pub fn upload_count(&self) -> u64 {
        self.upload_count
    }

    pub fn cache_hit_count(&self) -> u64 {
        self.cache_hit_count
    }

    pub fn eviction_gen(&self) -> u64 {
        self.eviction_gen
    }

    pub fn clear_caches(&mut self) {
        self.cached_frames.clear();
        self.free_pool.clear();
        self.scratch_used.clear();
        self.cur_scratch_bytes = 0;
        self.pooled_bytes = 0;
        self.eviction_gen = self.eviction_gen.wrapping_add(1);
    }

    pub fn has_cached_frame(&self, frame_id: u64) -> bool {
        frame_id != 0 && self.cached_frames.contains_key(&frame_id)
    }

    pub fn begin_frame(&mut self) {
        let prev_frame = self.frame_seq;

        // Return anonymous scratch textures from the previous frame to the free pool.
        for (key, mut pt) in self.scratch_used.drain(..) {
            pt.last_used_frame = prev_frame;
            self.free_pool.entry(key).or_default().push(pt);
        }

        // Compute previous frame's active working set so multi-layer 4K frames don't thrash
        // textures every frame (soft working-set budget).
        let prev_cached_bytes: usize = self
            .cached_frames
            .values()
            .filter(|c| c.last_used_frame == prev_frame)
            .map(|c| c.bytes)
            .sum();
        let prev_working_set_bytes = self.cur_scratch_bytes.saturating_add(prev_cached_bytes);
        self.cur_scratch_bytes = 0;

        self.frame_seq = self.frame_seq.wrapping_add(1);
        let cur = self.frame_seq;
        let effective_budget = MAX_UPLOAD_POOL_BYTES.max(prev_working_set_bytes);

        // Evict stale unused free-pool textures (> STALE_BUCKET_FRAMES old).
        self.free_pool.retain(|_, list| {
            list.retain(|pt| {
                let keep = cur.saturating_sub(pt.last_used_frame) <= STALE_BUCKET_FRAMES;
                if !keep {
                    self.pooled_bytes = self.pooled_bytes.saturating_sub(pt.bytes);
                }
                keep
            });
            !list.is_empty()
        });

        // Evict stale cached frames (> STALE_BUCKET_FRAMES old) and return their planes to
        // `free_pool` when within budget so steady playback reuses textures instead of
        // recreating them every frame.
        let stale_ids: Vec<u64> = self
            .cached_frames
            .iter()
            .filter(|(_, entry)| cur.saturating_sub(entry.last_used_frame) > STALE_BUCKET_FRAMES)
            .map(|(id, _)| *id)
            .collect();
        if !stale_ids.is_empty() {
            self.eviction_gen = self.eviction_gen.wrapping_add(1);
            for fid in stale_ids {
                if let Some(entry) = self.cached_frames.remove(&fid) {
                    if self.pooled_bytes <= effective_budget {
                        for (k, pt) in entry.planes {
                            self.free_pool.entry(k).or_default().push(pt);
                        }
                    } else {
                        self.pooled_bytes = self.pooled_bytes.saturating_sub(entry.bytes);
                    }
                }
            }
        }

        // Incremental LRU eviction when over effective budget, protecting prev_frame working set.
        while self.pooled_bytes > effective_budget {
            // 1. Prefer freeing the oldest unused texture in free_pool.
            let oldest_free = self
                .free_pool
                .iter()
                .filter_map(|(k, list)| {
                    list.iter()
                        .enumerate()
                        .min_by_key(|(_, pt)| (pt.last_used_frame, std::cmp::Reverse(pt.bytes)))
                        .map(|(idx, pt)| (*k, idx, pt.last_used_frame, pt.bytes))
                })
                .min_by_key(|&(_, _, f, b)| (f, std::cmp::Reverse(b)));
            if let Some((key, idx, last_f, _)) = oldest_free
                && last_f < prev_frame
            {
                if let Some(list) = self.free_pool.get_mut(&key) {
                    let pt = list.swap_remove(idx);
                    self.pooled_bytes = self.pooled_bytes.saturating_sub(pt.bytes);
                    if list.is_empty() {
                        self.free_pool.remove(&key);
                    }
                }
                continue;
            }

            // 2. Next, evict oldest cached frame not used in the previous frame.
            let oldest_cached = self
                .cached_frames
                .iter()
                .filter(|(_, c)| c.last_used_frame < prev_frame)
                .min_by_key(|(_, c)| (c.last_used_frame, std::cmp::Reverse(c.bytes)))
                .map(|(id, _)| *id);
            if let Some(fid) = oldest_cached {
                if let Some(removed) = self.cached_frames.remove(&fid) {
                    self.pooled_bytes = self.pooled_bytes.saturating_sub(removed.bytes);
                    self.eviction_gen = self.eviction_gen.wrapping_add(1);
                }
                continue;
            }

            // 3. Finally, if free_pool still holds surplus textures from prev_frame, trim them.
            if let Some((key, idx, _, _)) = oldest_free {
                if let Some(list) = self.free_pool.get_mut(&key) {
                    let pt = list.swap_remove(idx);
                    self.pooled_bytes = self.pooled_bytes.saturating_sub(pt.bytes);
                    if list.is_empty() {
                        self.free_pool.remove(&key);
                    }
                }
                continue;
            }

            break;
        }
    }

    pub fn upload(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &VideoFrame,
    ) -> UploadedFrame {
        let w = frame.width.max(1);
        let h = frame.height.max(1);

        // Fast path: cache hit by monotonic frame_id -> zero GPU upload!
        if frame.frame_id != 0 {
            if let Some(entry) = self.cached_frames.get_mut(&frame.frame_id)
                && entry.width == w
                && entry.height == h
                && entry.format == frame.format
                && !entry.planes.is_empty()
            {
                entry.last_used_frame = self.frame_seq;
                for (_, pt) in &mut entry.planes {
                    pt.last_used_frame = self.frame_seq;
                }
                self.cache_hit_count = self.cache_hit_count.saturating_add(1);
                let p0 = entry
                    .planes
                    .first()
                    .map(|(_, pt)| pt.view.clone())
                    .unwrap_or_else(|| self.dummy_view.clone());
                let p1 = entry
                    .planes
                    .get(1)
                    .map(|(_, pt)| pt.view.clone())
                    .unwrap_or_else(|| {
                        if frame.format == PixelFormat::Nv12 {
                            self.dummy_uv_view.clone()
                        } else {
                            self.dummy_view.clone()
                        }
                    });
                let p2 = entry
                    .planes
                    .get(2)
                    .map(|(_, pt)| pt.view.clone())
                    .unwrap_or_else(|| self.dummy_view.clone());
                return UploadedFrame {
                    width: w,
                    height: h,
                    format: frame.format,
                    color: frame.color,
                    p0,
                    p1,
                    p2,
                    cache_hit: true,
                };
            }
            if let Some(old) = self.cached_frames.remove(&frame.frame_id) {
                self.eviction_gen = self.eviction_gen.wrapping_add(1);
                for (k, pt) in old.planes {
                    self.free_pool.entry(k).or_default().push(pt);
                }
            }
        }

        let mut uploaded_planes: Vec<(PlaneKey, PooledTex)> = Vec::with_capacity(3);
        let dummy = self.dummy_view.clone();
        let dummy_uv = self.dummy_uv_view.clone();
        let dummy_triple = || (dummy.clone(), dummy.clone(), dummy.clone());
        let dummy_nv12_triple = || (dummy.clone(), dummy_uv.clone(), dummy.clone());
        let (p0, p1, p2) = match frame.format {
            PixelFormat::Yuv420p => {
                if frame.planes.len() < 3 {
                    dummy_triple()
                } else {
                    let cw = w.div_ceil(2);
                    let ch = h.div_ceil(2);
                    let t0 = self.acquire_and_write_plane(
                        device,
                        queue,
                        "y_plane",
                        w,
                        h,
                        wgpu::TextureFormat::R8Unorm,
                        &frame.planes[0].data,
                        frame.planes[0].stride,
                        1,
                    );
                    let t1 = self.acquire_and_write_plane(
                        device,
                        queue,
                        "u_plane",
                        cw,
                        ch,
                        wgpu::TextureFormat::R8Unorm,
                        &frame.planes[1].data,
                        frame.planes[1].stride,
                        1,
                    );
                    let t2 = self.acquire_and_write_plane(
                        device,
                        queue,
                        "v_plane",
                        cw,
                        ch,
                        wgpu::TextureFormat::R8Unorm,
                        &frame.planes[2].data,
                        frame.planes[2].stride,
                        1,
                    );
                    match (t0, t1, t2) {
                        (Some(t0), Some(t1), Some(t2)) => {
                            let v0 = t0.1.view.clone();
                            let v1 = t1.1.view.clone();
                            let v2 = t2.1.view.clone();
                            uploaded_planes.push(t0);
                            uploaded_planes.push(t1);
                            uploaded_planes.push(t2);
                            (v0, v1, v2)
                        }
                        (t0, t1, t2) => {
                            for (k, pt) in [t0, t1, t2].into_iter().flatten() {
                                self.free_pool.entry(k).or_default().push(pt);
                            }
                            dummy_triple()
                        }
                    }
                }
            }
            PixelFormat::Nv12 => {
                if frame.planes.len() < 2 {
                    dummy_nv12_triple()
                } else {
                    let cw = w.div_ceil(2);
                    let ch = h.div_ceil(2);
                    let t0 = self.acquire_and_write_plane(
                        device,
                        queue,
                        "nv12_y",
                        w,
                        h,
                        wgpu::TextureFormat::R8Unorm,
                        &frame.planes[0].data,
                        frame.planes[0].stride,
                        1,
                    );
                    let t1 = self.acquire_and_write_plane(
                        device,
                        queue,
                        "nv12_uv",
                        cw,
                        ch,
                        wgpu::TextureFormat::Rg8Unorm,
                        &frame.planes[1].data,
                        frame.planes[1].stride,
                        2,
                    );
                    match (t0, t1) {
                        (Some(t0), Some(t1)) => {
                            let v0 = t0.1.view.clone();
                            let v1 = t1.1.view.clone();
                            uploaded_planes.push(t0);
                            uploaded_planes.push(t1);
                            (v0, v1, dummy.clone())
                        }
                        (t0, t1) => {
                            for (k, pt) in [t0, t1].into_iter().flatten() {
                                self.free_pool.entry(k).or_default().push(pt);
                            }
                            dummy_nv12_triple()
                        }
                    }
                }
            }
            PixelFormat::Rgba8 => {
                if frame.planes.is_empty() {
                    dummy_triple()
                } else if let Some(t0) = self.acquire_and_write_plane(
                    device,
                    queue,
                    "rgba8",
                    w,
                    h,
                    wgpu::TextureFormat::Rgba8Unorm,
                    &frame.planes[0].data,
                    frame.planes[0].stride,
                    4,
                ) {
                    let v0 = t0.1.view.clone();
                    uploaded_planes.push(t0);
                    (v0, dummy.clone(), dummy.clone())
                } else {
                    dummy_triple()
                }
            }
        };

        if !uploaded_planes.is_empty() {
            self.upload_count = self.upload_count.saturating_add(1);
        }
        let entry_bytes: usize = uploaded_planes.iter().map(|(_, pt)| pt.bytes).sum();

        if frame.frame_id != 0 && !uploaded_planes.is_empty() {
            self.cached_frames.insert(
                frame.frame_id,
                CachedFrame {
                    width: w,
                    height: h,
                    format: frame.format,
                    planes: uploaded_planes,
                    bytes: entry_bytes,
                    last_used_frame: self.frame_seq,
                },
            );
        } else {
            self.cur_scratch_bytes = self.cur_scratch_bytes.saturating_add(entry_bytes);
            self.scratch_used.extend(uploaded_planes);
        }

        UploadedFrame {
            width: w,
            height: h,
            format: frame.format,
            color: frame.color,
            p0,
            p1,
            p2,
            cache_hit: false,
        }
    }

    fn recycle_oldest_inactive_cached(&mut self, wanted_key: PlaneKey) -> Option<PooledTex> {
        let cur = self.frame_seq;
        // Look for an inactive cached frame (not used in current or previous frame) that owns a
        // matching plane so streaming playback reuses textures without calling create_texture.
        let candidate_id = self
            .cached_frames
            .iter()
            .filter(|(_, c)| {
                c.last_used_frame < cur.saturating_sub(1)
                    && c.planes.iter().any(|(k, _)| *k == wanted_key)
            })
            .min_by_key(|(_, c)| c.last_used_frame)
            .map(|(id, _)| *id)?;
        let removed = self.cached_frames.remove(&candidate_id)?;
        self.eviction_gen = self.eviction_gen.wrapping_add(1);
        let mut found = None;
        for (k, pt) in removed.planes {
            if found.is_none() && k == wanted_key {
                found = Some(pt);
            } else {
                self.free_pool.entry(k).or_default().push(pt);
            }
        }
        found
    }

    #[allow(clippy::too_many_arguments)]
    fn acquire_and_write_plane(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        label: &str,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
        data: &[u8],
        stride: u32,
        bpp: u32,
    ) -> Option<(PlaneKey, PooledTex)> {
        let max_dim = device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width > max_dim || height > max_dim {
            return None;
        }
        let min_row = width.checked_mul(bpp)?;
        if stride < min_row {
            return None;
        }
        let bpr = stride;
        let needed_bytes = (bpr as usize)
            .checked_mul(height.saturating_sub(1) as usize)?
            .checked_add(min_row as usize)?;
        if data.len() < needed_bytes {
            return None;
        }

        let key = (width, height, format);
        let bytes_per_tex = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(bpp as usize);

        let mut pt = if let Some(list) = self.free_pool.get_mut(&key)
            && let Some(pt) = list.pop()
        {
            pt
        } else if self.pooled_bytes.saturating_add(bytes_per_tex) > MAX_UPLOAD_POOL_BYTES
            && let Some(pt) = self.recycle_oldest_inactive_cached(key)
        {
            pt
        } else {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            self.pooled_bytes = self.pooled_bytes.saturating_add(bytes_per_tex);
            PooledTex {
                tex,
                view,
                bytes: bytes_per_tex,
                last_used_frame: self.frame_seq,
            }
        };
        pt.last_used_frame = self.frame_seq;

        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &pt.tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bpr),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        Some((key, pt))
    }
}
