//! A setting that may stand still or move along points in time.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    /// Seconds.
    pub t: f64,
    pub v: f64,
    /// Keep this value until the next point instead of moving towards it.
    pub hold: bool,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Curve {
    points: Vec<Point>,
    /// Move in equal ratios, for frequencies and times.
    log: bool,
}
impl Curve {
    pub fn fixed(v: f64) -> Self {
        Self { points: vec![Point { t: 0., v, hold: false }], log: false }
    }
    /// Points must be in order of time. At least one is needed.
    pub fn new(points: Vec<Point>, log: bool) -> Self {
        assert!(!points.is_empty());
        let log = log && points.iter().all(|p| p.v > 0.);
        Self { points, log }
    }
    pub fn constant(&self) -> Option<f64> {
        let v = self.points[0].v;
        self.points.iter().all(|p| p.v == v).then_some(v)
    }
    pub fn first(&self) -> f64 {
        self.points[0].v
    }
    pub fn points(&self) -> &[Point] {
        &self.points
    }
    pub fn map(&self, f: impl Fn(f64) -> f64) -> Self {
        Self { points: self.points.iter().map(|p| Point { v: f(p.v), ..*p }).collect(), log: self.log }
    }
    pub fn highest(&self) -> f64 {
        self.points.iter().map(|p| p.v).fold(f64::NEG_INFINITY, f64::max)
    }
    pub fn lowest(&self) -> f64 {
        self.points.iter().map(|p| p.v).fold(f64::INFINITY, f64::min)
    }
    pub fn at(&self, t: f64) -> f64 {
        let i = self.points.partition_point(|p| p.t <= t);
        self.between(i, t)
    }
    /// Value at `t`, where `i` points lie at or before it.
    fn between(&self, i: usize, t: f64) -> f64 {
        if i == 0 {
            return self.points[0].v;
        }
        let a = self.points[i - 1];
        let Some(b) = self.points.get(i).filter(|_| !a.hold) else { return a.v };
        let f = ((t - a.t) / (b.t - a.t).max(1e-12)).clamp(0., 1.);
        if self.log { a.v * (b.v / a.v).powf(f) } else { a.v + f * (b.v - a.v) }
    }
    /// A reader for times that only move forward.
    pub fn walk(&self) -> Walk<'_> {
        Walk { curve: self, next: 0, still: self.constant() }
    }
}
impl Default for Curve {
    fn default() -> Self {
        Self::fixed(0.)
    }
}
pub struct Walk<'a> {
    curve: &'a Curve,
    next: usize,
    still: Option<f64>,
}
impl Walk<'_> {
    pub fn at(&mut self, t: f64) -> f64 {
        if let Some(v) = self.still {
            return v;
        }
        while self.curve.points.get(self.next).is_some_and(|p| p.t <= t) {
            self.next += 1;
        }
        self.curve.between(self.next, t)
    }
    pub fn moves(&self) -> bool {
        self.still.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn p(t: f64, v: f64, hold: bool) -> Point {
        Point { t, v, hold }
    }
    #[test]
    fn points_are_joined_held_and_kept_outside() {
        let c = Curve::new(vec![p(1., 0., false), p(3., 10., true), p(5., -4., false)], false);
        assert_eq!([0., 1., 2., 3., 4.9, 5., 9.].map(|t| c.at(t)), [0., 0., 5., 10., 10., -4., -4.]);
        let mut w = c.walk();
        for i in 0..100 {
            let t = i as f64 * 0.07;
            assert_eq!(w.at(t), c.at(t));
        }
        assert_eq!(c.constant(), None);
        assert_eq!(Curve::fixed(3.).walk().at(7.), 3.);
    }
    #[test]
    fn frequencies_move_in_equal_ratios() {
        let c = Curve::new(vec![p(0., 100., false), p(2., 10000., false)], true);
        assert!((c.at(1.) - 1000.).abs() < 1e-9);
    }
}
