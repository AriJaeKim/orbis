//! Zero-dependency OKLCH/Oklab perceptual color compiler with verbatim
//! APCA `0.0.98G-4g` and WCAG 2.1 dual-gate contrast verification.
//!
//! Compiles all 8 canonical Orbis theme presets (including optical see-through
//! `xreal-hud`) and isoluminant provider tokens from OKLCH into 100% in-sRGB-
//! gamut hexes served by `GET /v1/ui/theme`.
#![forbid(unsafe_code)]

use serde::Serialize;

/// Verbatim APCA `0.0.98G-4g` constants (W3C WCAG 3 candidate model).
const APCA_MAIN_TRC: f64 = 2.4;
const APCA_S_RCO: f64 = 0.212_672_9;
const APCA_S_GCO: f64 = 0.715_152_2;
const APCA_S_BCO: f64 = 0.072_175_0;
const APCA_BLK_THRS: f64 = 0.022;
const APCA_BLK_CLMP: f64 = 1.414;
const APCA_DELTA_Y_MIN: f64 = 0.0005;
const APCA_NORM_BG: f64 = 0.56;
const APCA_NORM_TXT: f64 = 0.57;
const APCA_REV_BG: f64 = 0.65;
const APCA_REV_TXT: f64 = 0.62;
const APCA_SCALE_BOW: f64 = 1.14;
const APCA_SCALE_WOB: f64 = 1.14;
const APCA_LO_CLIP: f64 = 0.1;
const APCA_LO_BOW_OFFSET: f64 = 0.027;
const APCA_LO_WOB_OFFSET: f64 = 0.027;

/// IEC 61966-2-1 / WCAG 2.1 sRGB transfer thresholds.
const SRGB_GAMMA_THRESHOLD: f64 = 0.04045;
const SRGB_LINEAR_THRESHOLD: f64 = 0.003_130_8;

/// CSS Color 4 chroma binary-search gamut mapping limits.
const GAMUT_MAX_ITERS: usize = 16;
const GAMUT_CHROMA_EPS: f64 = 1e-4;
const GAMUT_JND_OK: f64 = 0.02;

/// XREAL 1S optical see-through HUD parameters (indoor office ambient veil).
pub const XREAL_AMBIENT_VEIL: f64 = 0.08;
pub const XREAL_MIN_LC_OST: f64 = 60.0;
pub const XREAL_FONT_SIZE_PX: u8 = 13;
pub const XREAL_FONT_WEIGHT: u16 = 600;
pub const XREAL_BORDER_WIDTH_PX: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Oklch {
    pub l: f64,
    pub c: f64,
    pub h: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Oklab {
    pub l: f64,
    pub a: f64,
    pub b: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Srgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Oklch {
    pub const fn new(l: f64, c: f64, h: f64) -> Self {
        Self { l, c, h }
    }

    pub fn to_oklab(self) -> Oklab {
        let rad = self.h.to_radians();
        Oklab {
            l: self.l,
            a: self.c * rad.cos(),
            b: self.c * rad.sin(),
        }
    }

    pub fn css_string(self) -> String {
        format!("oklch({:.3} {:.3} {:.1})", self.l, self.c, self.h)
    }
}

impl Srgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    pub fn to_hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }
}

/// Converts Oklab to linear sRGB `[r, g, b]` using exact Björn Ottosson matrices.
pub fn oklab_to_linear_srgb(lab: Oklab) -> [f64; 3] {
    let l_ = lab.l + 0.396_337_777_4 * lab.a + 0.215_803_757_3 * lab.b;
    let m_ = lab.l - 0.105_561_345_8 * lab.a - 0.063_854_172_8 * lab.b;
    let s_ = lab.l - 0.089_484_177_5 * lab.a - 1.291_485_548_0 * lab.b;

    let l = l_ * l_ * l_;
    let m = m_ * m_ * m_;
    let s = s_ * s_ * s_;

    [
        4.076_741_662_1 * l - 3.307_711_591_3 * m + 0.230_969_929_2 * s,
        -1.268_438_004_6 * l + 2.609_757_401_1 * m - 0.341_319_396_5 * s,
        -0.004_196_086_3 * l - 0.703_418_614_7 * m + 1.707_614_701_0 * s,
    ]
}

/// Converts linear sRGB `[r, g, b]` to Oklab using exact Björn Ottosson matrices.
pub fn linear_srgb_to_oklab(rgb: [f64; 3]) -> Oklab {
    let l = 0.412_221_470_8 * rgb[0] + 0.536_332_536_3 * rgb[1] + 0.051_445_992_9 * rgb[2];
    let m = 0.211_903_498_2 * rgb[0] + 0.680_699_545_1 * rgb[1] + 0.107_396_956_6 * rgb[2];
    let s = 0.088_302_461_9 * rgb[0] + 0.281_718_837_6 * rgb[1] + 0.629_978_700_5 * rgb[2];

    let l_ = l.cbrt();
    let m_ = m.cbrt();
    let s_ = s.cbrt();

    Oklab {
        l: 0.210_454_255_3 * l_ + 0.793_617_785_0 * m_ - 0.004_072_046_8 * s_,
        a: 1.977_998_495_1 * l_ - 2.428_592_205_0 * m_ + 0.450_593_709_9 * s_,
        b: 0.025_904_037_1 * l_ + 0.782_771_766_2 * m_ - 0.808_675_766_0 * s_,
    }
}

pub fn linear_channel_to_srgb(c: f64) -> f64 {
    let clamped = c.clamp(0.0, 1.0);
    if clamped <= SRGB_LINEAR_THRESHOLD {
        12.92 * clamped
    } else {
        1.055 * clamped.powf(1.0 / 2.4) - 0.055
    }
}

pub fn srgb_channel_to_linear(channel: u8) -> f64 {
    let s = f64::from(channel) / 255.0;
    if s <= SRGB_GAMMA_THRESHOLD {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

fn in_unit_gamut(rgb: [f64; 3]) -> bool {
    rgb.iter().all(|&c| (0.0..=1.0).contains(&c))
}

fn linear_to_srgb_u8(rgb: [f64; 3]) -> Srgb {
    let to_u8 = |c: f64| (linear_channel_to_srgb(c) * 255.0).round().clamp(0.0, 255.0) as u8;
    Srgb::new(to_u8(rgb[0]), to_u8(rgb[1]), to_u8(rgb[2]))
}

fn delta_e_ok(a: Oklab, b: Oklab) -> f64 {
    let dl = a.l - b.l;
    let da = a.a - b.a;
    let db = a.b - b.b;
    (dl * dl + da * da + db * db).sqrt()
}

/// Returns true when the exact OKLCH coordinate maps directly inside `[0, 1]^3` linear sRGB.
pub fn is_in_srgb_gamut(color: Oklch) -> bool {
    in_unit_gamut(oklab_to_linear_srgb(color.to_oklab()))
}

/// Maps an OKLCH color into sRGB via CSS Color 4 constant-(L, H) chroma binary search.
pub fn oklch_to_srgb(color: Oklch) -> Srgb {
    let l = color.l.clamp(0.0, 1.0);
    if l <= 0.0 {
        return Srgb::new(0, 0, 0);
    }
    if l >= 1.0 {
        return Srgb::new(255, 255, 255);
    }
    let direct = oklab_to_linear_srgb(Oklch::new(l, color.c.max(0.0), color.h).to_oklab());
    if in_unit_gamut(direct) {
        return linear_to_srgb_u8(direct);
    }

    let mut lo = 0.0;
    let mut hi = color.c.max(0.0);
    let mut best = oklab_to_linear_srgb(Oklch::new(l, 0.0, color.h).to_oklab());

    for _ in 0..GAMUT_MAX_ITERS {
        if hi - lo <= GAMUT_CHROMA_EPS {
            break;
        }
        let mid = 0.5 * (lo + hi);
        let cand_lab = Oklch::new(l, mid, color.h).to_oklab();
        let cand_rgb = oklab_to_linear_srgb(cand_lab);
        if in_unit_gamut(cand_rgb) {
            best = cand_rgb;
            lo = mid;
        } else {
            let clipped = [
                cand_rgb[0].clamp(0.0, 1.0),
                cand_rgb[1].clamp(0.0, 1.0),
                cand_rgb[2].clamp(0.0, 1.0),
            ];
            if delta_e_ok(cand_lab, linear_srgb_to_oklab(clipped)) <= GAMUT_JND_OK {
                best = clipped;
                break;
            }
            hi = mid;
        }
    }
    linear_to_srgb_u8(best)
}

/// WCAG 2.1 relative luminance in `[0.0, 1.0]`.
pub fn wcag_relative_luminance(c: Srgb) -> f64 {
    0.2126 * srgb_channel_to_linear(c.r)
        + 0.7152 * srgb_channel_to_linear(c.g)
        + 0.0722 * srgb_channel_to_linear(c.b)
}

/// WCAG 2.1 contrast ratio in `[1.0, 21.0]`.
pub fn wcag_contrast_ratio(a: Srgb, b: Srgb) -> f64 {
    let la = wcag_relative_luminance(a);
    let lb = wcag_relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

fn apca_screen_luminance(c: Srgb) -> f64 {
    APCA_S_RCO * (f64::from(c.r) / 255.0).powf(APCA_MAIN_TRC)
        + APCA_S_GCO * (f64::from(c.g) / 255.0).powf(APCA_MAIN_TRC)
        + APCA_S_BCO * (f64::from(c.b) / 255.0).powf(APCA_MAIN_TRC)
}

fn apca_soft_clamp(y: f64) -> f64 {
    if y >= APCA_BLK_THRS {
        y
    } else {
        y + (APCA_BLK_THRS - y).powf(APCA_BLK_CLMP)
    }
}

/// Verbatim APCA `0.0.98G-4g` lightness contrast (`Lc`) with optional additive
/// optical see-through veil (`ambient_veil = tau * Y_env`).
/// Positive `Lc` = dark text on light bg; negative `Lc` = light text on dark bg.
pub fn apca_lc_with_veil(text: Srgb, bg: Srgb, ambient_veil: f64) -> f64 {
    let veil = ambient_veil.max(0.0);
    let y_txt = apca_soft_clamp(apca_screen_luminance(text) + veil);
    let y_bg = apca_soft_clamp(apca_screen_luminance(bg) + veil);
    if (y_bg - y_txt).abs() < APCA_DELTA_Y_MIN {
        return 0.0;
    }
    if y_bg > y_txt {
        let sapc = (y_bg.powf(APCA_NORM_BG) - y_txt.powf(APCA_NORM_TXT)) * APCA_SCALE_BOW;
        if sapc < APCA_LO_CLIP {
            0.0
        } else {
            (sapc - APCA_LO_BOW_OFFSET) * 100.0
        }
    } else {
        let sapc = (y_bg.powf(APCA_REV_BG) - y_txt.powf(APCA_REV_TXT)) * APCA_SCALE_WOB;
        if sapc > -APCA_LO_CLIP {
            0.0
        } else {
            (sapc + APCA_LO_WOB_OFFSET) * 100.0
        }
    }
}

/// Verbatim APCA `0.0.98G-4g` lightness contrast (`Lc`) with zero ambient veil.
pub fn apca_lc(text: Srgb, bg: Srgb) -> f64 {
    apca_lc_with_veil(text, bg, 0.0)
}

#[derive(Debug, Clone, Copy)]
pub struct PresetSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub base_mode: &'static str,
    pub bg: Oklch,
    pub shell: Oklch,
    pub card: Oklch,
    pub raised: Oklch,
    pub hover: Oklch,
    pub ink: Oklch,
    pub ink2: Oklch,
    pub ink3: Oklch,
    pub accent: Oklch,
    pub ok: Oklch,
    pub warn: Oklch,
    pub bad: Oklch,
    pub violet: Oklch,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct XrealHudProfile {
    pub ambient_veil: f64,
    pub min_lc_ost: f64,
    pub font_size_px: u8,
    pub font_weight: u16,
    pub border_width_px: u8,
    pub transparent_canvas_hex: &'static str,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProviderPaletteTokens {
    pub claude: String,
    pub codex: String,
    pub gemini: String,
    pub bonsai: String,
    pub ollama: String,
    pub local: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ResolvedThemeTokens {
    pub preset: &'static str,
    pub label: &'static str,
    pub base_mode: &'static str,
    pub bg: String,
    pub shell: String,
    pub card: String,
    pub raised: String,
    pub hover: String,
    pub ink: String,
    pub ink2: String,
    pub ink3: String,
    pub accent: String,
    pub ok: String,
    pub warn: String,
    pub bad: String,
    pub violet: String,
    pub providers: ProviderPaletteTokens,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xreal_hud: Option<XrealHudProfile>,
}

/// All 8 canonical OKLCH theme presets (100% in-sRGB-gamut, dual WCAG+APCA verified).
pub const PRESET_SPECS: [PresetSpec; 8] = [
    PresetSpec {
        id: "obsidian",
        label: "Obsidian",
        base_mode: "dark",
        bg: Oklch::new(0.145, 0.010, 260.0),
        shell: Oklch::new(0.170, 0.011, 260.0),
        card: Oklch::new(0.195, 0.012, 260.0),
        raised: Oklch::new(0.222, 0.013, 260.0),
        hover: Oklch::new(0.250, 0.014, 260.0),
        ink: Oklch::new(0.955, 0.008, 255.0),
        ink2: Oklch::new(0.855, 0.014, 255.0),
        ink3: Oklch::new(0.785, 0.014, 255.0),
        accent: Oklch::new(0.805, 0.105, 240.0),
        ok: Oklch::new(0.815, 0.135, 160.0),
        warn: Oklch::new(0.835, 0.135, 80.0),
        bad: Oklch::new(0.795, 0.105, 22.0),
        violet: Oklch::new(0.795, 0.100, 292.0),
    },
    PresetSpec {
        id: "alabaster",
        label: "Alabaster",
        base_mode: "light",
        bg: Oklch::new(0.955, 0.008, 95.0),
        shell: Oklch::new(0.974, 0.006, 95.0),
        card: Oklch::new(0.992, 0.004, 95.0),
        raised: Oklch::new(0.964, 0.007, 95.0),
        hover: Oklch::new(0.935, 0.010, 95.0),
        ink: Oklch::new(0.195, 0.018, 260.0),
        ink2: Oklch::new(0.390, 0.020, 260.0),
        ink3: Oklch::new(0.490, 0.018, 260.0),
        accent: Oklch::new(0.480, 0.165, 258.0),
        ok: Oklch::new(0.495, 0.105, 160.0),
        warn: Oklch::new(0.500, 0.095, 68.0),
        bad: Oklch::new(0.495, 0.175, 25.0),
        violet: Oklch::new(0.475, 0.150, 290.0),
    },
    PresetSpec {
        id: "midnight-neon",
        label: "Midnight Neon",
        base_mode: "dark",
        bg: Oklch::new(0.140, 0.032, 276.0),
        shell: Oklch::new(0.168, 0.036, 276.0),
        card: Oklch::new(0.195, 0.040, 276.0),
        raised: Oklch::new(0.222, 0.044, 276.0),
        hover: Oklch::new(0.250, 0.048, 276.0),
        ink: Oklch::new(0.960, 0.012, 262.0),
        ink2: Oklch::new(0.860, 0.028, 262.0),
        ink3: Oklch::new(0.790, 0.030, 262.0),
        accent: Oklch::new(0.820, 0.115, 222.0),
        ok: Oklch::new(0.835, 0.145, 164.0),
        warn: Oklch::new(0.855, 0.140, 84.0),
        bad: Oklch::new(0.795, 0.115, 14.0),
        violet: Oklch::new(0.800, 0.100, 304.0),
    },
    PresetSpec {
        id: "forest-calm",
        label: "Forest Calm",
        base_mode: "dark",
        bg: Oklch::new(0.155, 0.020, 162.0),
        shell: Oklch::new(0.180, 0.022, 162.0),
        card: Oklch::new(0.205, 0.024, 162.0),
        raised: Oklch::new(0.230, 0.026, 162.0),
        hover: Oklch::new(0.255, 0.028, 162.0),
        ink: Oklch::new(0.958, 0.010, 160.0),
        ink2: Oklch::new(0.860, 0.022, 160.0),
        ink3: Oklch::new(0.792, 0.024, 160.0),
        accent: Oklch::new(0.825, 0.135, 152.0),
        ok: Oklch::new(0.830, 0.135, 162.0),
        warn: Oklch::new(0.845, 0.130, 88.0),
        bad: Oklch::new(0.800, 0.105, 24.0),
        violet: Oklch::new(0.820, 0.095, 188.0),
    },
    PresetSpec {
        id: "amber-terminal",
        label: "Amber Terminal",
        base_mode: "dark",
        bg: Oklch::new(0.148, 0.018, 66.0),
        shell: Oklch::new(0.175, 0.022, 66.0),
        card: Oklch::new(0.200, 0.026, 66.0),
        raised: Oklch::new(0.228, 0.030, 66.0),
        hover: Oklch::new(0.255, 0.034, 66.0),
        ink: Oklch::new(0.962, 0.022, 84.0),
        ink2: Oklch::new(0.862, 0.048, 78.0),
        ink3: Oklch::new(0.795, 0.050, 76.0),
        accent: Oklch::new(0.825, 0.145, 76.0),
        ok: Oklch::new(0.835, 0.140, 134.0),
        warn: Oklch::new(0.830, 0.105, 58.0),
        bad: Oklch::new(0.800, 0.105, 24.0),
        violet: Oklch::new(0.845, 0.125, 92.0),
    },
    PresetSpec {
        id: "sakura-anime",
        label: "Sakura Studio",
        base_mode: "dark",
        bg: Oklch::new(0.160, 0.026, 332.0),
        shell: Oklch::new(0.185, 0.028, 332.0),
        card: Oklch::new(0.210, 0.032, 332.0),
        raised: Oklch::new(0.235, 0.035, 332.0),
        hover: Oklch::new(0.260, 0.038, 332.0),
        ink: Oklch::new(0.964, 0.012, 344.0),
        ink2: Oklch::new(0.865, 0.034, 340.0),
        ink3: Oklch::new(0.798, 0.038, 338.0),
        accent: Oklch::new(0.810, 0.115, 352.0),
        ok: Oklch::new(0.845, 0.115, 178.0),
        warn: Oklch::new(0.865, 0.125, 88.0),
        bad: Oklch::new(0.800, 0.110, 18.0),
        violet: Oklch::new(0.825, 0.090, 304.0),
    },
    PresetSpec {
        id: "high-contrast",
        label: "High Contrast",
        base_mode: "high-contrast",
        bg: Oklch::new(0.000, 0.000, 0.0),
        shell: Oklch::new(0.100, 0.006, 260.0),
        card: Oklch::new(0.140, 0.008, 260.0),
        raised: Oklch::new(0.180, 0.010, 260.0),
        hover: Oklch::new(0.220, 0.012, 260.0),
        ink: Oklch::new(1.000, 0.000, 0.0),
        ink2: Oklch::new(0.925, 0.010, 255.0),
        ink3: Oklch::new(0.865, 0.012, 255.0),
        accent: Oklch::new(0.865, 0.085, 225.0),
        ok: Oklch::new(0.880, 0.155, 158.0),
        warn: Oklch::new(0.890, 0.125, 88.0),
        bad: Oklch::new(0.825, 0.090, 20.0),
        violet: Oklch::new(0.845, 0.080, 292.0),
    },
    PresetSpec {
        id: "xreal-hud",
        label: "XREAL HUD",
        base_mode: "high-contrast",
        bg: Oklch::new(0.000, 0.000, 0.0),
        shell: Oklch::new(0.080, 0.005, 260.0),
        card: Oklch::new(0.110, 0.006, 260.0),
        raised: Oklch::new(0.140, 0.007, 260.0),
        hover: Oklch::new(0.170, 0.008, 260.0),
        ink: Oklch::new(0.985, 0.005, 210.0),
        ink2: Oklch::new(0.915, 0.012, 210.0),
        ink3: Oklch::new(0.855, 0.014, 210.0),
        accent: Oklch::new(0.885, 0.130, 192.0),
        ok: Oklch::new(0.885, 0.155, 155.0),
        warn: Oklch::new(0.900, 0.135, 92.0),
        bad: Oklch::new(0.845, 0.080, 24.0),
        violet: Oklch::new(0.855, 0.075, 295.0),
    },
];

fn provider_palette(is_light: bool) -> ProviderPaletteTokens {
    let hex = |l, c, h| oklch_to_srgb(Oklch::new(l, c, h)).to_hex();
    if is_light {
        ProviderPaletteTokens {
            claude: hex(0.50, 0.130, 42.0),
            codex: hex(0.50, 0.120, 290.0),
            gemini: hex(0.50, 0.115, 238.0),
            bonsai: hex(0.50, 0.115, 158.0),
            ollama: hex(0.50, 0.130, 350.0),
            local: hex(0.50, 0.030, 250.0),
        }
    } else {
        ProviderPaletteTokens {
            claude: hex(0.78, 0.130, 42.0),
            codex: hex(0.78, 0.120, 290.0),
            gemini: hex(0.78, 0.115, 238.0),
            bonsai: hex(0.78, 0.130, 158.0),
            ollama: hex(0.78, 0.130, 350.0),
            local: hex(0.78, 0.030, 250.0),
        }
    }
}

pub fn preset_spec(id: &str) -> Option<&'static PresetSpec> {
    PRESET_SPECS.iter().find(|spec| spec.id == id)
}

/// Compiles a canonical preset into resolved sRGB hex tokens.
/// Unknown preset names fall back to `"obsidian"`.
pub fn resolve_preset_tokens(id: &str) -> ResolvedThemeTokens {
    let spec = preset_spec(id).unwrap_or(&PRESET_SPECS[0]);
    let hex = |c: Oklch| oklch_to_srgb(c).to_hex();
    let xreal_hud = if spec.id == "xreal-hud" {
        Some(XrealHudProfile {
            ambient_veil: XREAL_AMBIENT_VEIL,
            min_lc_ost: XREAL_MIN_LC_OST,
            font_size_px: XREAL_FONT_SIZE_PX,
            font_weight: XREAL_FONT_WEIGHT,
            border_width_px: XREAL_BORDER_WIDTH_PX,
            transparent_canvas_hex: "#000000",
        })
    } else {
        None
    };

    ResolvedThemeTokens {
        preset: spec.id,
        label: spec.label,
        base_mode: spec.base_mode,
        bg: hex(spec.bg),
        shell: hex(spec.shell),
        card: hex(spec.card),
        raised: hex(spec.raised),
        hover: hex(spec.hover),
        ink: hex(spec.ink),
        ink2: hex(spec.ink2),
        ink3: hex(spec.ink3),
        accent: hex(spec.accent),
        ok: hex(spec.ok),
        warn: hex(spec.warn),
        bad: hex(spec.bad),
        violet: hex(spec.violet),
        providers: provider_palette(spec.base_mode == "light"),
        xreal_hud,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_eight_presets_are_in_srgb_gamut_and_pass_wcag_and_apca_dual_gate() {
        assert_eq!(PRESET_SPECS.len(), 8);
        for spec in &PRESET_SPECS {
            let all_colors = [
                ("bg", spec.bg),
                ("shell", spec.shell),
                ("card", spec.card),
                ("raised", spec.raised),
                ("hover", spec.hover),
                ("ink", spec.ink),
                ("ink2", spec.ink2),
                ("ink3", spec.ink3),
                ("accent", spec.accent),
                ("ok", spec.ok),
                ("warn", spec.warn),
                ("bad", spec.bad),
                ("violet", spec.violet),
            ];
            for (name, color) in all_colors {
                assert!(
                    is_in_srgb_gamut(color),
                    "preset {} token {} ({}) is out of sRGB gamut",
                    spec.id,
                    name,
                    color.css_string()
                );
            }

            let surfaces = [
                ("bg", oklch_to_srgb(spec.bg)),
                ("shell", oklch_to_srgb(spec.shell)),
                ("card", oklch_to_srgb(spec.card)),
                ("raised", oklch_to_srgb(spec.raised)),
                ("hover", oklch_to_srgb(spec.hover)),
            ];
            let foregrounds = [
                ("ink", oklch_to_srgb(spec.ink), 90.0),
                ("ink2", oklch_to_srgb(spec.ink2), 75.0),
                ("ink3", oklch_to_srgb(spec.ink3), 60.0),
                ("accent", oklch_to_srgb(spec.accent), 60.0),
                ("ok", oklch_to_srgb(spec.ok), 60.0),
                ("warn", oklch_to_srgb(spec.warn), 60.0),
                ("bad", oklch_to_srgb(spec.bad), 60.0),
            ];

            for (surf_name, surf) in surfaces {
                for (fg_name, fg, min_lc) in foregrounds {
                    let wcag = wcag_contrast_ratio(fg, surf);
                    let lc = apca_lc(fg, surf).abs();
                    assert!(
                        wcag >= 4.5,
                        "{}: {} ({}) on {} ({}) failed WCAG 2.1: {:.2} < 4.5",
                        spec.id,
                        fg_name,
                        fg.to_hex(),
                        surf_name,
                        surf.to_hex(),
                        wcag
                    );
                    assert!(
                        lc >= min_lc,
                        "{}: {} ({}) on {} ({}) failed APCA Lc: {:.1} < {:.1}",
                        spec.id,
                        fg_name,
                        fg.to_hex(),
                        surf_name,
                        surf.to_hex(),
                        lc,
                        min_lc
                    );
                }
            }
        }
    }

    #[test]
    fn xreal_hud_retains_lc_ost_at_least_60_under_ambient_veil() {
        let spec = preset_spec("xreal-hud").expect("xreal-hud preset");
        let canvas = oklch_to_srgb(spec.bg);
        let card = oklch_to_srgb(spec.card);
        assert_eq!(canvas.to_hex(), "#000000");

        for (name, color) in [
            ("ink", spec.ink),
            ("ink2", spec.ink2),
            ("ink3", spec.ink3),
            ("accent", spec.accent),
            ("ok", spec.ok),
            ("warn", spec.warn),
            ("bad", spec.bad),
            ("violet", spec.violet),
        ] {
            let fg = oklch_to_srgb(color);
            for (surf_name, surf) in [("bg", canvas), ("card", card)] {
                let lc_ost = apca_lc_with_veil(fg, surf, XREAL_AMBIENT_VEIL).abs();
                assert!(
                    lc_ost >= XREAL_MIN_LC_OST,
                    "xreal-hud {} ({}) on {} ({}) under veil {} scored Lc_OST={:.1} < {}",
                    name,
                    fg.to_hex(),
                    surf_name,
                    surf.to_hex(),
                    XREAL_AMBIENT_VEIL,
                    lc_ost,
                    XREAL_MIN_LC_OST
                );
            }
        }
    }

    #[test]
    fn chroma_gamut_mapping_brings_out_of_gamut_oklch_into_valid_srgb() {
        let ultra_cyan = Oklch::new(0.85, 0.40, 195.0);
        assert!(!is_in_srgb_gamut(ultra_cyan));
        let mapped = oklch_to_srgb(ultra_cyan);
        let mapped_lab = linear_srgb_to_oklab([
            srgb_channel_to_linear(mapped.r),
            srgb_channel_to_linear(mapped.g),
            srgb_channel_to_linear(mapped.b),
        ]);
        assert!((mapped_lab.l - ultra_cyan.l).abs() < 0.04);
    }

    #[test]
    fn canonical_obsidian_and_xreal_hexes_match_expected_resolved_values() {
        let obsidian = resolve_preset_tokens("obsidian");
        assert_eq!(obsidian.bg, "#080A0E");
        assert_eq!(obsidian.card, "#12151A");
        assert_eq!(obsidian.hover, "#1E2228");
        assert_eq!(obsidian.ink, "#EDF0F6");
        assert_eq!(obsidian.ink2, "#C9D0D9");
        assert_eq!(obsidian.ink3, "#B3BAC2");
        assert_eq!(obsidian.accent, "#7DC9FC");
        assert_eq!(obsidian.ok, "#68DDA4");
        assert_eq!(obsidian.warn, "#F7BE58");
        assert_eq!(obsidian.bad, "#F9A19E");
        assert!(obsidian.xreal_hud.is_none());

        let xreal = resolve_preset_tokens("xreal-hud");
        assert_eq!(xreal.bg, "#000000");
        assert_eq!(xreal.card, "#040406");
        assert_eq!(xreal.ink, "#F6FBFC");
        assert_eq!(xreal.accent, "#57F4EF");
        assert_eq!(xreal.ok, "#7AF7AB");
        assert_eq!(xreal.warn, "#FEDB6D");
        assert_eq!(xreal.bad, "#FCB8B3");
        let hud = xreal.xreal_hud.expect("xreal_hud metadata");
        assert_eq!(hud.font_size_px, 13);
        assert_eq!(hud.font_weight, 600);
        assert_eq!(hud.border_width_px, 2);
    }

    #[test]
    fn ui_theme_api_supports_xreal_hud_preset_and_serves_resolved_tokens() {
        let tmp = crate::storage::tests::temp_root("ui-theme-xreal-hud");
        let resp = crate::ui_theme::respond_ui_theme_patch(
            &tmp,
            br#"{"theme_preset":"xreal-hud"}"#,
        );
        assert_eq!(resp.status, 200);
        let body: serde_json::Value = serde_json::from_slice(&resp.body).expect("json");
        assert_eq!(body["theme_preset"], "xreal-hud");
        assert_eq!(body["supported_theme_presets"].as_array().unwrap().len(), 8);
        assert_eq!(body["tokens"]["preset"], "xreal-hud");
        assert_eq!(body["tokens"]["bg"], "#000000");
        assert_eq!(body["tokens"]["ink"], "#F6FBFC");
        assert_eq!(body["tokens"]["accent"], "#57F4EF");
        assert_eq!(body["tokens"]["xreal_hud"]["font_size_px"], 13);
        assert_eq!(body["tokens"]["xreal_hud"]["font_weight"], 600);
        assert_eq!(body["tokens"]["xreal_hud"]["border_width_px"], 2);
    }
}
