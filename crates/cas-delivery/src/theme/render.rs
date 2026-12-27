use std::collections::BTreeMap;
use std::io::Cursor;

use super::color::{Hex, ratio};

const GLYPH_DIFFERENCE: u8 = 12;
const FEWEST_GLYPH_PIXELS: usize = 3;
const PERCENTILE: f64 = 0.1;
const ALLOWANCE: f64 = 0.9;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Line {
    pub node: u32,
    pub label: String,
    pub floor: f64,
    pub ratio: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Unreadable {
    pub label: String,
    pub ratio: f64,
    pub floor: f64,
}

pub(super) fn probes(dom: &str) -> Option<&str> {
    let value = dom.split_once("data-theme-probes=\"")?.1;
    Some(&value[..value.find('"')?])
}

struct Image {
    width: usize,
    height: usize,
    samples: usize,
    line: usize,
    pixels: Vec<u8>,
}

impl Image {
    fn decode(bytes: &[u8]) -> Result<Image, String> {
        let mut decoder = png::Decoder::new(Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder.read_info().map_err(|error| error.to_string())?;
        let size = reader.output_buffer_size().ok_or("the capture is too large to decode")?;
        let mut pixels = vec![0; size];
        let frame = reader.next_frame(&mut pixels).map_err(|error| error.to_string())?;
        Ok(Image { width: frame.width as usize, height: frame.height as usize, samples: frame.color_type.samples(), line: frame.line_size, pixels })
    }

    fn pixel(&self, x: usize, y: usize) -> [u8; 3] {
        let at = y * self.line + x * self.samples;
        if self.samples >= 3 { [self.pixels[at], self.pixels[at + 1], self.pixels[at + 2]] } else { [self.pixels[at]; 3] }
    }

    /// The page is opaque, so a see-through pixel is one the browser never painted.
    fn painted(&self, x: usize, y: usize) -> bool {
        self.samples % 2 == 1 || self.pixels[y * self.line + (x + 1) * self.samples - 1] == u8::MAX
    }
}

pub(super) fn measure(ink: &[u8], ground: &[u8], probes: &str) -> Result<Vec<Line>, String> {
    let (ink, ground) = (Image::decode(ink)?, Image::decode(ground)?);
    let mut fields = probes.split('|');
    let viewport: Vec<usize> = fields.next().unwrap_or_default().split(' ').filter_map(|side| side.parse().ok()).collect();
    for image in [&ink, &ground] {
        if viewport != [image.width, image.height] {
            return Err(format!("a capture is {}x{} but the page laid out at {viewport:?}", image.width, image.height));
        }
    }
    fields
        .map(|probe| -> Result<Line, String> {
            let mut parts = probe.splitn(7, ' ');
            let mut number = || parts.next().and_then(|part| part.parse::<f64>().ok()).ok_or_else(|| format!("unreadable probe `{probe}`"));
            let (left, top, width, height, floor, node) = (number()?, number()?, number()?, number()?, number()?, number()?);
            let label = parts.next().unwrap_or_default().to_owned();
            let (left, top) = (left as usize, top as usize);
            let (right, bottom) = ((left + width as usize).min(ink.width), (top + height as usize).min(ink.height));
            let mut glyphs: Vec<(f64, f64)> = Vec::new();
            for y in top..bottom {
                for x in left..right {
                    if !ink.painted(x, y) || !ground.painted(x, y) {
                        return Err(format!("the browser left `{label}` unpainted"));
                    }
                    let (seen, hidden) = (ink.pixel(x, y), ground.pixel(x, y));
                    if (0..3).any(|channel| seen[channel].abs_diff(hidden[channel]) > GLYPH_DIFFERENCE) {
                        glyphs.push((Hex(seen).luminance(), Hex(hidden).luminance()));
                    }
                }
            }
            Ok(Line { node: node as u32, label, floor, ratio: line_ratio(&glyphs) })
        })
        .collect()
}

fn line_ratio(glyphs: &[(f64, f64)]) -> f64 {
    if glyphs.len() < FEWEST_GLYPH_PIXELS {
        return 1.0;
    }
    let ink = glyphs.iter().max_by(|a, b| ratio(a.0, a.1).total_cmp(&ratio(b.0, b.1))).expect("checked above").0;
    let mut ratios: Vec<f64> = glyphs.iter().map(|glyph| ratio(ink, glyph.1)).collect();
    ratios.sort_by(f64::total_cmp);
    let rank = PERCENTILE * (ratios.len() - 1) as f64;
    let (below, above) = (ratios[rank.floor() as usize], ratios[rank.ceil() as usize]);
    below + (above - below) * rank.fract()
}

pub(super) fn unreadable(themed: &[Line], plain: &[Line]) -> Vec<Unreadable> {
    let mut baseline: BTreeMap<u32, f64> = BTreeMap::new();
    for line in plain {
        baseline.entry(line.node).and_modify(|lowest| *lowest = lowest.min(line.ratio)).or_insert(line.ratio);
    }
    let mut worst: BTreeMap<u32, Unreadable> = BTreeMap::new();
    for line in themed {
        let floor = baseline.get(&line.node).map_or(line.floor, |lowest| lowest.min(line.floor));
        if line.ratio < ALLOWANCE * floor && worst.get(&line.node).is_none_or(|kept| line.ratio < kept.ratio) {
            worst.insert(line.node, Unreadable { label: line.label.clone(), ratio: line.ratio, floor });
        }
    }
    let mut worst: Vec<Unreadable> = worst.into_values().collect();
    worst.sort_by(|a, b| a.ratio.total_cmp(&b.ratio));
    worst
}
