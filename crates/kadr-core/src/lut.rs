//! Adobe `.cube` 3D LUT parser, tetrahedral evaluator, perceptual Oklab grade fitter,
//! and built-in cinematic LUT presets.

/// Minimum supported 3D LUT dimension per axis.
const MIN_LUT_3D_SIZE: usize = 2;
/// Maximum supported 3D LUT dimension per axis.
const MAX_LUT_3D_SIZE: usize = 65;

/// Parsed Adobe `.cube` 3D lookup table.
///
/// Entries in [`Self::table`] are stored in standard `.cube` R-fastest order:
/// `idx = r + g * size + b * size * size`.
#[derive(Clone, Debug, PartialEq)]
pub struct CubeLut {
    pub title: String,
    pub size: usize,
    pub domain_min: [f32; 3],
    pub domain_max: [f32; 3],
    pub table: Vec<[f32; 3]>,
}

/// Fitted or preset color-grading parameters compatible with 3-way color wheels.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct LutGradeParams {
    /// Additive brightness offset (neutral `0.0`, range `-0.5..=0.5`).
    pub brightness: f32,
    /// Contrast multiplier (neutral `1.0`, range `0.5..=1.8`).
    pub contrast: f32,
    /// Saturation multiplier (neutral `1.0`, range `0.0..=2.0`).
    pub saturation: f32,
    /// Warm/cool white-balance shift (neutral `0.0`, range `-1.0..=1.0`).
    pub temperature: f32,
    /// Green/magenta tint shift (neutral `0.0`, range `-1.0..=1.0`).
    pub tint: f32,
    /// Shadow RGB offset (neutral `[0.0; 3]`, range `-0.35..=0.35`).
    pub lift: [f32; 3],
    /// Midtone additive RGB offset (neutral `0.0`, range `-0.35..=0.35`).
    /// Callers converting to `ClipEffectsParams::gamma` (multiplicative, neutral `1.0`) must add `1.0`.
    pub gamma: [f32; 3],
    /// Highlight additive RGB offset (neutral `0.0`, range `-0.35..=0.35`).
    /// Callers converting to `ClipEffectsParams::gain` (multiplicative, neutral `1.0`) must add `1.0`.
    pub gain: [f32; 3],
}

impl Default for LutGradeParams {
    fn default() -> Self {
        Self {
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            temperature: 0.0,
            tint: 0.0,
            lift: [0.0; 3],
            gamma: [0.0; 3],
            gain: [0.0; 3],
        }
    }
}

fn sanitize_finite_clamp(v: f32, lo: f32, hi: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(lo, hi)
    } else {
        fallback
    }
}

impl LutGradeParams {
    fn clamped(self) -> Self {
        Self {
            brightness: sanitize_finite_clamp(self.brightness, -0.5, 0.5, 0.0),
            contrast: sanitize_finite_clamp(self.contrast, 0.5, 1.8, 1.0),
            saturation: sanitize_finite_clamp(self.saturation, 0.0, 2.0, 1.0),
            temperature: sanitize_finite_clamp(self.temperature, -1.0, 1.0, 0.0),
            tint: sanitize_finite_clamp(self.tint, -1.0, 1.0, 0.0),
            lift: clamp_rgb(
                [
                    sanitize_finite_clamp(self.lift[0], -0.35, 0.35, 0.0),
                    sanitize_finite_clamp(self.lift[1], -0.35, 0.35, 0.0),
                    sanitize_finite_clamp(self.lift[2], -0.35, 0.35, 0.0),
                ],
                -0.35,
                0.35,
            ),
            gamma: clamp_rgb(
                [
                    sanitize_finite_clamp(self.gamma[0], -0.35, 0.35, 0.0),
                    sanitize_finite_clamp(self.gamma[1], -0.35, 0.35, 0.0),
                    sanitize_finite_clamp(self.gamma[2], -0.35, 0.35, 0.0),
                ],
                -0.35,
                0.35,
            ),
            gain: clamp_rgb(
                [
                    sanitize_finite_clamp(self.gain[0], -0.35, 0.35, 0.0),
                    sanitize_finite_clamp(self.gain[1], -0.35, 0.35, 0.0),
                    sanitize_finite_clamp(self.gain[2], -0.35, 0.35, 0.0),
                ],
                -0.35,
                0.35,
            ),
        }
    }

    fn blend_from_identity(self, intensity: f32) -> Self {
        let t = if intensity.is_finite() {
            intensity.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let id = Self::default();
        Self {
            brightness: lerp(id.brightness, self.brightness, t),
            contrast: lerp(id.contrast, self.contrast, t),
            saturation: lerp(id.saturation, self.saturation, t),
            temperature: lerp(id.temperature, self.temperature, t),
            tint: lerp(id.tint, self.tint, t),
            lift: lerp3(id.lift, self.lift, t),
            gamma: lerp3(id.gamma, self.gamma, t),
            gain: lerp3(id.gain, self.gain, t),
        }
        .clamped()
    }
}

/// Built-in cinematic LUT presets.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum CinemaLutPreset {
    TealOrange,
    FilmWarm,
    MoodyCold,
    HighContrastBw,
}

impl CinemaLutPreset {
    pub const ALL: &'static [CinemaLutPreset] = &[
        Self::TealOrange,
        Self::FilmWarm,
        Self::MoodyCold,
        Self::HighContrastBw,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::TealOrange => "Teal & Orange",
            Self::FilmWarm => "Film Warm",
            Self::MoodyCold => "Moody Cold",
            Self::HighContrastBw => "High Contrast B&W",
        }
    }

    pub fn label_ru(self) -> &'static str {
        match self {
            Self::TealOrange => "Бирюза и оранжевый",
            Self::FilmWarm => "Тёплая плёнка",
            Self::MoodyCold => "Холодный нуар",
            Self::HighContrastBw => "Контрастное Ч/Б",
        }
    }

    /// Returns the preset's grade blended with neutral identity by `intensity.clamp(0.0, 1.0)`.
    pub fn grade(self, intensity: f32) -> LutGradeParams {
        let full = match self {
            Self::TealOrange => LutGradeParams {
                brightness: -0.02,
                contrast: 1.18,
                saturation: 1.08,
                temperature: 0.14,
                tint: -0.04,
                lift: [-0.06, 0.02, 0.08],
                gamma: [0.02, 0.0, -0.03],
                gain: [0.10, 0.03, -0.09],
            },
            Self::FilmWarm => LutGradeParams {
                brightness: 0.03,
                contrast: 1.06,
                saturation: 0.92,
                temperature: 0.28,
                tint: 0.06,
                lift: [0.04, 0.02, -0.03],
                gamma: [0.04, 0.01, -0.05],
                gain: [0.09, 0.03, -0.08],
            },
            Self::MoodyCold => LutGradeParams {
                brightness: -0.05,
                contrast: 1.24,
                saturation: 0.72,
                temperature: -0.32,
                tint: -0.06,
                lift: [-0.05, -0.01, 0.07],
                gamma: [-0.04, 0.0, 0.06],
                gain: [-0.06, 0.01, 0.08],
            },
            Self::HighContrastBw => LutGradeParams {
                brightness: 0.0,
                contrast: 1.38,
                saturation: 0.0,
                temperature: 0.0,
                tint: 0.0,
                lift: [-0.04, -0.04, -0.04],
                gamma: [0.0, 0.0, 0.0],
                gain: [0.06, 0.06, 0.06],
            },
        };
        full.blend_from_identity(intensity)
    }
}

/// Parses an Adobe `.cube` 3D LUT file from text.
pub fn parse_cube_lut(input: &str) -> Result<CubeLut, String> {
    let content = input.strip_prefix('\u{feff}').unwrap_or(input);

    let mut title = String::new();
    let mut size: Option<usize> = None;
    let mut domain_min = [0.0_f32; 3];
    let mut domain_max = [1.0_f32; 3];
    let mut has_domain_min = false;
    let mut has_domain_max = false;
    let mut table: Vec<[f32; 3]> = Vec::new();

    for (line_idx, raw_line) in content.lines().enumerate() {
        let line_no = line_idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        // Handle TITLE before stripping inline `#` so `#` inside quoted titles is preserved.
        if let Some(rest) = strip_keyword(trimmed, "TITLE") {
            title = parse_title(rest, line_no)?;
            continue;
        }

        let clean = match trimmed.find('#') {
            Some(pos) => trimmed[..pos].trim(),
            None => trimmed,
        };
        if clean.is_empty() {
            continue;
        }

        if strip_keyword(clean, "LUT_1D_SIZE").is_some() {
            return Err(format!(
                "line {line_no}: 1D LUTs (LUT_1D_SIZE) are not supported; expected a 3D LUT (LUT_3D_SIZE)"
            ));
        }

        if let Some(rest) = strip_keyword(clean, "LUT_3D_SIZE") {
            if size.is_some() {
                return Err(format!("line {line_no}: duplicate LUT_3D_SIZE header"));
            }
            let n: usize = rest
                .parse()
                .map_err(|_| format!("line {line_no}: invalid LUT_3D_SIZE value '{rest}'"))?;
            if !(MIN_LUT_3D_SIZE..=MAX_LUT_3D_SIZE).contains(&n) {
                return Err(format!(
                    "line {line_no}: LUT_3D_SIZE {n} out of supported range ({MIN_LUT_3D_SIZE}..={MAX_LUT_3D_SIZE})"
                ));
            }
            size = Some(n);
            let est = (input.len() / 6).min(n * n * n);
            table.reserve(est);
            continue;
        }

        if let Some(rest) = strip_keyword(clean, "DOMAIN_MIN") {
            if has_domain_min {
                return Err(format!("line {line_no}: duplicate DOMAIN_MIN header"));
            }
            has_domain_min = true;
            domain_min = parse_rgb_triplet(rest, line_no, "DOMAIN_MIN")?;
            continue;
        }

        if let Some(rest) = strip_keyword(clean, "DOMAIN_MAX") {
            if has_domain_max {
                return Err(format!("line {line_no}: duplicate DOMAIN_MAX header"));
            }
            has_domain_max = true;
            domain_max = parse_rgb_triplet(rest, line_no, "DOMAIN_MAX")?;
            continue;
        }

        // Data row: must appear after LUT_3D_SIZE and contain 3 finite floats.
        let Some(n) = size else {
            return Err(format!(
                "line {line_no}: LUT data row before LUT_3D_SIZE header"
            ));
        };
        let rgb = parse_rgb_triplet(clean, line_no, "LUT entry")?;
        let expected = n * n * n;
        if table.len() >= expected {
            return Err(format!(
                "line {line_no}: too many LUT entries (expected {expected} for size {n})"
            ));
        }
        table.push(rgb);
    }

    let size = size.ok_or_else(|| "missing required LUT_3D_SIZE header".to_string())?;

    for c in 0..3 {
        let span = domain_max[c] - domain_min[c];
        if !span.is_finite() || span <= f32::EPSILON {
            return Err(format!(
                "invalid domain on channel {c}: DOMAIN_MAX ({}) must be greater than DOMAIN_MIN ({})",
                domain_max[c], domain_min[c]
            ));
        }
    }

    let expected = size * size * size;
    if table.len() != expected {
        return Err(format!(
            "truncated or malformed .cube LUT: expected {expected} entries for size {size}, found {}",
            table.len()
        ));
    }

    Ok(CubeLut {
        title,
        size,
        domain_min,
        domain_max,
        table,
    })
}

impl CubeLut {
    /// Returns precomputed reciprocal domain spans `1.0 / (domain_max[i] - domain_min[i])`,
    /// or `0.0` for degenerate channels.
    #[inline]
    pub fn inv_span(&self) -> [f32; 3] {
        [
            reciprocal_span(self.domain_min[0], self.domain_max[0]),
            reciprocal_span(self.domain_min[1], self.domain_max[1]),
            reciprocal_span(self.domain_min[2], self.domain_max[2]),
        ]
    }

    /// Evaluates the 3D LUT at `(r, g, b)` using domain normalization, clamping to `0.0..=1.0`,
    /// and 4-tap tetrahedral interpolation across the 6 simplices of the cube cell.
    pub fn sample(&self, r: f32, g: f32, b: f32) -> [f32; 3] {
        let expected = self
            .size
            .saturating_mul(self.size)
            .saturating_mul(self.size);
        if self.size < MIN_LUT_3D_SIZE || self.table.len() < expected {
            let clamp01 = |v: f32| {
                if v.is_finite() {
                    v.clamp(0.0, 1.0)
                } else {
                    0.0
                }
            };
            return [clamp01(r), clamp01(g), clamp01(b)];
        }

        let inv = self.inv_span();
        let nr = normalize_with_inv_span(r, self.domain_min[0], inv[0]);
        let ng = normalize_with_inv_span(g, self.domain_min[1], inv[1]);
        let nb = normalize_with_inv_span(b, self.domain_min[2], inv[2]);

        let max_idx = (self.size - 1) as f32;
        let rx = nr * max_idx;
        let gx = ng * max_idx;
        let bx = nb * max_idx;

        let r0 = (rx.floor() as usize).min(self.size - 1);
        let g0 = (gx.floor() as usize).min(self.size - 1);
        let b0 = (bx.floor() as usize).min(self.size - 1);

        let r1 = (r0 + 1).min(self.size - 1);
        let g1 = (g0 + 1).min(self.size - 1);
        let b1 = (b0 + 1).min(self.size - 1);

        let fr = rx - r0 as f32;
        let fg = gx - g0 as f32;
        let fb = bx - b0 as f32;

        let c000 = self.at(r0, g0, b0);
        let c111 = self.at(r1, g1, b1);

        if fr >= fg {
            if fg >= fb {
                tetra_blend(
                    c000,
                    self.at(r1, g0, b0),
                    self.at(r1, g1, b0),
                    c111,
                    fr,
                    fg,
                    fb,
                )
            } else if fr >= fb {
                tetra_blend(
                    c000,
                    self.at(r1, g0, b0),
                    self.at(r1, g0, b1),
                    c111,
                    fr,
                    fb,
                    fg,
                )
            } else {
                tetra_blend(
                    c000,
                    self.at(r0, g0, b1),
                    self.at(r1, g0, b1),
                    c111,
                    fb,
                    fr,
                    fg,
                )
            }
        } else if fb > fg {
            tetra_blend(
                c000,
                self.at(r0, g0, b1),
                self.at(r0, g1, b1),
                c111,
                fb,
                fg,
                fr,
            )
        } else if fb > fr {
            tetra_blend(
                c000,
                self.at(r0, g1, b0),
                self.at(r0, g1, b1),
                c111,
                fg,
                fb,
                fr,
            )
        } else {
            tetra_blend(
                c000,
                self.at(r0, g1, b0),
                self.at(r1, g1, b0),
                c111,
                fg,
                fr,
                fb,
            )
        }
    }

    /// Fits color-wheel grading parameters to this LUT using perceptual Oklab lightness/chroma
    /// analysis with Ridge-regularized residual regression, separating luminance slope/offset
    /// from chroma `temperature`/`tint` so color shifts are never double-counted.
    pub fn fit_grade(&self, intensity: f32) -> LutGradeParams {
        const NEUTRAL_STOPS: [f32; 5] = [0.15, 0.30, 0.50, 0.70, 0.85];
        const RIDGE: f32 = 1e-4;

        let mut in_l = [0.0_f32; 5];
        let mut out_l = [0.0_f32; 5];
        let mut out_lab = [[0.0_f32; 3]; 5];
        let mut sum_in_l = 0.0_f32;
        let mut sum_out_l = 0.0_f32;

        for (i, &v) in NEUTRAL_STOPS.iter().enumerate() {
            let src_lab = srgb_to_oklab([v, v, v]);
            let dst_lab = srgb_to_oklab(self.sample(v, v, v));
            in_l[i] = src_lab[0];
            out_l[i] = dst_lab[0];
            out_lab[i] = dst_lab;
            sum_in_l += src_lab[0];
            sum_out_l += dst_lab[0];
        }

        let mean_in_l = sum_in_l / NEUTRAL_STOPS.len() as f32;
        let mean_out_l = sum_out_l / NEUTRAL_STOPS.len() as f32;

        let mut num_slope = 0.0_f32;
        let mut den_slope = 0.0_f32;
        for i in 0..NEUTRAL_STOPS.len() {
            let dx = in_l[i] - mean_in_l;
            let residual = (out_l[i] - mean_out_l) - dx;
            num_slope += dx * residual;
            den_slope += dx * dx;
        }
        let contrast = 1.0 + num_slope / (den_slope + RIDGE);
        let brightness = (mean_out_l - mean_in_l) * 1.15;

        // Perceptual Oklab chroma regression for saturation around identity.
        let chroma_probes: [[f32; 3]; 3] = [[0.8, 0.2, 0.2], [0.2, 0.8, 0.2], [0.2, 0.2, 0.8]];
        let mut num_sat = 0.0_f32;
        let mut den_sat = 0.0_f32;
        for &probe in &chroma_probes {
            let c_in = oklab_chroma(srgb_to_oklab(probe));
            let c_out = oklab_chroma(srgb_to_oklab(self.sample(probe[0], probe[1], probe[2])));
            num_sat += c_in * (c_out - c_in);
            den_sat += c_in * c_in;
        }
        let saturation = 1.0 + num_sat / (den_sat + RIDGE);

        // Separate global white-balance chroma shift (Oklab a/b) from per-range residuals
        // so lift/gamma/gain never double-count global temperature/tint.
        let lab_s = out_lab[0]; // 0.15 shadows
        let lab_m = out_lab[2]; // 0.50 midtones
        let lab_h = out_lab[4]; // 0.85 highlights

        let avg_a = 0.2 * lab_s[1] + 0.5 * lab_m[1] + 0.3 * lab_h[1];
        let avg_b = 0.2 * lab_s[2] + 0.5 * lab_m[2] + 0.3 * lab_h[2];

        let wb_shrink = 1.0 / (1.0 + RIDGE);
        // Oklab +b = yellow (warm) / -b = blue (cool); +a = magenta / -a = green.
        let temperature = avg_b * 4.5 * wb_shrink;
        let tint = avg_a * 4.5 * wb_shrink;

        let lift = residual_chroma_rgb_offset(lab_s, avg_a, avg_b);
        let gamma = residual_chroma_rgb_offset(lab_m, avg_a, avg_b);
        let gain = residual_chroma_rgb_offset(lab_h, avg_a, avg_b);

        let full = LutGradeParams {
            brightness,
            contrast,
            saturation,
            temperature,
            tint,
            lift,
            gamma,
            gain,
        }
        .clamped();

        full.blend_from_identity(intensity)
    }

    #[inline]
    fn at(&self, r: usize, g: usize, b: usize) -> [f32; 3] {
        self.table[r + g * self.size + b * self.size * self.size]
    }
}

fn strip_keyword<'a>(line: &'a str, keyword: &str) -> Option<&'a str> {
    let mut parts = line.splitn(2, char::is_whitespace);
    let head = parts.next()?;
    if head.eq_ignore_ascii_case(keyword) {
        Some(parts.next().unwrap_or("").trim())
    } else {
        None
    }
}

fn parse_title(raw: &str, line_no: usize) -> Result<String, String> {
    let trimmed = raw.trim();
    if let Some(stripped) = trimmed.strip_prefix('"') {
        if let Some(end) = stripped.find('"') {
            return Ok(stripped[..end].to_string());
        }
        return Err(format!("line {line_no}: unclosed quoted TITLE string"));
    }
    Ok(match trimmed.find('#') {
        Some(pos) => trimmed[..pos].trim().to_string(),
        None => trimmed.to_string(),
    })
}

fn parse_rgb_triplet(text: &str, line_no: usize, context: &str) -> Result<[f32; 3], String> {
    let mut iter = text.split_whitespace();
    let r = parse_finite_f32(iter.next(), line_no, context)?;
    let g = parse_finite_f32(iter.next(), line_no, context)?;
    let b = parse_finite_f32(iter.next(), line_no, context)?;
    if iter.next().is_some() {
        return Err(format!(
            "line {line_no}: expected exactly 3 values for {context}, found extra tokens"
        ));
    }
    Ok([r, g, b])
}

fn parse_finite_f32(token: Option<&str>, line_no: usize, context: &str) -> Result<f32, String> {
    let tok = token.ok_or_else(|| format!("line {line_no}: incomplete {context} triplet"))?;
    let val: f32 = tok
        .parse()
        .map_err(|_| format!("line {line_no}: invalid float '{tok}' in {context}"))?;
    if !val.is_finite() {
        return Err(format!(
            "line {line_no}: non-finite float '{tok}' in {context}"
        ));
    }
    Ok(val)
}

#[inline]
fn reciprocal_span(min: f32, max: f32) -> f32 {
    let span = max - min;
    if span.abs() > f32::EPSILON && span.is_finite() {
        1.0 / span
    } else {
        0.0
    }
}

#[inline]
fn normalize_with_inv_span(value: f32, min: f32, inv_span: f32) -> f32 {
    if !value.is_finite() || inv_span == 0.0 {
        return 0.0;
    }
    ((value - min) * inv_span).clamp(0.0, 1.0)
}

#[inline]
fn tetra_blend(
    c0: [f32; 3],
    c1: [f32; 3],
    c2: [f32; 3],
    c3: [f32; 3],
    w1: f32,
    w2: f32,
    w3: f32,
) -> [f32; 3] {
    let blend_ch = |a: f32, b: f32, c: f32, d: f32| -> f32 {
        let (a, b, c, d) = (f64::from(a), f64::from(b), f64::from(c), f64::from(d));
        let (x1, x2, x3) = (f64::from(w1), f64::from(w2), f64::from(w3));
        let out = a * (1.0 - x1) + b * (x1 - x2) + c * (x2 - x3) + d * x3;
        if out.is_finite() { out as f32 } else { 0.0 }
    };
    [
        blend_ch(c0[0], c1[0], c2[0], c3[0]),
        blend_ch(c0[1], c1[1], c2[1], c3[1]),
        blend_ch(c0[2], c1[2], c2[2], c3[2]),
    ]
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        lerp(a[0], b[0], t),
        lerp(a[1], b[1], t),
        lerp(a[2], b[2], t),
    ]
}

#[inline]
fn clamp_rgb(v: [f32; 3], min: f32, max: f32) -> [f32; 3] {
    [
        v[0].clamp(min, max),
        v[1].clamp(min, max),
        v[2].clamp(min, max),
    ]
}

#[inline]
fn srgb_to_linear(c: f32) -> f32 {
    let x = c.clamp(0.0, 1.0);
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn linear_to_srgb(c: f32) -> f32 {
    let x = c.clamp(0.0, 1.0);
    if x <= 0.003_130_8 {
        12.92 * x
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    }
}

#[inline]
fn linear_srgb_to_oklab(rgb: [f32; 3]) -> [f32; 3] {
    let l = 0.412_221_46 * rgb[0] + 0.536_332_55 * rgb[1] + 0.051_445_995 * rgb[2];
    let m = 0.211_903_5 * rgb[0] + 0.680_699_5 * rgb[1] + 0.107_396_96 * rgb[2];
    let s = 0.088_302_46 * rgb[0] + 0.281_718_85 * rgb[1] + 0.629_978_7 * rgb[2];

    let l_ = l.max(0.0).cbrt();
    let m_ = m.max(0.0).cbrt();
    let s_ = s.max(0.0).cbrt();

    [
        0.210_454_26 * l_ + 0.793_617_8 * m_ - 0.004_072_047 * s_,
        1.977_998_5 * l_ - 2.428_592_2 * m_ + 0.450_593_7 * s_,
        0.025_904_037 * l_ + 0.782_771_77 * m_ - 0.808_675_77 * s_,
    ]
}

#[inline]
fn oklab_to_linear_srgb(lab: [f32; 3]) -> [f32; 3] {
    let l_ = lab[0] + 0.396_337_78 * lab[1] + 0.215_803_76 * lab[2];
    let m_ = lab[0] - 0.105_561_346 * lab[1] - 0.063_854_17 * lab[2];
    let s_ = lab[0] - 0.089_484_18 * lab[1] - 1.291_485_5 * lab[2];

    let l = l_ * l_ * l_;
    let m = m_ * m_ * m_;
    let s = s_ * s_ * s_;

    [
        4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s,
        -1.268_438 * l + 2.609_757_4 * m - 0.341_319_38 * s,
        -0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s,
    ]
}

#[inline]
fn srgb_to_oklab(rgb: [f32; 3]) -> [f32; 3] {
    linear_srgb_to_oklab([
        srgb_to_linear(rgb[0]),
        srgb_to_linear(rgb[1]),
        srgb_to_linear(rgb[2]),
    ])
}

#[inline]
fn oklab_to_srgb(lab: [f32; 3]) -> [f32; 3] {
    let lin = oklab_to_linear_srgb(lab);
    [
        linear_to_srgb(lin[0]),
        linear_to_srgb(lin[1]),
        linear_to_srgb(lin[2]),
    ]
}

#[inline]
fn oklab_chroma(lab: [f32; 3]) -> f32 {
    (lab[1] * lab[1] + lab[2] * lab[2]).sqrt()
}

/// Converts a stop's residual Oklab chroma `(a - avg_a, b - avg_b)` into a zero-centered
/// sRGB wheel offset relative to the neutral point at the same lightness `L`.
#[inline]
fn residual_chroma_rgb_offset(lab: [f32; 3], avg_a: f32, avg_b: f32) -> [f32; 3] {
    let da = lab[1] - avg_a;
    let db = lab[2] - avg_b;
    let neutral = oklab_to_srgb([lab[0], 0.0, 0.0]);
    let shifted = oklab_to_srgb([lab[0], da, db]);
    [
        shifted[0] - neutral[0],
        shifted[1] - neutral[1],
        shifted[2] - neutral[2],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;

    const IDENTITY_2X2X2: &str = r#"
# Identity 2x2x2 test LUT
TITLE "Identity 2x2x2"
LUT_3D_SIZE 2
DOMAIN_MIN 0.0 0.0 0.0
DOMAIN_MAX 1.0 1.0 1.0

0.0 0.0 0.0
1.0 0.0 0.0
0.0 1.0 0.0
1.0 1.0 0.0
0.0 0.0 1.0
1.0 0.0 1.0
0.0 1.0 1.0
1.0 1.0 1.0
"#;

    fn assert_approx(actual: f32, expected: f32, eps: f32, label: &str) {
        assert!(
            (actual - expected).abs() <= eps,
            "{label}: expected {expected} +/- {eps}, got {actual}"
        );
    }

    fn assert_rgb_approx(actual: [f32; 3], expected: [f32; 3], eps: f32, label: &str) {
        for c in 0..3 {
            assert_approx(actual[c], expected[c], eps, &format!("{label}[{c}]"));
        }
    }

    #[test]
    fn identity_cube_parses_samples_and_fits_neutral() {
        let lut = parse_cube_lut(IDENTITY_2X2X2).expect("identity LUT should parse");
        assert_eq!(lut.title, "Identity 2x2x2");
        assert_eq!(lut.size, 2);
        assert_eq!(lut.domain_min, [0.0, 0.0, 0.0]);
        assert_eq!(lut.domain_max, [1.0, 1.0, 1.0]);
        assert_eq!(lut.table.len(), 8);

        // Exact corners
        for b in [0.0_f32, 1.0] {
            for g in [0.0_f32, 1.0] {
                for r in [0.0_f32, 1.0] {
                    assert_rgb_approx(lut.sample(r, g, b), [r, g, b], 1e-6, "corner");
                }
            }
        }

        // Exact neutral diagonal and interior points under tetrahedral interpolation
        for t in [0.15_f32, 0.37, 0.5, 0.82] {
            assert_rgb_approx(lut.sample(t, t, t), [t, t, t], 1e-6, "neutral diagonal");
        }
        assert_rgb_approx(
            lut.sample(0.7, 0.2, 0.4),
            [0.7, 0.2, 0.4],
            1e-6,
            "simplex interior",
        );

        // Fit grade at full intensity should be near identity
        let grade = lut.fit_grade(1.0);
        assert_approx(grade.brightness, 0.0, 1e-5, "brightness");
        assert_approx(grade.contrast, 1.0, 1e-5, "contrast");
        assert_approx(grade.saturation, 1.0, 1e-5, "saturation");
        assert_approx(grade.temperature, 0.0, 1e-5, "temperature");
        assert_approx(grade.tint, 0.0, 1e-5, "tint");
        assert_rgb_approx(grade.lift, [0.0; 3], 1e-5, "lift");
        assert_rgb_approx(grade.gamma, [0.0; 3], 1e-5, "gamma");
        assert_rgb_approx(grade.gain, [0.0; 3], 1e-5, "gain");
    }

    #[test]
    fn teal_orange_cube_shifts_grade_and_zero_intensity_is_neutral() {
        // Build a 5x5x5 synthetic warm/teal-orange LUT:
        // cool teal in shadows (low luma), warm orange in midtones/highlights.
        let size = 5_usize;
        let mut text = format!("TITLE \"Synthetic Teal Orange\"\nLUT_3D_SIZE {size}\n");
        for bi in 0..size {
            let b = bi as f32 / (size - 1) as f32;
            for gi in 0..size {
                let g = gi as f32 / (size - 1) as f32;
                for ri in 0..size {
                    let r = ri as f32 / (size - 1) as f32;
                    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                    // Shadow weight peaks near 0.15; highlight/midtone warmth peaks above 0.45.
                    let shadow_w = (1.0 - (y / 0.4).clamp(0.0, 1.0)).powi(2);
                    let warm_w = ((y - 0.25) / 0.75).clamp(0.0, 1.0);
                    let out_r = (r - 0.08 * shadow_w + 0.14 * warm_w).clamp(0.0, 1.0);
                    let out_g = (g + 0.01 * shadow_w + 0.02 * warm_w).clamp(0.0, 1.0);
                    let out_b = (b + 0.10 * shadow_w - 0.14 * warm_w).clamp(0.0, 1.0);
                    writeln!(text, "{out_r:.6} {out_g:.6} {out_b:.6}").expect("write to String");
                }
            }
        }

        let lut = parse_cube_lut(&text).expect("synthetic teal-orange LUT should parse");
        let full = lut.fit_grade(1.0);

        // Shadows should lean cool/teal (blue > red in lift)
        assert!(
            full.lift[2] > full.lift[0],
            "expected cool shadow lift (B > R), got {:?}",
            full.lift
        );
        // Highlights should lean warm/orange (red > blue in gain)
        assert!(
            full.gain[0] > full.gain[2],
            "expected warm highlight gain (R > B), got {:?}",
            full.gain
        );
        // Overall midtone+highlight balance should be warm
        assert!(
            full.temperature > 0.0,
            "expected positive temperature, got {}",
            full.temperature
        );

        // Zero intensity must return exact neutral defaults
        let zero = lut.fit_grade(0.0);
        assert_eq!(zero, LutGradeParams::default());
    }

    #[test]
    fn invalid_and_truncated_cubes_return_err() {
        // 1D LUT rejected
        let lut_1d = "LUT_1D_SIZE 2\n0.0 0.0 0.0\n1.0 1.0 1.0\n";
        assert!(parse_cube_lut(lut_1d).is_err());

        // Missing LUT_3D_SIZE
        let missing_size = "TITLE \"No Size\"\n0.0 0.0 0.0\n";
        assert!(parse_cube_lut(missing_size).is_err());

        // Size out of range
        assert!(parse_cube_lut("LUT_3D_SIZE 1\n0.0 0.0 0.0\n").is_err());
        assert!(parse_cube_lut("LUT_3D_SIZE 66\n").is_err());

        // Truncated 2x2x2 (only 4 of 8 rows)
        let truncated = "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n";
        assert!(parse_cube_lut(truncated).is_err());

        // Malformed row (only 2 floats)
        let malformed = "LUT_3D_SIZE 2\n0.0 0.0\n";
        assert!(parse_cube_lut(malformed).is_err());

        // Invalid domain (max <= min)
        let bad_domain = "LUT_3D_SIZE 2\nDOMAIN_MIN 1.0 0.0 0.0\nDOMAIN_MAX 0.5 1.0 1.0\n\
            0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
        assert!(parse_cube_lut(bad_domain).is_err());
    }

    #[test]
    fn all_cinema_presets_produce_valid_clamped_grades() {
        assert_eq!(CinemaLutPreset::ALL.len(), 4);

        for &preset in CinemaLutPreset::ALL {
            assert!(!preset.label().is_empty());
            assert!(!preset.label_ru().is_empty());

            // 0.0 intensity returns exact neutral identity
            assert_eq!(preset.grade(0.0), LutGradeParams::default());

            for intensity in [0.0_f32, 0.5, 1.0, 2.0, -0.5] {
                let g = preset.grade(intensity);
                assert!((-0.5..=0.5).contains(&g.brightness));
                assert!((0.5..=1.8).contains(&g.contrast));
                assert!((0.0..=2.0).contains(&g.saturation));
                assert!((-1.0..=1.0).contains(&g.temperature));
                assert!((-1.0..=1.0).contains(&g.tint));
                for c in 0..3 {
                    assert!((-0.35..=0.35).contains(&g.lift[c]));
                    assert!((-0.35..=0.35).contains(&g.gamma[c]));
                    assert!((-0.35..=0.35).contains(&g.gain[c]));
                }
            }
        }

        // HighContrastBw should fully desaturate at intensity 1.0
        let bw = CinemaLutPreset::HighContrastBw.grade(1.0);
        assert_approx(bw.saturation, 0.0, 1e-6, "bw saturation");
    }

    #[test]
    fn nan_inputs_do_not_poison_lut_sample_or_grade() {
        let lut = parse_cube_lut(IDENTITY_2X2X2).expect("valid identity LUT");
        let sampled = lut.sample(f32::NAN, f32::INFINITY, f32::NEG_INFINITY);
        assert!(sampled.iter().all(|v| v.is_finite()));

        let g = lut.fit_grade(f32::NAN);
        assert_eq!(g, LutGradeParams::default());
        assert_eq!(
            CinemaLutPreset::TealOrange.grade(f32::NAN),
            LutGradeParams::default()
        );
    }

    #[test]
    fn rejects_data_before_header_and_duplicate_domain() {
        let data_before = "0.0 0.0 0.0\nLUT_3D_SIZE 2\n";
        assert!(parse_cube_lut(data_before).is_err());

        let dup_domain_min = "LUT_3D_SIZE 2\nDOMAIN_MIN 0 0 0\nDOMAIN_MIN 0 0 0\n\
            0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
        assert!(parse_cube_lut(dup_domain_min).is_err());

        let dup_domain_max = "LUT_3D_SIZE 2\nDOMAIN_MAX 1 1 1\nDOMAIN_MAX 1 1 1\n\
            0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
        assert!(parse_cube_lut(dup_domain_max).is_err());
    }

    #[test]
    fn rejects_unclosed_quoted_title() {
        let unclosed = "TITLE \"Missing End Quote\nLUT_3D_SIZE 2\n\
            0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
        assert!(parse_cube_lut(unclosed).is_err());
    }
}
