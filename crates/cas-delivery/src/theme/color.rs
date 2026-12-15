//! sRGB hex, OKLCH and WCAG contrast. Luminance, ratio and wash mixing match
//! `hub-web/scripts/generate-tokens.mjs` exactly, so both readers of the
//! `$contrast` block agree on every pair.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Hex(pub [u8; 3]);

impl Hex {
    pub(super) fn parse(value: &str) -> Option<Hex> {
        let digits = value.strip_prefix('#')?;
        if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let channel = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).ok();
        Some(Hex([channel(0)?, channel(2)?, channel(4)?]))
    }

    /// WCAG 2 relative luminance.
    pub(super) fn luminance(self) -> f64 {
        let [r, g, b] = self.0.map(|channel| to_linear(f64::from(channel) / 255.0));
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    /// `percent`% of `self` over `base`, per channel, rounded half up.
    pub(super) fn mix(self, base: Hex, percent: u32) -> Hex {
        let mut out = [0u8; 3];
        for (index, slot) in out.iter_mut().enumerate() {
            let top = u32::from(self.0[index]);
            let under = u32::from(base.0[index]);
            *slot = ((top * percent + under * (100 - percent) + 50) / 100) as u8;
        }
        Hex(out)
    }

    pub(super) fn oklch(self) -> Oklch {
        let [r, g, b] = self.0.map(|channel| to_linear(f64::from(channel) / 255.0));
        let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
        let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
        let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
        let lightness = 0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s;
        let a = 1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s;
        let bb = 0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s;
        Oklch {
            l: lightness,
            c: a.hypot(bb),
            h: bb.atan2(a).to_degrees().rem_euclid(360.0),
        }
    }
}

impl std::fmt::Display for Hex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "#{:02X}{:02X}{:02X}", self.0[0], self.0[1], self.0[2])
    }
}

/// WCAG contrast ratio between two relative luminances.
pub(super) fn ratio(a: f64, b: f64) -> f64 {
    let (hi, lo) = if a >= b { (a, b) } else { (b, a) };
    (hi + 0.05) / (lo + 0.05)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Oklch {
    pub l: f64,
    pub c: f64,
    /// Degrees, 0..360.
    pub h: f64,
}

impl Oklch {
    /// The nearest sRGB colour with this lightness and hue: chroma is lowered
    /// only as far as the gamut needs.
    pub(super) fn to_hex(self) -> Hex {
        let l = self.l.clamp(0.0, 1.0);
        let in_gamut = |c: f64| linear_rgb(l, c, self.h).iter().all(|v| (-1e-9..=1.0 + 1e-9).contains(v));
        let mut c = self.c.max(0.0);
        if !in_gamut(c) {
            let (mut lo, mut hi) = (0.0, c);
            for _ in 0..32 {
                let mid = (lo + hi) / 2.0;
                if in_gamut(mid) { lo = mid } else { hi = mid }
            }
            c = lo;
        }
        Hex(linear_rgb(l, c, self.h).map(|v| (from_linear(v.clamp(0.0, 1.0)) * 255.0).round() as u8))
    }
}

fn linear_rgb(l: f64, c: f64, h: f64) -> [f64; 3] {
    let (a, b) = (c * h.to_radians().cos(), c * h.to_radians().sin());
    let l_ = (l + 0.3963377774 * a + 0.2158037573 * b).powi(3);
    let m_ = (l - 0.1055613458 * a - 0.0638541728 * b).powi(3);
    let s_ = (l - 0.0894841775 * a - 1.2914855480 * b).powi(3);
    [
        4.0767416621 * l_ - 3.3077115913 * m_ + 0.2309699292 * s_,
        -1.2684380046 * l_ + 2.6097574011 * m_ - 0.3413193965 * s_,
        -0.0041960863 * l_ - 0.7034186147 * m_ + 1.7076147010 * s_,
    ]
}

fn to_linear(c: f64) -> f64 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

fn from_linear(c: f64) -> f64 {
    if c <= 0.0031308 { 12.92 * c } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }
}
