//! Building blocks for effects and instruments: filters that may move while
//! they run, crossovers, level followers, delay lines and repeatable noise.
use crate::dsp::{Frame, db};
use std::f64::consts::PI;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape {
    LowPass,
    HighPass,
    /// Unity gain at the centre.
    BandPass,
    Notch,
    AllPass,
    Bell,
    LowShelf,
    HighShelf,
}
/// Two-pole state variable filter in the form that stays stable while its
/// settings move (Simper). Both channels share the settings.
#[derive(Clone, Copy, Debug)]
pub struct Svf {
    g: f64,
    k: f64,
    a: [f64; 3],
    m: [f64; 3],
    s: [[f64; 2]; 2],
}
impl Svf {
    pub fn new(shape: Shape, rate: f64, hz: f64, q: f64, gain_db: f64) -> Self {
        let mut f = Self { g: 0., k: 0., a: [0.; 3], m: [0.; 3], s: [[0.; 2]; 2] };
        f.set(shape, rate, hz, q, gain_db);
        f
    }
    /// Change the settings and keep what is ringing.
    pub fn set(&mut self, shape: Shape, rate: f64, hz: f64, q: f64, gain_db: f64) {
        let mut g = (PI * (hz / rate).clamp(1e-6, 0.497)).tan();
        let mut k = 1. / q.max(0.02);
        let a = 10f64.powf(gain_db / 40.);
        let m = match shape {
            Shape::LowPass => [0., 0., 1.],
            Shape::HighPass => [1., -k, -1.],
            Shape::BandPass => [0., k, 0.],
            Shape::Notch => [1., -k, 0.],
            Shape::AllPass => [1., -2. * k, 0.],
            Shape::Bell => {
                k /= a;
                [1., k * (a * a - 1.), 0.]
            }
            Shape::LowShelf => {
                g /= a.sqrt();
                [1., k * (a - 1.), a * a - 1.]
            }
            Shape::HighShelf => {
                g *= a.sqrt();
                [a * a, k * (1. - a) * a, 1. - a * a]
            }
        };
        let a1 = 1. / (1. + g * (g + k));
        (self.g, self.k, self.m) = (g, k, m);
        self.a = [a1, g * a1, g * g * a1];
    }
    #[inline]
    pub fn step(&mut self, c: usize, x: f64) -> f64 {
        let s = &mut self.s[c];
        let v3 = x - s[1];
        let v1 = self.a[0] * s[0] + self.a[1] * v3;
        let v2 = s[1] + self.a[1] * s[0] + self.a[2] * v3;
        s[0] = 2. * v1 - s[0];
        s[1] = 2. * v2 - s[1];
        self.m[0] * x + self.m[1] * v1 + self.m[2] * v2
    }
    #[inline]
    pub fn frame(&mut self, x: Frame) -> Frame {
        [self.step(0, x[0] as f64) as f32, self.step(1, x[1] as f64) as f32]
    }
    pub fn run(&mut self, x: &mut [Frame]) {
        x.iter_mut().for_each(|v| *v = self.frame(*v));
    }
    /// Gain at one frequency, dB.
    pub fn response(&self, rate: f64, hz: f64) -> f64 {
        let w = (PI * hz / rate).tan() / self.g;
        // With s = jw the denominator is 1 - w² + jkw.
        let (dr, di) = (1. - w * w, self.k * w);
        let (nr, ni) = (self.m[0] * dr + self.m[2], self.m[0] * di + self.m[1] * w);
        db((nr * nr + ni * ni) / (dr * dr + di * di))
    }
}

/// One-pole filter, 6 dB per octave.
#[derive(Clone, Copy, Debug, Default)]
pub struct OnePole {
    g: f64,
    s: [f64; 2],
}
impl OnePole {
    pub fn new(rate: f64, hz: f64) -> Self {
        let mut f = Self::default();
        f.set(rate, hz);
        f
    }
    pub fn set(&mut self, rate: f64, hz: f64) {
        let g = (PI * (hz / rate).clamp(1e-7, 0.497)).tan();
        self.g = g / (1. + g);
    }
    #[inline]
    pub fn low(&mut self, c: usize, x: f64) -> f64 {
        let v = (x - self.s[c]) * self.g;
        let y = v + self.s[c];
        self.s[c] = y + v;
        y
    }
    #[inline]
    pub fn high(&mut self, c: usize, x: f64) -> f64 {
        x - self.low(c, x)
    }
}

/// Butterworth high or low pass of 6 to 48 dB per octave.
#[derive(Clone, Debug)]
pub struct Slope {
    high: bool,
    pole: Option<OnePole>,
    pairs: Vec<(f64, Svf)>,
}
impl Slope {
    pub fn new(high: bool, rate: f64, hz: f64, db_per_octave: f64) -> Self {
        let order = (db_per_octave / 6.).round().clamp(1., 8.) as usize;
        let shape = if high { Shape::HighPass } else { Shape::LowPass };
        let pairs = (0..order / 2)
            .map(|i| {
                let angle = PI * (2 * i + 1) as f64 / (2 * order) as f64 + if order % 2 == 1 { PI / (2 * order) as f64 } else { 0. };
                let q = 1. / (2. * angle.cos());
                (q, Svf::new(shape, rate, hz, q, 0.))
            })
            .collect();
        Self { high, pole: (order % 2 == 1).then(|| OnePole::new(rate, hz)), pairs }
    }
    pub fn set(&mut self, rate: f64, hz: f64) {
        if let Some(p) = &mut self.pole {
            p.set(rate, hz);
        }
        let shape = if self.high { Shape::HighPass } else { Shape::LowPass };
        self.pairs.iter_mut().for_each(|(q, f)| f.set(shape, rate, hz, *q, 0.));
    }
    #[inline]
    pub fn step(&mut self, c: usize, mut x: f64) -> f64 {
        if let Some(p) = &mut self.pole {
            x = if self.high { p.high(c, x) } else { p.low(c, x) };
        }
        for (_, f) in &mut self.pairs {
            x = f.step(c, x);
        }
        x
    }
    pub fn run(&mut self, x: &mut [Frame]) {
        x.iter_mut().for_each(|v| *v = [self.step(0, v[0] as f64) as f32, self.step(1, v[1] as f64) as f32]);
    }
}

/// Split into bands with 24 dB per octave crossovers. The bands add up to the
/// input with only its phase turned.
pub struct Split {
    /// Low and high pair per edge, then the phase correction of lower bands.
    low: Vec<[Svf; 2]>,
    high: Vec<[Svf; 2]>,
    turn: Vec<Vec<Svf>>,
}
impl Split {
    pub fn new(rate: f64, edges: &[f64]) -> Self {
        let q = std::f64::consts::FRAC_1_SQRT_2;
        let pair = |s, hz| [Svf::new(s, rate, hz, q, 0.); 2];
        Self {
            low: edges.iter().map(|e| pair(Shape::LowPass, *e)).collect(),
            high: edges.iter().map(|e| pair(Shape::HighPass, *e)).collect(),
            turn: (0..edges.len()).map(|i| edges[i + 1..].iter().map(|e| Svf::new(Shape::AllPass, rate, *e, q, 0.)).collect()).collect(),
        }
    }
    pub fn bands(&mut self, x: &[Frame]) -> Vec<Vec<Frame>> {
        let mut rest = x.to_vec();
        let mut out = Vec::new();
        for i in 0..self.low.len() {
            let mut low = rest.clone();
            self.low[i].iter_mut().for_each(|f| f.run(&mut low));
            self.high[i].iter_mut().for_each(|f| f.run(&mut rest));
            self.turn[i].iter_mut().for_each(|f| f.run(&mut low));
            out.push(low);
        }
        out.push(rest);
        out
    }
}

/// Share of the way to a new value taken by each sample for a time constant.
pub fn pace(rate: f64, ms: f64) -> f64 {
    if ms <= 0. { 1. } else { 1. - (-1000. / (ms * rate)).exp() }
}
/// Rises with one speed and falls with another.
#[derive(Clone, Copy, Debug)]
pub struct Follow {
    pub up: f64,
    pub down: f64,
    pub v: f64,
}
impl Follow {
    pub fn new(rate: f64, up_ms: f64, down_ms: f64, v: f64) -> Self {
        Self { up: pace(rate, up_ms), down: pace(rate, down_ms), v }
    }
    #[inline]
    pub fn step(&mut self, x: f64) -> f64 {
        self.v += (x - self.v) * if x > self.v { self.up } else { self.down };
        self.v
    }
}

/// Repeatable noise. The same seed gives the same sound on every machine.
#[derive(Clone, Copy, Debug)]
pub struct Dice(u64);
impl Dice {
    pub fn new(seed: u64) -> Self {
        // Spread small seeds over all bits.
        let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        Self((z ^ (z >> 31)) | 1)
    }
    #[inline]
    pub fn bits(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    /// Zero up to one.
    #[inline]
    pub fn unit(&mut self) -> f64 {
        (self.bits() >> 11) as f64 / (1u64 << 53) as f64
    }
    /// Minus one to one.
    #[inline]
    pub fn both(&mut self) -> f64 {
        2. * self.unit() - 1.
    }
    /// Bell-shaped with a deviation of one.
    pub fn normal(&mut self) -> f64 {
        (-2. * (1. - self.unit()).ln()).sqrt() * (2. * PI * self.unit()).cos()
    }
}

/// Ring buffer read at fractional distances with a cubic curve.
#[derive(Clone)]
pub struct Line {
    data: Vec<f32>,
    at: usize,
}
impl Line {
    pub fn new(longest: usize) -> Self {
        Self { data: vec![0.; (longest + 4).next_power_of_two()], at: 0 }
    }
    #[inline]
    pub fn push(&mut self, x: f32) {
        self.at = (self.at + 1) & (self.data.len() - 1);
        self.data[self.at] = x;
    }
    /// The value pushed `back` steps before the latest one.
    #[inline]
    pub fn tap(&self, back: usize) -> f32 {
        self.data[self.at.wrapping_sub(back) & (self.data.len() - 1)]
    }
    /// At least one step back.
    #[inline]
    pub fn read(&self, back: f64) -> f32 {
        let i = back as usize;
        let f = (back - i as f64) as f32;
        let (a, b, c, d) = (self.tap(i.wrapping_sub(1)), self.tap(i), self.tap(i + 1), self.tap(i + 2));
        let m = 0.5 * (c - a);
        let n = 0.5 * (d - b);
        let (p, q) = (2. * (b - c) + m + n, 3. * (c - b) - 2. * m - n);
        ((p * f + q) * f + m) * f + b
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::{power, tests::sine};
    fn through(hz: f64, mut f: impl FnMut(&mut [Frame])) -> f64 {
        let mut x = sine(hz, 48000, 0.6, 0.5);
        f(&mut x);
        db(power(&x[14400..])) + 9.03
    }
    #[test]
    fn measured_and_calculated_responses_agree() {
        for (s, hz, q, g) in [
            (Shape::Bell, 1000., 1.4, 6.),
            (Shape::Bell, 3000., 0.8, -9.),
            (Shape::LowShelf, 200., 0.707, 5.),
            (Shape::HighShelf, 6000., 0.707, -4.),
            (Shape::HighPass, 100., 0.707, 0.),
            (Shape::LowPass, 5000., 2., 0.),
            (Shape::BandPass, 800., 3., 0.),
        ] {
            for at in [60., 200., 1000., 3000., 9000.] {
                let mut f = Svf::new(s, 48000., hz, q, g);
                let seen = through(at, |x| f.run(x));
                let said = f.response(48000., at);
                assert!((seen - said).abs() < 0.12 || said < -50., "{s:?} {hz} at {at}: {seen} {said}");
            }
        }
        let f = Svf::new(Shape::Bell, 48000., 1000., 1.4, 6.);
        assert!((f.response(48000., 1000.) - 6.).abs() < 1e-6);
        let f = Svf::new(Shape::LowShelf, 48000., 200., 0.707, 5.);
        assert!((f.response(48000., 5.) - 5.).abs() < 0.01 && f.response(48000., 8000.).abs() < 0.01);
    }
    #[test]
    fn slopes_fall_as_named() {
        for d in [6., 12., 18., 24., 36., 48.] {
            let at = |hz| through(hz, |x| Slope::new(true, 48000., 1000., d).run(x));
            assert!((at(1000.) + 3.01).abs() < 0.05, "{d}: {}", at(1000.));
            // Readings end at -120 dB, so steep slopes are read higher up.
            let (low, high) = if d > 30. { (250., 500.) } else { (125., 250.) };
            assert!((at(low) - at(high) + d).abs() < 0.6, "{d}: {}", at(low) - at(high));
            assert!(at(8000.).abs() < 0.1);
        }
    }
    #[test]
    fn split_bands_add_up() {
        for hz in [50., 119., 700., 2500., 9000.] {
            let level = through(hz, |x| {
                let b = Split::new(48000., &[120., 1200., 6000.]).bands(x);
                for (i, v) in x.iter_mut().enumerate() {
                    *v = [b.iter().map(|b| b[i][0]).sum(), b.iter().map(|b| b[i][1]).sum()];
                }
            });
            assert!(level.abs() < 0.03, "{hz}: {level}");
        }
    }
    #[test]
    fn a_line_reads_between_its_values() {
        let mut l = Line::new(100);
        (0..300).for_each(|i| l.push(i as f32));
        assert_eq!(l.tap(0), 299.);
        assert!((l.read(10.25) - 288.75).abs() < 1e-3);
        let mut d = Dice::new(3);
        let v: Vec<f64> = (0..20000).map(|_| d.normal()).collect();
        let m = v.iter().sum::<f64>() / 20000.;
        let s = (v.iter().map(|x| (x - m).powi(2)).sum::<f64>() / 20000.).sqrt();
        assert!(m.abs() < 0.03 && (s - 1.).abs() < 0.03);
    }
}
