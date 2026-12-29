//! 3D geometry of the lid.
//!
//! The camera and the display are both fixed to the lid, so in the camera's own
//! frame the display never moves; tilting the lid moves the user's eyes instead.
//!
//! Camera frame, in millimetres: origin at the lens, `x` to the right in the
//! unmirrored image (the user's left), `y` down the lid, `z` out of the lid
//! towards the user. The display is the plane `z = 0`.

use serde::{Deserialize, Serialize};

/// Average adult distance between pupils.
const PUPIL_DISTANCE_MM: f64 = 63.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    pub fn distance(self, other: Point) -> f64 {
        (self.x - other.x).hypot(self.y - other.y)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Vec3 {
    pub fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    fn dot(self, o: Vec3) -> f64 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }

    fn cross(self, o: Vec3) -> Vec3 {
        Vec3::new(
            self.y * o.z - self.z * o.y,
            self.z * o.x - self.x * o.z,
            self.x * o.y - self.y * o.x,
        )
    }

    fn add_scaled(self, o: Vec3, k: f64) -> Vec3 {
        Vec3::new(self.x + o.x * k, self.y + o.y * k, self.z + o.z * k)
    }

    fn unit(self) -> Vec3 {
        let length = self.dot(self).sqrt();
        Vec3::new(self.x / length, self.y / length, self.z / length)
    }

    /// Applies the smallest rotation that takes unit vector `from` to unit vector `to`.
    fn rotated(self, from: Vec3, to: Vec3) -> Vec3 {
        let axis = from.cross(to);
        let once = axis.cross(self);
        self.add_scaled(once, 1.0)
            .add_scaled(axis.cross(once), 1.0 / (1.0 + from.dot(to)))
    }
}

/// What one camera frame says about the eyes. Lengths are fractions of the
/// image width, so they do not depend on the camera resolution.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Observation {
    /// Midpoint between the pupils, measured from the image centre.
    pub midpoint: Point,
    /// Distance between the pupils as if the face pointed at the camera.
    pub pupil_distance: f64,
    /// Gaze direction relative to the line from the eyes to the camera, as the
    /// tangents of the angles towards image right and image bottom.
    pub gaze: Point,
}

impl Observation {
    pub(crate) fn mm_per_unit(&self) -> f64 {
        PUPIL_DISTANCE_MM / self.pupil_distance
    }

    /// Position between the eyes in the camera frame. `focal` is the focal
    /// length as a fraction of the image width.
    pub fn eye(&self, focal: f64) -> Vec3 {
        let mm = self.mm_per_unit();
        Vec3::new(self.midpoint.x * mm, self.midpoint.y * mm, focal * mm)
    }
}

/// Where the line of sight crosses the display plane.
pub fn hit(eye: Vec3, gaze: Point) -> Option<Vec3> {
    let direction = Vec3::new(gaze.x, gaze.y, -1.0).rotated(TOWARDS_CAMERA, camera_from(eye));
    // Looking along the display or away from it never reaches the display.
    if direction.z > -0.05 {
        return None;
    }
    Some(eye.add_scaled(direction, -eye.z / direction.z))
}

/// The inverse of [`hit`]: the gaze that would land on `target`.
pub fn aim(eye: Vec3, target: Vec3) -> Point {
    let direction = target
        .add_scaled(eye, -1.0)
        .rotated(camera_from(eye), TOWARDS_CAMERA);
    Point::new(direction.x / -direction.z, direction.y / -direction.z)
}

const TOWARDS_CAMERA: Vec3 = Vec3 {
    x: 0.0,
    y: 0.0,
    z: -1.0,
};

fn camera_from(eye: Vec3) -> Vec3 {
    Vec3::new(-eye.x, -eye.y, -eye.z).unit()
}

/// The built-in display and where the camera and hinge sit relative to it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Display {
    /// Size in points.
    pub size: Point,
    /// Size in millimetres.
    pub size_mm: Point,
    /// Camera position in millimetres from the display's top-left corner.
    pub camera_mm: Point,
}

impl Display {
    /// Strip of lid between the bottom of the display and the hinge axis.
    const CHIN_MM: f64 = 15.0;

    /// Converts a point on the display (from its top-left corner) to the camera frame.
    pub fn to_camera(&self, point: Point) -> Vec3 {
        Vec3::new(
            self.camera_mm.x - point.x * self.size_mm.x / self.size.x,
            point.y * self.size_mm.y / self.size.y - self.camera_mm.y,
            0.0,
        )
    }

    pub fn from_camera(&self, v: Vec3) -> Point {
        Point::new(
            (self.camera_mm.x - v.x) * self.size.x / self.size_mm.x,
            (v.y + self.camera_mm.y) * self.size.y / self.size_mm.y,
        )
    }

    pub fn mm_per_point(&self) -> f64 {
        self.size_mm.x / self.size.x
    }

    /// Distance along the lid from the hinge up to the camera.
    pub fn hinge_to_camera_mm(&self) -> f64 {
        self.size_mm.y - self.camera_mm.y + Self::CHIN_MM
    }
}
