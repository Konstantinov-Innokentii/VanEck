//! Turns eye observations into display points: a per-user gaze correction fitted
//! from on-screen targets and lines of text, and a camera focal length refined
//! from lid tilts.
//!
//! macOS does not expose the camera's focal length, and a wrong one is harmless
//! until the lid tilts: the calibration absorbs it for one eye height only. The
//! hinge sensor fixes this. When the lid turns by a known angle while the head
//! stays put, only one focal length keeps the head still in the room.

use std::collections::VecDeque;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::geometry::{Display, Observation, Point, aim, hit};

/// Targets as fractions of the display size, in the order they are shown.
pub const TARGETS: [Point; 9] = [
    Point { x: 0.5, y: 0.5 },
    Point { x: 0.06, y: 0.08 },
    Point { x: 0.5, y: 0.08 },
    Point { x: 0.94, y: 0.08 },
    Point { x: 0.94, y: 0.5 },
    Point { x: 0.94, y: 0.92 },
    Point { x: 0.5, y: 0.92 },
    Point { x: 0.06, y: 0.92 },
    Point { x: 0.06, y: 0.5 },
];

/// Heights of the lines to read, as fractions of the display height. The middle
/// one leaves room for a note in the middle of the screen.
pub const LINES: [f64; 5] = [0.12, 0.29, 0.46, 0.65, 0.84];

/// One thing to look at during calibration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Target(Point),
    /// Index into [`LINES`].
    Line(usize),
}

/// Focal length as a fraction of the image width, kept as a logarithm with its
/// variance so that measurements from lid tilts can be weighed against it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Focal {
    ln: f64,
    variance: f64,
}

impl Default for Focal {
    /// A 68° wide view, typical of MacBook cameras, give or take 15%.
    fn default() -> Self {
        Self {
            ln: 0.741_f64.ln(),
            variance: 0.15 * 0.15,
        }
    }
}

impl Focal {
    /// How far a head drifts while its owner moves the lid.
    const HEAD_DRIFT_MM: f64 = 15.0;

    pub fn value(self) -> f64 {
        self.ln.exp()
    }

    /// Weighs in the focal length implied by one lid tilt. Returns false when the
    /// tilt says nothing useful, for example because the user also moved away.
    fn refine(&mut self, before: &Pose, after: &Pose, display: &Display) -> bool {
        // In the room, the eye sits at `up * lid_up + focal * mm * lid_normal`
        // from the hinge. Equate both poses and solve for the focal length.
        let in_room = |pose: &Pose| {
            let (sin, cos) = pose.lid_degrees.to_radians().sin_cos();
            let mm = pose.eyes.mm_per_unit();
            let up = display.hinge_to_camera_mm() - pose.eyes.midpoint.y * mm;
            ((up * cos, up * sin), (mm * sin, -mm * cos))
        };
        let ((a1, b1), (c1, d1)) = in_room(before);
        let ((a2, b2), (c2, d2)) = in_room(after);
        let (along, across) = ((a1 - a2, b1 - b2), (c1 - c2, d1 - d2));
        let norm = across.0 * across.0 + across.1 * across.1;
        let measured = -(along.0 * across.0 + along.1 * across.1) / norm;
        if !(measured.is_finite() && measured > 0.0) {
            return false;
        }
        // No focal length explains a head that moved sideways or across the arc.
        let left = (along.0 + measured * across.0, along.1 + measured * across.1);
        let x = |pose: &Pose| pose.eyes.midpoint.x * pose.eyes.mm_per_unit();
        let moved = left.0.hypot(left.1).hypot(x(before) - x(after));
        if moved > 3.0 * Self::HEAD_DRIFT_MM {
            return false;
        }
        let noise = (Self::HEAD_DRIFT_MM / (measured * norm.sqrt())).powi(2);
        let surprise = measured.ln() - self.ln;
        if surprise * surprise > 9.0 * (self.variance + noise) {
            return false;
        }
        let gain = self.variance / (self.variance + noise);
        self.ln += gain * surprise;
        self.variance *= 1.0 - gain;
        true
    }
}

/// The user looking at one target.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fixation {
    /// Fraction of the display size.
    pub target: Point,
    pub eyes: Observation,
}

impl Fixation {
    /// How far from the target, in millimetres, a calibration made from the
    /// `rest` puts this look.
    fn miss(&self, rest: &[Self], focal: Focal, display: &Display) -> Option<f64> {
        let correction = Correction::fit(rest, focal, display)?;
        let landed = correction.locate(&self.eyes, focal, display)?;
        Some(landed.distance(on_display(self.target, display)) * display.mm_per_point())
    }
}

/// The user reading somewhere along one line.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    /// Fraction of the display height.
    pub height: f64,
    pub eyes: Observation,
}

/// Combines the frames of one look, ignoring outliers.
fn typical(frames: &[Observation]) -> Observation {
    let median = |value: fn(&Observation) -> f64| median(frames.iter().map(value).collect());
    Observation {
        midpoint: Point::new(median(|o| o.midpoint.x), median(|o| o.midpoint.y)),
        pupil_distance: median(|o| o.pupil_distance),
        gaze: Point::new(median(|o| o.gaze.x), median(|o| o.gaze.y)),
    }
}

/// The middle one of at least one value.
fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    values[values.len() / 2]
}

/// Walks the user through the targets and the lines, collecting frames for each.
pub struct Session {
    /// What is still to show, the next one first.
    left: VecDeque<Step>,
    fixations: Vec<Fixation>,
    readings: Vec<Reading>,
    frames: Vec<Observation>,
    shown: Option<Duration>,
    checked: bool,
}

impl Default for Session {
    /// Every target twice, so that one shaky look matters less. The second
    /// round goes the other way: a drift of the head then evens out.
    fn default() -> Self {
        let back = TARGETS[1..].iter().rev();
        let targets = TARGETS.iter().chain(&TARGETS[..1]).chain(back);
        Self {
            left: targets.copied().map(Step::Target).collect(),
            fixations: Vec::new(),
            readings: Vec::new(),
            frames: Vec::new(),
            shown: None,
            checked: false,
        }
    }
}

impl Session {
    /// Time for the eyes to arrive at a new target.
    pub const SETTLE: Duration = Duration::from_millis(800);
    /// About a second of camera frames.
    const FRAMES: usize = 14;
    /// Enough to read a line once.
    const LOOKS_PER_LINE: usize = 3;
    /// A look this far from its target was probably a glance at something else.
    const MISFIT_MM: f64 = 45.0;
    /// With more misfits than this, the others cannot be trusted either.
    const MOST_REPEATS: usize = 4;

    /// What to show now; none once everything is done. The lines come after the
    /// targets, whose looks are checked first.
    pub fn step(&mut self, focal: Focal, display: &Display) -> Option<Step> {
        if self.left.is_empty() && !std::mem::replace(&mut self.checked, true) {
            self.repeat_misfits(focal, display);
            self.left.extend((0..LINES.len()).map(Step::Line));
        }
        self.left.front().copied()
    }

    /// Call when the current step has just appeared on the display.
    pub fn step_shown(&mut self, now: Duration) {
        self.shown = Some(now);
    }

    /// Takes one camera frame. Returns true when it is time for the next step.
    /// Frames without both eyes only make the current step last longer.
    pub fn feed(&mut self, taken: Duration, eyes: Option<&Observation>) -> bool {
        // Frames can arrive late, when they show the eyes on the step before.
        let settled = self.shown.is_some_and(|at| taken >= at + Self::SETTLE);
        let Some(&step) = self.left.front().filter(|_| settled) else {
            return false;
        };
        self.frames.extend(eyes);
        let looks = match step {
            Step::Target(_) => 1,
            Step::Line(_) => Self::LOOKS_PER_LINE,
        };
        if self.frames.len() < looks * Self::FRAMES {
            return false;
        }
        for frames in self.frames.chunks(Self::FRAMES) {
            let eyes = typical(frames);
            match step {
                Step::Target(target) => self.fixations.push(Fixation { target, eyes }),
                Step::Line(line) => self.readings.push(Reading {
                    height: LINES[line],
                    eyes,
                }),
            }
        }
        self.frames.clear();
        self.left.pop_front();
        self.shown = None;
        true
    }

    /// Forgets looks that do not fit the others and asks for their targets again.
    /// Happens only once: when the eyes land in the same place a second time,
    /// that is how they look there.
    fn repeat_misfits(&mut self, focal: Focal, display: &Display) {
        while self.left.len() < Self::MOST_REPEATS {
            // One at a time, because a bad look also pulls the others away.
            let misses: Option<Vec<f64>> = (0..self.fixations.len())
                .map(|i| {
                    let mut rest = self.fixations.clone();
                    let look = rest.remove(i);
                    look.miss(&rest, focal, display)
                })
                .collect();
            let Some(misses) = misses else {
                return;
            };
            let worst = (0..misses.len()).max_by(|&a, &b| misses[a].total_cmp(&misses[b]));
            let Some(worst) = worst else {
                return;
            };
            let limit = Self::MISFIT_MM.max(3.0 * median(misses.clone()));
            if misses[worst] <= limit {
                return;
            }
            let target = self.fixations.remove(worst).target;
            self.left.push_back(Step::Target(target));
        }
    }

    pub fn finish(self, focal: Focal, display: &Display) -> Option<Calibration> {
        Calibration::new(self.fixations, self.readings, focal, display)
    }
}

/// Everything learnt about this user and this camera. The raw looks are kept so
/// that a refined focal length refits the correction without the user.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Calibration {
    fixations: Vec<Fixation>,
    readings: Vec<Reading>,
    focal: Focal,
}

impl Calibration {
    /// Not following the targets at all gives about 110 mm.
    const LARGEST_ERROR_MM: f64 = 60.0;

    /// Not following the lines at all gives about 50 mm.
    const LARGEST_READING_ERROR_MM: f64 = 30.0;

    /// Fails when gaze did not follow the targets or the lines.
    pub fn new(
        fixations: Vec<Fixation>,
        readings: Vec<Reading>,
        focal: Focal,
        display: &Display,
    ) -> Option<Self> {
        let calibration = Self {
            fixations,
            readings,
            focal,
        };
        let follows = calibration.error_mm(display)? <= Self::LARGEST_ERROR_MM
            && calibration.reading_error_mm(display)? <= Self::LARGEST_READING_ERROR_MM;
        follows.then_some(calibration)
    }

    pub fn focal(&self) -> Focal {
        self.focal
    }

    /// Mean distance between each target and where a calibration made without
    /// that target would have put it.
    pub fn error_mm(&self, display: &Display) -> Option<f64> {
        let misses: Option<Vec<f64>> = self
            .fixations
            .iter()
            .map(|look| {
                let elsewhere = |other: &&Fixation| other.target != look.target;
                let rest: Vec<Fixation> =
                    self.fixations.iter().filter(elsewhere).copied().collect();
                look.miss(&rest, self.focal, display)
            })
            .collect();
        let misses = misses?;
        Some(misses.iter().sum::<f64>() / misses.len() as f64)
    }

    /// Mean distance up or down between each line and where a calibration made
    /// without that line would have put it.
    pub fn reading_error_mm(&self, display: &Display) -> Option<f64> {
        let targets = Correction::fit(&self.fixations, self.focal, display)?;
        let misses: Option<Vec<f64>> = self
            .readings
            .iter()
            .map(|look| {
                let elsewhere = |other: &&Reading| other.height != look.height;
                let rest: Vec<Reading> = self.readings.iter().filter(elsewhere).copied().collect();
                let correction = targets.for_reading(&rest, self.focal, display)?;
                let landed = correction.locate(&look.eyes, self.focal, display)?;
                Some((landed.y - look.height * display.size.y).abs() * display.mm_per_point())
            })
            .collect();
        let misses = misses.filter(|m| !m.is_empty())?;
        Some(misses.iter().sum::<f64>() / misses.len() as f64)
    }

    fn correction(&self, display: &Display) -> Option<Correction> {
        Correction::fit(&self.fixations, self.focal, display)?.for_reading(
            &self.readings,
            self.focal,
            display,
        )
    }
}

pub fn on_display(target: Point, display: &Display) -> Point {
    Point::new(target.x * display.size.x, target.y * display.size.y)
}

/// Affine map from the measured gaze to the true one. It covers the angle
/// between the eye's optical and visual axes and the network's own scale.
#[derive(Clone, Copy, Debug)]
struct Correction {
    x: [f64; 3],
    y: [f64; 3],
}

impl Correction {
    /// Pulls the scale towards 1 so that a noisy target cannot distort the map.
    const RIDGE: f64 = 0.003;

    fn fit(fixations: &[Fixation], focal: Focal, display: &Display) -> Option<Self> {
        if fixations.len() < 4 {
            return None;
        }
        let mut normal = [[0.0; 3]; 3];
        let (mut to_x, mut to_y) = ([0.0; 3], [0.0; 3]);
        for fixation in fixations {
            let target = display.to_camera(on_display(fixation.target, display));
            let truth = aim(fixation.eyes.eye(focal.value()), target);
            let row = [1.0, fixation.eyes.gaze.x, fixation.eyes.gaze.y];
            for i in 0..3 {
                for j in 0..3 {
                    normal[i][j] += row[i] * row[j];
                }
                to_x[i] += row[i] * truth.x;
                to_y[i] += row[i] * truth.y;
            }
        }
        normal[1][1] += Self::RIDGE;
        normal[2][2] += Self::RIDGE;
        to_x[1] += Self::RIDGE;
        to_y[2] += Self::RIDGE;
        let x = solve(normal, to_x)?;
        let y = solve(normal, to_y)?;
        // A scale near zero or below means the user did not follow the targets.
        (x[1] > 0.2 && y[2] > 0.2).then_some(Self { x, y })
    }

    /// Shifts and stretches the height of the gaze to fit lines the user read.
    /// Reading moves the head and the eyelids in a way that staring at a target
    /// does not, and the network takes some of that for a lower gaze.
    fn for_reading(&self, looks: &[Reading], focal: Focal, display: &Display) -> Option<Self> {
        let pairs: Option<Vec<(f64, f64)>> = looks
            .iter()
            .map(|look| {
                // Where along the line the user was does not matter much, and
                // the targets tell it well enough.
                let along = self.locate(&look.eyes, focal, display)?.x;
                let point = Point::new(along, look.height * display.size.y);
                let truth = aim(look.eyes.eye(focal.value()), display.to_camera(point));
                Some((self.gaze(&look.eyes).y, truth.y))
            })
            .collect();
        let pairs = pairs.filter(|p| !p.is_empty())?;
        let mean = |value: fn(&(f64, f64)) -> f64| {
            pairs.iter().map(value).sum::<f64>() / pairs.len() as f64
        };
        let (measured, truth) = (mean(|p| p.0), mean(|p| p.1));
        let (mut spread, mut together) = (Self::RIDGE, Self::RIDGE);
        for (m, t) in &pairs {
            spread += (m - measured) * (m - measured);
            together += (m - measured) * (t - truth);
        }
        let stretch = together / spread;
        let mut y = self.y.map(|c| c * stretch);
        y[0] += truth - stretch * measured;
        // As with the targets: near zero, the user did not follow the lines.
        (stretch > 0.2).then_some(Self { x: self.x, y })
    }

    /// The direction of the gaze, corrected.
    fn gaze(&self, eyes: &Observation) -> Point {
        let apply = |c: [f64; 3]| c[0] + c[1] * eyes.gaze.x + c[2] * eyes.gaze.y;
        Point::new(apply(self.x), apply(self.y))
    }

    fn locate(&self, eyes: &Observation, focal: Focal, display: &Display) -> Option<Point> {
        hit(eyes.eye(focal.value()), self.gaze(eyes)).map(|v| display.from_camera(v))
    }
}

/// Solves a 3×3 linear system by Cramer's rule.
fn solve(m: [[f64; 3]; 3], b: [f64; 3]) -> Option<[f64; 3]> {
    let det = |m: [[f64; 3]; 3]| {
        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
            - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
    };
    let whole = det(m);
    if whole.abs() < 1e-12 {
        return None;
    }
    Some(std::array::from_fn(|column| {
        let mut replaced = m;
        for row in 0..3 {
            replaced[row][column] = b[row];
        }
        det(replaced) / whole
    }))
}

/// The eyes at one lid angle.
#[derive(Clone, Copy, Debug)]
struct Pose {
    lid_degrees: f64,
    eyes: Observation,
}

/// Notices when the lid moves from one resting angle to another.
#[derive(Default)]
struct TiltWatch {
    rest: Option<Rest>,
    before: Option<(Pose, Duration)>,
    seen: Duration,
}

struct Rest {
    /// The lid angle that the rest is measured against. An average would follow
    /// a slow tilt without noticing it.
    anchor_degrees: f64,
    pose: Pose,
    since: Duration,
}

impl TiltWatch {
    const SETTLE: Duration = Duration::from_millis(400);
    /// The user's head may move too much in a longer time.
    const LONGEST_MOVE: Duration = Duration::from_secs(12);
    const JITTER_DEGREES: f64 = 0.3;
    const SMALLEST_TILT_DEGREES: f64 = 3.0;
    /// After the eyes were away for longer, the head may be anywhere.
    const LONGEST_ABSENCE: Duration = Duration::from_secs(2);

    /// Returns the poses before and after a tilt once the lid rests again, or
    /// what there is of it when it takes very long.
    fn observe(&mut self, now: Duration, pose: Pose) -> Option<(Pose, Pose)> {
        if now - self.seen > Self::LONGEST_ABSENCE {
            *self = Self::default();
        }
        self.seen = now;
        let rest = self.rest.get_or_insert(Rest {
            anchor_degrees: pose.lid_degrees,
            pose,
            since: now,
        });
        if (rest.anchor_degrees - pose.lid_degrees).abs() > Self::JITTER_DEGREES {
            if self.before.is_none() && now - rest.since >= Self::SETTLE {
                self.before = Some((rest.pose, now));
            }
            *rest = Rest {
                anchor_degrees: pose.lid_degrees,
                pose,
                since: now,
            };
        }
        // A short running average: recent enough to follow the head, long
        // enough to hide landmark noise.
        let weight = 0.2;
        let blend = |old: &mut f64, new: f64| *old += weight * (new - *old);
        blend(&mut rest.pose.eyes.midpoint.x, pose.eyes.midpoint.x);
        blend(&mut rest.pose.eyes.midpoint.y, pose.eyes.midpoint.y);
        blend(&mut rest.pose.eyes.pupil_distance, pose.eyes.pupil_distance);
        blend(&mut rest.pose.lid_degrees, pose.lid_degrees);

        let (before, left) = self.before?;
        let tilted =
            (rest.pose.lid_degrees - before.lid_degrees).abs() >= Self::SMALLEST_TILT_DEGREES;
        let late = now - left >= Self::LONGEST_MOVE;
        let settled = now - rest.since >= Self::SETTLE;
        if !late && !(settled && tilted) {
            return None;
        }
        // The lid may still be moving.
        self.before = (late && tilted).then_some((rest.pose, now));
        tilted.then_some((before, rest.pose))
    }
}

/// Maps a stream of observations to gaze points on the built-in display.
pub struct Projector {
    display: Display,
    calibration: Calibration,
    correction: Correction,
    tilt: TiltWatch,
    smoother: Smoother,
}

impl Projector {
    /// Gaze this far outside the display still counts as its edge.
    const EDGE_MM: f64 = 15.0;

    pub fn new(calibration: Calibration, display: Display) -> Option<Self> {
        let correction = calibration.correction(&display)?;
        Some(Self {
            display,
            calibration,
            correction,
            tilt: TiltWatch::default(),
            smoother: Smoother::default(),
        })
    }

    /// The calibration, including anything learnt from lid tilts since.
    pub fn calibration(&self) -> &Calibration {
        &self.calibration
    }

    /// The gaze point in display points, or none when the eyes were not found or
    /// the user looks past the display.
    pub fn project(
        &mut self,
        now: Duration,
        lid_degrees: Option<f64>,
        eyes: Option<&Observation>,
    ) -> Option<Point> {
        let point = eyes.and_then(|eyes| {
            if let Some(lid_degrees) = lid_degrees {
                self.follow_lid(
                    now,
                    Pose {
                        lid_degrees,
                        eyes: *eyes,
                    },
                );
            }
            let raw = self
                .correction
                .locate(eyes, self.calibration.focal, &self.display)?;
            self.clamp(raw)
        });
        match point {
            Some(point) => Some(self.smoother.smooth(now, point)),
            None => None,
        }
    }

    fn follow_lid(&mut self, now: Duration, pose: Pose) {
        let Some((before, after)) = self.tilt.observe(now, pose) else {
            return;
        };
        let mut refined = self.calibration.clone();
        if refined.focal.refine(&before, &after, &self.display)
            && let Some(correction) = refined.correction(&self.display)
        {
            self.calibration = refined;
            self.correction = correction;
            self.smoother = Smoother::default();
        }
    }

    fn clamp(&self, p: Point) -> Option<Point> {
        let edge = Self::EDGE_MM / self.display.mm_per_point();
        let size = self.display.size;
        let inside = |v: f64, max: f64| (-edge..=max + edge).contains(&v);
        (inside(p.x, size.x) && inside(p.y, size.y))
            .then(|| Point::new(p.x.clamp(0.0, size.x), p.y.clamp(0.0, size.y)))
    }
}

/// Steadies the gaze point. Up and down it is noisier than sideways, and it
/// moves less while reading, so it is held back more.
struct Smoother {
    x: Steady,
    y: Steady,
    last: Option<Duration>,
}

impl Default for Smoother {
    fn default() -> Self {
        Self {
            x: Steady::new(0.9, 0.0015),
            y: Steady::new(0.35, 0.0002),
            last: None,
        }
    }
}

impl Smoother {
    /// After a blink the eyes are usually where they were.
    const LONGEST_BLINK: Duration = Duration::from_millis(500);

    fn smooth(&mut self, now: Duration, raw: Point) -> Point {
        if self
            .last
            .is_some_and(|last| now.saturating_sub(last) > Self::LONGEST_BLINK)
        {
            *self = Self::default();
        }
        let since = self.last.replace(now).map(|last| now.saturating_sub(last));
        let dt = since.unwrap_or_default().as_secs_f64().max(1e-3);
        Point::new(self.x.follow(dt, raw.x), self.y.follow(dt, raw.y))
    }
}

/// One Euro filter for one direction: steady while the eye rests, quick when it
/// jumps.
struct Steady {
    rest_hz: f64,
    hz_per_speed: f64,
    value: f64,
    speed: f64,
    frames: f64,
}

impl Steady {
    const SPEED_HZ: f64 = 1.0;

    fn new(rest_hz: f64, hz_per_speed: f64) -> Self {
        Self {
            rest_hz,
            hz_per_speed,
            value: 0.0,
            speed: 0.0,
            frames: 0.0,
        }
    }

    fn follow(&mut self, dt: f64, raw: f64) -> f64 {
        let weight = |hz: f64| {
            let r = std::f64::consts::TAU * hz * dt;
            r / (r + 1.0)
        };
        self.frames += 1.0;
        if self.frames > 1.0 {
            self.speed += weight(Self::SPEED_HZ) * ((raw - self.value) / dt - self.speed);
        }
        // At first a plain average, so that one shaky frame does not linger.
        let w = weight(self.rest_hz + self.hz_per_speed * self.speed.abs()).max(1.0 / self.frames);
        self.value += w * (raw - self.value);
        self.value
    }
}
