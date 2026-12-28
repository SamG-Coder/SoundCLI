//! Drawing surface for review sheets: pictures with one shared time
//! axis. Text keeps text colours, a curve is named at its end, and colour
//! scales have one meaning on every sheet.
use anyhow::{Context, Result};
use fontdue::{Font, FontSettings};
use image::{Rgb, RgbImage};
use std::{path::Path, sync::LazyLock};

/// Fira Sans, under the SIL Open Font License, so that sheets look the same on
/// every computer.
static FONTS: LazyLock<[Font; 2]> = LazyLock::new(|| {
    [&include_bytes!("../../assets/FiraSans-Regular.ttf")[..], &include_bytes!("../../assets/FiraSans-Bold.ttf")[..]]
        .map(|b| Font::from_bytes(b, FontSettings::default()).expect("The bundled font is whole"))
});

pub type Color = [u8; 3];
pub const BG: Color = [13, 19, 27];
pub const PANEL: Color = [22, 31, 43];
pub const EDGE: Color = [52, 67, 84];
pub const GRID: Color = [39, 53, 69];
pub const INK: Color = [241, 245, 250];
pub const LABEL: Color = [179, 194, 210];
pub const DIM: Color = [143, 163, 184];
/// Identity colours in fixed order, checked for colour-blind readers on the
/// panel colour. More than six series are folded or drawn in separate lanes.
pub const SERIES: [Color; 6] = [[51, 140, 237], [231, 102, 36], [0, 168, 136], [210, 142, 5], [226, 77, 139], [10, 172, 35]];
pub const GOOD: Color = [10, 172, 35];
pub const WARNING: Color = [251, 179, 21];
pub const SERIOUS: Color = [241, 138, 89];
pub const CRITICAL: Color = [220, 60, 61];
const RAMP: [Color; 9] = [PANEL, [14, 61, 126], [23, 87, 172], [35, 112, 205], [51, 140, 237], [106, 171, 241], [157, 200, 247], [204, 227, 253], [240, 247, 255]];
const POLES: [Color; 3] = [[51, 140, 237], [56, 56, 56], [235, 98, 99]];

pub fn blend(a: Color, b: Color, t: f32) -> Color {
    std::array::from_fn(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t.clamp(0., 1.)).round() as u8)
}
/// Magnitude from nothing (the panel itself) to the most.
pub fn sequential(t: f32) -> Color {
    if !t.is_finite() {
        return PANEL;
    }
    let x = t.clamp(0., 1.) * (RAMP.len() - 1) as f32;
    let i = (x as usize).min(RAMP.len() - 2);
    blend(RAMP[i], RAMP[i + 1], x - i as f32)
}
/// Less than usual in blue, more than usual in red, neutral grey between.
pub fn diverging(t: f32) -> Color {
    if !t.is_finite() {
        return PANEL;
    }
    if t < 0. { blend(POLES[1], POLES[0], -t) } else { blend(POLES[1], POLES[2], t) }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Align {
    Left,
    Middle,
    Right,
}
pub struct Canvas {
    pub img: RgbImage,
}
impl Canvas {
    pub fn new(w: u32, h: u32) -> Result<Self> {
        Ok(Self { img: RgbImage::from_pixel(w, h, Rgb(BG)) })
    }
    /// Add empty space at the bottom.
    pub fn grow(&mut self, by: i32) {
        let (w, h) = self.img.dimensions();
        let mut img = RgbImage::from_pixel(w, h + by.max(0) as u32, Rgb(BG));
        image::imageops::replace(&mut img, &self.img, 0, 0);
        self.img = img;
    }
    pub fn size(&self) -> (i32, i32) {
        (self.img.width() as i32, self.img.height() as i32)
    }
    fn px(&mut self, x: i32, y: i32, c: Color, alpha: f32) {
        if x >= 0
            && y >= 0
            && let Some(p) = self.img.get_pixel_mut_checked(x as u32, y as u32)
        {
            p.0 = blend(p.0, c, alpha);
        }
    }
    pub fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: Color) {
        self.shade(x, y, w, h, c, 1.);
    }
    pub fn shade(&mut self, x: i32, y: i32, w: i32, h: i32, c: Color, alpha: f32) {
        let (width, height) = self.size();
        for j in y.max(0)..(y + h).min(height) {
            for i in x.max(0)..(x + w).min(width) {
                self.px(i, j, c, alpha);
            }
        }
    }
    /// A box with round corners and smooth edges.
    pub fn round(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, c: Color) {
        let r = radius.min(w / 2.).min(h / 2.);
        for j in y.floor() as i32..(y + h).ceil() as i32 {
            for i in x.floor() as i32..(x + w).ceil() as i32 {
                // Distance of the pixel's middle from the edge, inwards.
                let (u, v) = (i as f32 + 0.5 - x, j as f32 + 0.5 - y);
                let (a, b) = ((r - u.min(w - u)).max(0.), (r - v.min(h - v)).max(0.));
                let inside = if a > 0. && b > 0. { r - (a * a + b * b).sqrt() } else { u.min(w - u).min(v).min(h - v) };
                let alpha = (inside + 0.5).clamp(0., 1.);
                if alpha > 0. {
                    self.px(i, j, c, alpha);
                }
            }
        }
    }
    pub fn line(&mut self, p: (f32, f32), q: (f32, f32), c: Color, thickness: f32) {
        let (dx, dy) = (q.0 - p.0, q.1 - p.1);
        let d = (dx * dx + dy * dy).max(1e-7);
        let r = thickness * 0.5 + 0.5;
        for y in (p.1.min(q.1) - r).floor() as i32..=(p.1.max(q.1) + r).ceil() as i32 {
            for x in (p.0.min(q.0) - r).floor() as i32..=(p.0.max(q.0) + r).ceil() as i32 {
                let (u, v) = (x as f32 - p.0, y as f32 - p.1);
                let t = ((u * dx + v * dy) / d).clamp(0., 1.);
                let a = (r - ((u - dx * t).powi(2) + (v - dy * t).powi(2)).sqrt()).clamp(0., 1.);
                if a > 0. {
                    self.px(x, y, c, a);
                }
            }
        }
    }
    /// Dashed straight line for limits and references.
    pub fn dashes(&mut self, p: (f32, f32), q: (f32, f32), c: Color, thickness: f32) {
        let long = ((q.0 - p.0).powi(2) + (q.1 - p.1).powi(2)).sqrt();
        let at = |s: f32| (p.0 + (q.0 - p.0) * s / long, p.1 + (q.1 - p.1) * s / long);
        let mut s = 0.;
        while s < long {
            self.line(at(s), at((s + 6.).min(long)), c, thickness);
            s += 11.;
        }
    }
    /// Connected points. A missing value breaks the line.
    pub fn path(&mut self, points: &[(f32, f32)], c: Color, thickness: f32) {
        let real = |p: &(f32, f32)| p.0.is_finite() && p.1.is_finite();
        for (i, p) in points.iter().enumerate().filter(|(_, p)| real(p)) {
            match points.get(i + 1).filter(|q| real(q)) {
                Some(q) => self.line(*p, *q, c, thickness),
                None if i == 0 || !real(&points[i - 1]) => self.line(*p, *p, c, thickness),
                None => {}
            }
        }
    }
    /// A marker with a ring of the surface around it, so overlaps stay visible.
    pub fn dot(&mut self, x: f32, y: f32, c: Color, size: f32) {
        self.line((x, y), (x, y), PANEL, size + 3.);
        self.line((x, y), (x, y), c, size);
    }
    pub fn width(&self, s: &str, size: f32, bold: bool) -> f32 {
        s.chars().map(|ch| FONTS[bold as usize].metrics(ch, size).advance_width).sum()
    }
    pub fn text(&mut self, x: i32, y: i32, s: &str, size: f32, bold: bool, c: Color, align: Align) {
        let mut pos = x as f32
            - match align {
                Align::Left => 0.,
                Align::Middle => self.width(s, size, bold) * 0.5,
                Align::Right => self.width(s, size, bold),
            };
        for ch in s.chars() {
            let (m, alpha) = FONTS[bold as usize].rasterize(ch, size);
            let left = pos.round() as i32 + m.xmin;
            let top = y - m.height as i32 - m.ymin;
            for (i, v) in alpha.iter().enumerate().filter(|(_, v)| **v > 0) {
                self.px(left + (i % m.width) as i32, top + (i / m.width) as i32, c, *v as f32 / 255.);
            }
            pos += m.advance_width;
        }
    }
    /// Shorten a label that does not fit.
    pub fn fit(&self, s: &str, size: f32, bold: bool, most: f32) -> String {
        if self.width(s, size, bold) <= most {
            return s.into();
        }
        let mut t = s.to_string();
        while !t.is_empty() && self.width(&t, size, bold) + self.width("…", size, bold) > most {
            t.pop();
        }
        t.trim_end().to_string() + "…"
    }
    pub fn wrap(&self, s: &str, size: f32, most: f32) -> Vec<String> {
        let mut out = vec![String::new()];
        for word in s.split_whitespace() {
            let line = out.last_mut().unwrap();
            let longer = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            if self.width(&longer, size, false) <= most || line.is_empty() {
                *line = longer;
            } else {
                out.push(word.into());
            }
        }
        out
    }
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        self.img.save(path).with_context(|| format!("Save {}", path.display()))
    }
}

/// Round steps for an axis, about `count` of them.
pub fn ticks(lo: f64, hi: f64, count: usize) -> Vec<f64> {
    let raw = (hi - lo) / count.max(1) as f64;
    if !(raw.is_finite() && raw > 0.) {
        return vec![lo];
    }
    let base = 10f64.powf(raw.log10().floor());
    let step = [1., 2., 2.5, 5., 10.].into_iter().map(|k| k * base).find(|s| *s >= raw * 0.999).unwrap_or(10. * base);
    let first = (lo / step - 1e-9).ceil() as i64;
    (first..).map(|k| k as f64 * step).take_while(|v| *v <= hi + step * 1e-6).collect()
}
/// Time labels fall on whole seconds, tens or minutes.
pub fn time_ticks(from: f64, to: f64, count: usize) -> Vec<(f64, String)> {
    let long = to - from;
    let step = [0.001, 0.002, 0.005, 0.01, 0.02, 0.05, 0.1, 0.2, 0.5, 1., 2., 5., 10., 15., 30., 60., 120., 300., 600., 1200., 1800., 3600.]
        .into_iter()
        .find(|s| long / s <= count as f64)
        .unwrap_or(7200.);
    let digits = if step >= 1. {
        0
    } else if step >= 0.1 {
        1
    } else if step >= 0.01 {
        2
    } else {
        3
    };
    let first = (from / step - 1e-6).ceil() as i64;
    (first..)
        .map(|k| k as f64 * step)
        .take_while(|t| *t <= to + step * 1e-6)
        .map(|t| {
            let t = t.max(0.);
            let m = (t / 60. + 1e-9).floor();
            let s = t - m * 60.;
            (t, if digits == 0 { format!("{m:.0}:{s:02.0}") } else { format!("{m:.0}:{s:0w$.digits$}", w = digits + 3) })
        })
        .collect()
}

/// One lane of a sheet: a box whose width is time and whose height is a value.
#[derive(Clone, Copy)]
pub struct Plot {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub from: f64,
    pub to: f64,
    pub lo: f64,
    pub hi: f64,
}
impl Plot {
    pub fn px(&self, t: f64) -> f32 {
        self.x as f32 + ((t - self.from) / (self.to - self.from)) as f32 * self.w as f32
    }
    pub fn py(&self, v: f64) -> f32 {
        let t = ((v - self.lo) / (self.hi - self.lo)).clamp(0., 1.);
        if v.is_finite() { self.y as f32 + self.h as f32 - 1. - t as f32 * (self.h - 2) as f32 } else { f32::NAN }
    }
    /// Time at the left edge of a pixel column.
    pub fn time(&self, column: i32) -> f64 {
        self.from + (self.to - self.from) * column as f64 / self.w as f64
    }
}
pub const LEFT: i32 = 308;
pub const RIGHT: i32 = 172;
/// Width of the lane titles. Scales and row names stand right of them.
const TITLE: f32 = 142.;
pub const GAP: i32 = 16;
pub const HEAD: i32 = 96;
/// Lanes under each other on one time axis.
pub struct Sheet {
    pub c: Canvas,
    pub from: f64,
    pub to: f64,
    y: i32,
    lanes: Vec<Plot>,
    marks: Vec<(f64, String)>,
    /// Numbered lines under the time axis.
    pub list: Vec<(usize, String)>,
    /// Heights in the right margin that already carry a label.
    taken: Vec<i32>,
}
impl Sheet {
    /// `height` is the sum of all lane heights plus the gaps between them.
    pub fn new(w: u32, lanes: &[i32], title: &str, about: &str, from: f64, to: f64) -> Result<Self> {
        let height = HEAD + lanes.iter().map(|h| h + GAP).sum::<i32>() + 46;
        let mut c = Canvas::new(w, height as u32)?;
        let t = c.fit(title, 30., true, w as f32 - 80.);
        c.text(40, 44, &t, 30., true, INK, Align::Left);
        let t = c.fit(about, 17., false, w as f32 - 80.);
        c.text(40, 72, &t, 17., false, DIM, Align::Left);
        Ok(Self { c, from, to, y: HEAD, lanes: Vec::new(), marks: Vec::new(), list: Vec::new(), taken: Vec::new() })
    }
    /// Section or shot borders, drawn through every lane at the end.
    pub fn marks(&mut self, list: Vec<(f64, String)>) {
        self.marks = list;
    }
    /// Open the next lane. The title and its unit stand left of it.
    pub fn lane(&mut self, title: &str, note: &str, h: i32, lo: f64, hi: f64) -> Plot {
        let (w, _) = self.c.size();
        let p = Plot { x: LEFT, y: self.y, w: w - LEFT - RIGHT, h, from: self.from, to: self.to, lo, hi };
        self.c.rect(p.x, p.y, p.w, p.h, PANEL);
        let mut y = p.y + 16;
        self.taken.clear();
        for line in self.c.wrap(title, 17., TITLE).iter().take(2) {
            self.c.text(40, y, line, 17., true, INK, Align::Left);
            y += 20;
        }
        for line in self.c.wrap(note, 14., TITLE).iter().take(((h - (y - p.y) + 12) / 17).max(0) as usize) {
            self.c.text(40, y, line, 14., false, DIM, Align::Left);
            y += 17;
        }
        self.y += h + GAP;
        self.lanes.push(p);
        p
    }
    /// Grid lines with their values at the left edge.
    pub fn scale(&mut self, p: &Plot, count: usize, label: impl Fn(f64) -> String) {
        for v in ticks(p.lo, p.hi, count) {
            let y = p.py(v);
            self.c.line((p.x as f32, y), ((p.x + p.w) as f32, y), GRID, 0.6);
            self.c.text(p.x - 8, y as i32 + 5, &label(v), 13., false, DIM, Align::Right);
        }
    }
    /// A limit with its name at the right end.
    pub fn limit(&mut self, p: &Plot, v: f64, name: &str) {
        let y = p.py(v);
        self.c.dashes((p.x as f32, y), ((p.x + p.w) as f32, y), LABEL, 1.5);
        let t = self.c.fit(name, 13., false, (RIGHT - 16) as f32);
        // Next to the line unless another label stands there.
        let near = |at: i32| self.taken.iter().any(|v| (v - at).abs() < 17);
        let home = y as i32 + 5;
        let spot = (0..12).flat_map(|k| [home + k * 6, home - k * 6]).find(|v| !near(*v)).unwrap_or(home);
        self.c.text(p.x + p.w + 8, spot, &t, 13., false, LABEL, Align::Left);
        self.taken.push(spot);
    }
    /// A curve of evenly spaced values across the whole lane.
    pub fn curve(&mut self, p: &Plot, v: &[f32], c: Color, thickness: f32) {
        let step = p.w as f32 / v.len().max(1) as f32;
        let points: Vec<(f32, f32)> = v.iter().enumerate().map(|(i, v)| (p.x as f32 + (i as f32 + 0.5) * step, p.py(*v as f64))).collect();
        self.c.path(&points, c, thickness);
    }
    /// Names beside the lane, each with a short stroke of its colour. Nothing
    /// else tells two curves apart, so every lane with two or more has one.
    pub fn legend(&mut self, p: &Plot, names: &[(&str, Color)]) {
        for (i, (n, c)) in names.iter().enumerate() {
            let y = p.y + 14 + i as i32 * 19;
            let x = p.x + p.w + 10;
            self.c.line((x as f32, y as f32 - 4.), (x as f32 + 14., y as f32 - 4.), *c, 3.);
            let t = self.c.fit(n, 14., false, (RIGHT - 40) as f32);
            self.c.text(x + 22, y + 1, &t, 14., false, LABEL, Align::Left);
            self.taken.push(y + 1);
        }
    }
    /// Colour scale of a heat map with its two ends named.
    pub fn key(&mut self, p: &Plot, color: fn(f32) -> Color, from: f32, ends: [&str; 2]) {
        let (x, w) = (p.x + p.w + 10, 14);
        let h = (p.h - 30).clamp(24, 130);
        for i in 0..h {
            let t = 1. - i as f32 / (h - 1) as f32;
            self.c.rect(x, p.y + 8 + i, w, 1, color(from + (1. - from) * t));
        }
        for (k, s) in [ends[1], ends[0]].iter().enumerate() {
            let y = if k == 0 { p.y + 18 } else { p.y + 8 + h };
            let t = self.c.fit(s, 13., false, (RIGHT - 40) as f32);
            self.c.text(x + w + 6, y, &t, 13., false, LABEL, Align::Left);
        }
    }
    /// Heat map with `rows` from the bottom up, each `p.w` columns long.
    pub fn heat(&mut self, p: &Plot, rows: usize, at: impl Fn(usize, usize) -> Color + Sync, columns: usize) {
        use rayon::prelude::*;
        let cells: Vec<Color> = (0..rows * columns).into_par_iter().map(|k| at(k / columns, k % columns)).collect();
        for y in 0..p.h {
            let r = ((p.h - 1 - y) as usize * rows / p.h as usize).min(rows - 1);
            for x in 0..p.w {
                let k = (x as usize * columns / p.w as usize).min(columns - 1);
                self.c.img.put_pixel((p.x + x) as u32, (p.y + y) as u32, Rgb(cells[r * columns + k]));
            }
        }
    }
    /// Mark one stretch through all lanes, which reach `height` from the top.
    pub fn highlight(&mut self, a: f64, b: f64, height: i32) {
        let Some(p) = self.lanes.first().copied() else { return };
        let (x, y) = (p.px(a.max(self.from)), p.px(b.min(self.to)));
        self.c.shade(x as i32, p.y - 4, ((y - x) as i32).max(1), height - 8, INK, 0.07);
        for v in [x, y] {
            self.c.line((v, p.y as f32 - 4.), (v, (p.y + height) as f32 - 12.), LABEL, 1.);
        }
    }
    pub fn finish(mut self) -> Canvas {
        let top = self.lanes.first().map_or(HEAD, |p| p.y);
        let bottom = self.lanes.last().map_or(HEAD, |p| p.y + p.h);
        let Some(p) = self.lanes.first().copied() else { return self.c };
        for (t, _) in self.marks.iter().filter(|m| m.0 > self.from && m.0 < self.to) {
            for l in &self.lanes {
                let x = l.px(*t);
                self.c.line((x, l.y as f32), (x, (l.y + l.h) as f32), EDGE, 1.);
            }
        }
        let spans: Vec<(f64, f64, String)> =
            self.marks.iter().enumerate().map(|(i, m)| (m.0.max(self.from), self.marks.get(i + 1).map_or(self.to, |n| n.0).min(self.to), m.1.clone())).collect();
        for (a, b, name) in spans.into_iter().filter(|s| s.1 > s.0) {
            let (x, w) = (p.px(a), p.px(b) - p.px(a));
            let t = self.c.fit(&name, 13., false, w - 2.);
            if t.chars().count() > 3 {
                self.c.text(x as i32 + 2, top - 6, &t, 13., false, LABEL, Align::Left);
            }
        }
        for (t, s) in time_ticks(self.from, self.to, 14) {
            let x = p.px(t);
            self.c.line((x, bottom as f32), (x, bottom as f32 + 6.), EDGE, 1.);
            self.c.text(x as i32, bottom + 22, &s, 13., false, DIM, Align::Middle);
        }
        if !self.list.is_empty() {
            self.c.grow(22 * self.list.len() as i32 + 16);
            for (k, (number, line)) in self.list.iter().enumerate() {
                let y = bottom + 56 + 22 * k as i32;
                self.c.text(LEFT - 10, y, &number.to_string(), 14., true, INK, Align::Right);
                let t = self.c.fit(line, 14., false, (self.c.size().0 - LEFT - 40) as f32);
                self.c.text(LEFT, y, &t, 14., false, LABEL, Align::Left);
            }
        }
        self.c
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn axes_use_round_steps() {
        assert_eq!(ticks(-30., -8., 5), [-30., -25., -20., -15., -10.]);
        assert_eq!(ticks(0., 1., 4), [0., 0.25, 0.5, 0.75, 1.]);
        let t = time_ticks(48., 51., 14);
        assert_eq!(t.first().unwrap().1, "0:48.0");
        assert_eq!(time_ticks(0., 134., 14).last().unwrap().1, "2:10");
        // An hour stays readable as well.
        assert!(time_ticks(0., 4000., 14).len() <= 15);
    }
    #[test]
    fn a_lane_maps_time_and_value_to_its_box() {
        let mut s = Sheet::new(1000, &[100], "Title", "About", 10., 20.).unwrap();
        let p = s.lane("Lane", "dB", 100, -40., 0.);
        assert_eq!(p.px(10.) as i32, p.x);
        assert_eq!(p.px(20.) as i32, p.x + p.w);
        assert!(p.py(0.) < p.py(-20.) && p.py(-20.) < p.py(-40.) && p.py(f64::NAN).is_nan());
        assert_eq!(sequential(0.), PANEL);
        assert_eq!(diverging(0.), POLES[1]);
        let c = s.finish();
        assert_eq!(c.fit("A long label that cannot fit", 14., false, 60.).chars().last(), Some('…'));
    }
}
