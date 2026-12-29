//! GAZ-1 to GAZ-3 in a simulated room: a head that stays where it is while the
//! lid, with the camera and the display on it, turns around the hinge.

use std::time::Duration;

use vaneck::calibration::{
    Calibration, Fixation, Focal, LINES, Projector, Reading, Session, Step, TARGETS, on_display,
};
use vaneck::geometry::{Display, Observation, Point};

const DISPLAY: Display = Display {
    size: Point {
        x: 1512.0,
        y: 982.0,
    },
    size_mm: Point { x: 301.0, y: 195.6 },
    camera_mm: Point { x: 150.5, y: 3.0 },
};
const FRAME: Duration = Duration::from_millis(66);

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn unit(a: [f64; 3]) -> [f64; 3] {
    a.map(|v| v / dot(a, a).sqrt())
}

/// `a` without its part along unit vector `b`.
fn without(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    let along = dot(a, b);
    [
        a[0] - along * b[0],
        a[1] - along * b[1],
        a[2] - along * b[2],
    ]
}

struct Room {
    /// Eye position from the hinge: towards the user, and up.
    eye: (f64, f64),
    /// The camera's real focal length, which VanEck does not know.
    focal: f64,
}

impl Room {
    /// 20% longer than VanEck assumes until a tilt teaches it better.
    fn new() -> Self {
        Self {
            eye: (520.0, 330.0),
            focal: 0.741 * 1.2,
        }
    }

    /// What the camera sees when the user looks at `target`. The network
    /// understates angles and is off by a few degrees, like for a real user.
    fn look_at(&self, target: Point, lid_degrees: f64) -> Observation {
        let (sin, cos) = lid_degrees.to_radians().sin_cos();
        let (out, up) = self.eye;
        let along_lid = out * cos + up * sin;
        let from_lid = out * sin - up * cos;
        // Camera frame: image right, down the lid, out of the lid.
        let eye = [12.0, DISPLAY.hinge_to_camera_mm() - along_lid, from_lid];
        let screen = [
            DISPLAY.camera_mm.x - target.x * DISPLAY.size_mm.x / DISPLAY.size.x,
            target.y * DISPLAY.size_mm.y / DISPLAY.size.y - DISPLAY.camera_mm.y,
            0.0,
        ];
        // The network sees a crop centred on the eyes, so it measures gaze
        // against the line to the camera. Worked out here independently of
        // VanEck's own geometry.
        let sight = [screen[0] - eye[0], screen[1] - eye[1], screen[2] - eye[2]];
        let to_camera = unit(eye.map(|v| -v));
        let right = unit(without([1.0, 0.0, 0.0], to_camera));
        let down = unit(without(without([0.0, 1.0, 0.0], to_camera), right));
        let ahead = dot(sight, to_camera);
        let truth = Point::new(dot(sight, right) / ahead, dot(sight, down) / ahead);
        Observation {
            midpoint: Point::new(eye[0] * self.focal / eye[2], eye[1] * self.focal / eye[2]),
            pupil_distance: 63.0 * self.focal / eye[2],
            gaze: Point::new(truth.x * 0.8 + 0.05, truth.y * 0.85 - 0.09),
        }
    }

    /// What the camera sees when the user reads at `target`: the head and the
    /// eyelids sink on the way down the page, which the network takes for a
    /// lower gaze. Measured on a real user, who was 30 mm off at the bottom.
    fn read_at(&self, target: Point, lid_degrees: f64) -> Observation {
        let mut eyes = self.look_at(target, lid_degrees);
        eyes.gaze.y = eyes.gaze.y * 1.2 + 0.02;
        eyes
    }

    /// Three looks along each line.
    fn readings(&self, look: impl Fn(Point) -> Observation) -> Vec<Reading> {
        let along = |height: f64| {
            [300.0, 700.0, 1100.0].map(|x| Reading {
                height,
                eyes: look(Point::new(x, height * DISPLAY.size.y)),
            })
        };
        LINES.into_iter().flat_map(along).collect()
    }

    fn calibrate(&self, lid_degrees: f64) -> Calibration {
        let fixations = TARGETS.map(|target| {
            let eyes = self.look_at(on_display(target, &DISPLAY), lid_degrees);
            Fixation { target, eyes }
        });
        let readings = self.readings(|point| self.look_at(point, lid_degrees));
        Calibration::new(fixations.to_vec(), readings, Focal::default(), &DISPLAY).unwrap()
    }
}

/// Points that were not calibration targets.
const ELSEWHERE: [Point; 4] = [
    Point { x: 300.0, y: 250.0 },
    Point {
        x: 1200.0,
        y: 300.0,
    },
    Point { x: 750.0, y: 600.0 },
    Point { x: 400.0, y: 800.0 },
];

/// Turns the lid within a second, then rests it there.
fn tilt(room: &Room, projector: &mut Projector, from: f64, to: f64, sensor: bool) -> Duration {
    let mut now = Duration::ZERO;
    let still = |_| 0.0;
    let moving = |i: i32| f64::from(i) / 15.0;
    let steps = (0..15)
        .map(still)
        .chain((0..15).map(moving))
        .chain((0..15).map(|_| 1.0));
    for progress in steps {
        now += FRAME;
        let lid = from + (to - from) * progress;
        let eyes = room.look_at(Point::new(756.0, 491.0), lid);
        projector.project(now, sensor.then_some(lid), Some(&eyes));
    }
    now
}

/// Largest distance in points between where the user looks and the result.
fn worst_miss(room: &Room, projector: &mut Projector, mut now: Duration, lid: f64) -> f64 {
    let mut worst: f64 = 0.0;
    for target in ELSEWHERE {
        // A long gap in gaze resets smoothing, so each point stands alone.
        now += Duration::from_secs(1);
        let eyes = room.look_at(target, lid);
        let point = projector.project(now, Some(lid), Some(&eyes));
        worst = worst.max(
            point
                .expect("the user looks at the display")
                .distance(target),
        );
    }
    worst
}

#[test]
fn calibration_maps_gaze_to_points_that_were_not_targets() {
    let room = Room::new();
    let calibration = room.calibrate(104.0);
    assert!(calibration.error_mm(&DISPLAY).unwrap() < 2.0);

    let mut projector = Projector::new(calibration, DISPLAY).unwrap();
    let miss = worst_miss(&room, &mut projector, Duration::ZERO, 104.0);
    assert!(miss < 10.0, "missed by {miss:.0} pt");
}

#[test]
fn tilting_the_lid_needs_no_recalibration() {
    for lid in [84.0, 94.0, 114.0, 134.0] {
        let room = Room::new();
        let mut projector = Projector::new(room.calibrate(104.0), DISPLAY).unwrap();
        let now = tilt(&room, &mut projector, 104.0, lid, true);
        let miss = worst_miss(&room, &mut projector, now, lid);
        // About one line of text.
        assert!(miss < 20.0, "missed by {miss:.0} pt at {lid}°");
    }
}

#[test]
fn a_slow_tilt_is_followed_too() {
    let room = Room::new();
    for degrees_per_second in [1.0, 2.0, 5.0, 20.0] {
        let mut projector = Projector::new(room.calibrate(104.0), DISPLAY).unwrap();
        let mut now = Duration::ZERO;
        let moving = Duration::from_secs_f64(20.0 / degrees_per_second);
        // The lid rests for a second before and after.
        while now < moving + Duration::from_secs(2) {
            now += FRAME;
            let moved = now.as_secs_f64() - 1.0;
            let lid = 104.0 - (moved * degrees_per_second).clamp(0.0, 20.0);
            let eyes = room.look_at(Point::new(756.0, 491.0), lid);
            projector.project(now, Some(lid), Some(&eyes));
        }
        let miss = worst_miss(&room, &mut projector, now, 84.0);
        assert!(
            miss < 25.0,
            "missed by {miss:.0} pt at {degrees_per_second}°/s"
        );
    }
}

#[test]
fn the_hinge_sensor_is_what_keeps_a_large_tilt_aligned() {
    let miss_with = |sensor| {
        let room = Room::new();
        let mut projector = Projector::new(room.calibrate(104.0), DISPLAY).unwrap();
        let now = tilt(&room, &mut projector, 104.0, 84.0, sensor);
        worst_miss(&room, &mut projector, now, 84.0)
    };
    let (with, without) = (miss_with(true), miss_with(false));
    assert!(
        with * 4.0 < without,
        "{with:.0} pt with, {without:.0} pt without"
    );
}

#[test]
fn what_a_tilt_taught_survives_a_restart() {
    let room = Room::new();
    let mut projector = Projector::new(room.calibrate(104.0), DISPLAY).unwrap();
    tilt(&room, &mut projector, 104.0, 84.0, true);
    let saved = serde_json::to_string(projector.calibration()).unwrap();

    let mut restarted = Projector::new(serde_json::from_str(&saved).unwrap(), DISPLAY).unwrap();
    let miss = worst_miss(&room, &mut restarted, Duration::ZERO, 84.0);
    assert!(miss < 20.0, "missed by {miss:.0} pt");
}

#[test]
fn a_tilt_while_the_user_moves_away_is_not_trusted() {
    let mut room = Room::new();
    let mut projector = Projector::new(room.calibrate(104.0), DISPLAY).unwrap();
    let before = projector.calibration().clone();
    let centre = Point::new(756.0, 491.0);
    let mut now = Duration::ZERO;
    for step in 0..45 {
        now += FRAME;
        if step == 15 {
            // The user stands up while closing the lid a little.
            room.eye = (900.0, 700.0);
        }
        let lid = if step < 15 { 104.0 } else { 98.0 };
        projector.project(now, Some(lid), Some(&room.look_at(centre, lid)));
    }
    assert_eq!(projector.calibration(), &before);
}

#[test]
fn a_tilt_while_the_user_was_away_is_not_trusted() {
    let mut room = Room::new();
    let mut projector = Projector::new(room.calibrate(104.0), DISPLAY).unwrap();
    let before = projector.calibration().clone();
    let centre = Point::new(756.0, 491.0);
    for (from, lid) in [(0, 104.0), (4, 96.0)] {
        for step in 1..20 {
            let now = Duration::from_secs(from) + FRAME * step;
            projector.project(now, Some(lid), Some(&room.look_at(centre, lid)));
        }
        // Back in the chair, a little closer.
        room.eye.0 -= 30.0;
    }
    assert_eq!(projector.calibration(), &before);
}

#[test]
fn there_is_no_gaze_point_until_both_eyes_are_back() {
    let room = Room::new();
    let mut projector = Projector::new(room.calibrate(104.0), DISPLAY).unwrap();
    let eyes = room.look_at(Point::new(700.0, 500.0), 104.0);
    assert!(projector.project(FRAME, Some(104.0), Some(&eyes)).is_some());
    assert_eq!(projector.project(FRAME * 2, Some(104.0), None), None);
    assert!(
        projector
            .project(FRAME * 3, Some(104.0), Some(&eyes))
            .is_some()
    );
}

#[test]
fn looking_past_the_display_gives_no_gaze_point() {
    let room = Room::new();
    let mut projector = Projector::new(room.calibrate(104.0), DISPLAY).unwrap();
    let keyboard = room.look_at(Point::new(756.0, 1500.0), 104.0);
    assert_eq!(projector.project(FRAME, Some(104.0), Some(&keyboard)), None);
}

/// Walks through the calibration and returns the steps shown. Frames reach the
/// session `delay` after they were taken, and the eyes need 0.6 seconds to get
/// from one step to the next. `looks_at` says where they land on a target, given
/// how many steps came before and the target.
fn walk_through(
    room: &Room,
    delay: Duration,
    looks_at: impl Fn(usize, Point) -> Point,
) -> (Vec<Step>, Option<Calibration>) {
    let place = |before: usize, step: Step| match step {
        Step::Target(target) => looks_at(before, target),
        Step::Line(line) => Point::new(0.4, LINES[line]),
    };
    let mut session = Session::default();
    let (mut now, mut started) = (Duration::ZERO, Duration::ZERO);
    let mut steps = vec![session.step(Focal::default(), &DISPLAY).unwrap()];
    let mut previous = Point::default();
    let mut current = place(0, steps[0]);
    session.step_shown(now);
    loop {
        now += FRAME;
        assert!(now < Duration::from_secs(120), "never finishes");
        let taken = now.saturating_sub(delay);
        let arrived = taken >= started + Duration::from_millis(600);
        let looked_at = if arrived { current } else { previous };
        let eyes = room.look_at(on_display(looked_at, &DISPLAY), 104.0);
        // Every fourth frame is a blink.
        let blink = (now.as_millis() / FRAME.as_millis()).is_multiple_of(4);
        if session.feed(taken, (!blink).then_some(&eyes)) {
            let Some(next) = session.step(Focal::default(), &DISPLAY) else {
                return (steps, session.finish(Focal::default(), &DISPLAY));
            };
            (previous, current, started) = (current, place(steps.len(), next), now);
            steps.push(next);
            session.step_shown(now);
        }
    }
}

#[test]
fn a_session_only_uses_eyes_that_have_arrived_at_the_target() {
    let room = Room::new();
    for delay in [Duration::ZERO, Duration::from_millis(700)] {
        let (_, calibration) = walk_through(&room, delay, |_, target| target);
        let mut projector = Projector::new(calibration.unwrap(), DISPLAY).unwrap();
        let miss = worst_miss(&room, &mut projector, Duration::ZERO, 104.0);
        assert!(miss < 10.0, "{miss:.0} pt with frames {delay:?} late");
    }
}

const CENTRE: Point = Point { x: 0.5, y: 0.5 };
const CORNER: Point = Point { x: 0.94, y: 0.92 };

#[test]
fn every_target_is_shown_twice_and_then_every_line_once() {
    let (steps, calibration) = walk_through(&Room::new(), Duration::ZERO, |_, target| target);
    let (targets, lines) = steps.split_at(2 * TARGETS.len());
    for target in TARGETS {
        let times = targets.iter().filter(|s| **s == Step::Target(target));
        assert_eq!(times.count(), 2, "{target:?}");
    }
    assert_eq!(lines, [0, 1, 2, 3, 4].map(Step::Line));
    assert!(calibration.is_some());
}

#[test]
fn a_target_the_user_did_not_look_at_is_shown_again() {
    let room = Room::new();
    // Happened to a real user: the eyes stayed in the middle for one corner.
    let (steps, calibration) = walk_through(&room, Duration::ZERO, |before, target| {
        if before == 5 { CENTRE } else { target }
    });
    let repeated = &steps[2 * TARGETS.len()..steps.len() - LINES.len()];
    assert_eq!(repeated, [steps[5]]);
    let mut projector = Projector::new(calibration.unwrap(), DISPLAY).unwrap();
    let miss = worst_miss(&room, &mut projector, Duration::ZERO, 104.0);
    assert!(miss < 10.0, "missed by {miss:.0} pt");
}

#[test]
fn a_target_that_never_fits_does_not_keep_the_user() {
    let (steps, _) = walk_through(&Room::new(), Duration::ZERO, |_, target| {
        if target == CORNER { CENTRE } else { target }
    });
    let repeated = &steps[2 * TARGETS.len()..steps.len() - LINES.len()];
    assert_eq!(repeated, [Step::Target(CORNER); 2]);
}

#[test]
fn a_session_waits_for_as_long_as_the_eyes_are_not_visible() {
    let mut session = Session::default();
    let first = session.step(Focal::default(), &DISPLAY);
    session.step_shown(Duration::ZERO);
    for second in 0..100 {
        assert!(!session.feed(Duration::from_secs(second), None));
    }
    assert_eq!(session.step(Focal::default(), &DISPLAY), first);
}

#[test]
fn calibration_fails_when_the_eyes_did_not_follow_the_targets_or_the_lines() {
    let room = Room::new();
    let look = |point| room.look_at(point, 104.0);
    let staring = |_| look(Point::new(756.0, 491.0));
    let fixations = |look: &dyn Fn(Point) -> Observation| {
        let fixation = |target| Fixation {
            target,
            eyes: look(on_display(target, &DISPLAY)),
        };
        TARGETS.map(fixation).to_vec()
    };
    let calibrate = |fixations, readings| {
        Calibration::new(fixations, readings, Focal::default(), &DISPLAY).is_some()
    };
    assert!(calibrate(fixations(&look), room.readings(look)));
    assert!(!calibrate(fixations(&staring), room.readings(look)));
    assert!(!calibrate(fixations(&look), room.readings(staring)));
}

#[test]
fn reading_is_placed_right_when_it_differs_from_looking_at_targets() {
    let room = Room::new();
    let fixations = TARGETS.map(|target| Fixation {
        target,
        eyes: room.look_at(on_display(target, &DISPLAY), 104.0),
    });
    let calibrate = |readings| {
        let calibration =
            Calibration::new(fixations.to_vec(), readings, Focal::default(), &DISPLAY);
        Projector::new(calibration.unwrap(), DISPLAY).unwrap()
    };
    let bottom = Point::new(500.0, 720.0);
    let eyes = room.read_at(bottom, 104.0);
    let miss = |mut projector: Projector| {
        let point = projector.project(FRAME, Some(104.0), Some(&eyes)).unwrap();
        point.y - bottom.y
    };

    let targets_only = miss(calibrate(room.readings(|p| room.look_at(p, 104.0))));
    assert!(targets_only > 80.0, "{targets_only:.0} pt too low");
    let with_reading = miss(calibrate(room.readings(|p| room.read_at(p, 104.0))));
    assert!(with_reading.abs() < 10.0, "{with_reading:.0} pt too low");
}

/// Feeds the same place on the display for `frames` frames, shaking up and down
/// by `shake` points twice a second, and returns the heights of the gaze point.
fn hold(
    projector: &mut Projector,
    now: &mut Duration,
    place: Point,
    shake: f64,
    frames: usize,
) -> Vec<f64> {
    let room = Room::new();
    let mut heights = Vec::new();
    for frame in 0..frames {
        *now += FRAME;
        let up_or_down = if frame / 4 % 2 == 0 { shake } else { -shake };
        let eyes = room.look_at(Point::new(place.x, place.y + up_or_down), 104.0);
        heights.push(projector.project(*now, None, Some(&eyes)).unwrap().y);
    }
    heights
}

#[test]
fn the_gaze_point_is_steady_while_reading_but_follows_a_real_move() {
    let mut projector = Projector::new(Room::new().calibrate(104.0), DISPLAY).unwrap();
    let mut now = Duration::ZERO;
    let mut line = Vec::new();
    // Two lines of text, with a quick jump back to the left in between.
    for x in [300.0, 700.0, 1100.0, 300.0, 700.0, 1100.0] {
        line.extend(hold(
            &mut projector,
            &mut now,
            Point::new(x, 300.0),
            40.0,
            16,
        ));
    }
    let settled = &line[16..];
    let off = settled
        .iter()
        .map(|y| (y - 300.0).abs())
        .fold(0.0, f64::max);
    assert!(off < 15.0, "shakes by {off:.0} pt");

    let half_a_second = 500 / FRAME.as_millis() as usize;
    let moved = hold(
        &mut projector,
        &mut now,
        Point::new(300.0, 800.0),
        0.0,
        half_a_second,
    );
    let last = moved.last().unwrap();
    assert!((last - 800.0).abs() < 60.0, "still at {last:.0} pt");
}

#[test]
fn a_shaky_frame_after_a_blink_does_not_move_the_gaze_point_far() {
    let mut projector = Projector::new(Room::new().calibrate(104.0), DISPLAY).unwrap();
    let mut now = Duration::ZERO;
    let place = Point::new(700.0, 400.0);
    hold(&mut projector, &mut now, place, 0.0, 20);
    for _ in 0..3 {
        now += FRAME;
        assert_eq!(projector.project(now, None, None), None);
    }
    let after = hold(&mut projector, &mut now, place, 100.0, 1)[0];
    assert!((after - place.y).abs() < 50.0, "jumped to {after:.0} pt");
}
