//! From a camera frame to an [`Observation`]: Apple Vision finds both eyes and
//! the Screen Eye Tracking network rebuilds them as 3D models.

use std::ops::Range;
use std::path::Path;

use anyhow::{Context, Result, anyhow, ensure};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AllocAnyThread, msg_send};
use objc2_core_foundation::{CGPoint, CGSize};
use objc2_core_ml::{
    MLComputeUnits, MLDictionaryFeatureProvider, MLFeatureProvider, MLFeatureValue, MLModel,
    MLModelConfiguration, MLMultiArray, MLMultiArrayDataType,
};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetHeight, CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
    kCVPixelFormatType_32BGRA,
};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSNumber, NSString, NSURL};
use objc2_vision::{
    VNDetectFaceLandmarksRequest, VNDetectFaceRectanglesRequest, VNFaceLandmarkRegion2D,
    VNFaceObservation, VNImageRequestHandler, VNRequest,
};

use crate::geometry::{Observation, Point};

/// Side of the square image the network takes.
const SIDE: usize = 160;
/// Width of that image in pupil distances; the network was trained on crops
/// about as wide as the face.
const FACE_WIDTHS: f64 = 2.5;
/// Points per eye in the network's output.
const EYE_POINTS: usize = 481;

pub struct EyeTracker {
    faces: Retained<VNDetectFaceRectanglesRequest>,
    landmarks: Retained<VNDetectFaceLandmarksRequest>,
    network: Network,
}

// SAFETY: Vision requests and Core ML models may move between threads as long as
// one uses them at a time; the tracker is neither `Clone` nor `Sync`.
unsafe impl Send for EyeTracker {}

/// Both eyes in the camera image, in pixels from its top-left corner.
#[derive(Clone, Copy, Debug)]
struct Eyes {
    pupils: [Point; 2],
    /// How far the face is turned sideways, in radians.
    yaw: f64,
}

impl EyeTracker {
    /// `model` is the compiled `.mlmodelc` folder.
    pub fn new(model: &Path) -> Result<Self> {
        let (faces, landmarks) = unsafe {
            (
                VNDetectFaceRectanglesRequest::new(),
                VNDetectFaceLandmarksRequest::new(),
            )
        };
        // Revision 3 reports the head pose as continuous angles.
        unsafe { faces.setRevision(3) };
        Ok(Self {
            faces,
            landmarks,
            network: Network::load(model)?,
        })
    }

    /// Returns none unless both eyes are open and inside the frame.
    pub fn observe(&self, frame: &CVPixelBuffer) -> Result<Option<Observation>> {
        let image = Pixels::lock(frame)?;
        let Some(eyes) = self.find_eyes(frame, image.width, image.height)? else {
            return Ok(None);
        };
        let [a, b] = eyes.pupils;
        let middle = Point::new((a.x + b.x) / 2.0, (a.y + b.y) / 2.0);
        // Turning the head brings the pupils closer together in the image.
        let distance = a.distance(b) / eyes.yaw.cos().max(0.5);
        let Some(gaze) = self.network.gaze(&image, middle, distance * FACE_WIDTHS)? else {
            return Ok(None);
        };
        let width = image.width as f64;
        Ok(Some(Observation {
            midpoint: Point::new(
                (middle.x - width / 2.0) / width,
                (middle.y - image.height as f64 / 2.0) / width,
            ),
            pupil_distance: distance / width,
            gaze,
        }))
    }

    fn find_eyes(
        &self,
        frame: &CVPixelBuffer,
        width: usize,
        height: usize,
    ) -> Result<Option<Eyes>> {
        let options = NSDictionary::new();
        let handler = unsafe {
            VNImageRequestHandler::initWithCVPixelBuffer_options(
                VNImageRequestHandler::alloc(),
                frame,
                &options,
            )
        };
        let perform = |request: &VNRequest| {
            handler
                .performRequests_error(&NSArray::from_slice(&[request]))
                .map_err(|e| ns_error("Vision could not process the frame", &e))
        };
        perform(&self.faces)?;
        let faces = unsafe { self.faces.results() }
            .map(|f| f.to_vec())
            .unwrap_or_default();
        // The user is the nearest person.
        let area = |face: &VNFaceObservation| {
            let size = unsafe { face.boundingBox() }.size;
            size.width * size.height
        };
        let Some(face) = faces.into_iter().max_by(|a, b| area(a).total_cmp(&area(b))) else {
            return Ok(None);
        };
        look_at_face(&self.landmarks, &face);
        perform(&self.landmarks)?;
        let found = unsafe { self.landmarks.results() }.and_then(|f| f.firstObject());
        let Some(marks) = found.and_then(|f| unsafe { f.landmarks() }) else {
            return Ok(None);
        };

        let size = CGSize::new(width as f64, height as f64);
        let eye = |outline: Option<Retained<VNFaceLandmarkRegion2D>>,
                   pupil: Option<Retained<VNFaceLandmarkRegion2D>>| {
            let outline = points(outline.as_deref()?, size);
            let inside =
                |p: &Point| (0.0..size.width).contains(&p.x) && (0.0..size.height).contains(&p.y);
            let visible = outline.iter().all(inside) && is_open(&outline);
            let pupil = points(pupil.as_deref()?, size);
            visible.then(|| pupil.first().copied()).flatten()
        };
        let (left, right) = unsafe {
            (
                eye(marks.leftEye(), marks.leftPupil()),
                eye(marks.rightEye(), marks.rightPupil()),
            )
        };
        let yaw = unsafe { face.yaw() }.map_or(0.0, |yaw| yaw.as_f64());
        Ok(left.zip(right).map(|(left, right)| Eyes {
            pupils: [left, right],
            yaw,
        }))
    }
}

/// Limits landmark detection to `face`. The bindings leave this protocol setter out.
fn look_at_face(request: &VNDetectFaceLandmarksRequest, face: &VNFaceObservation) {
    let faces = NSArray::from_slice(&[face]);
    // SAFETY: the request conforms to `VNFaceObservationAccepting`, which has
    // this property with this type.
    unsafe { msg_send![request, setInputFaceObservations: &*faces] }
}

/// Landmark points with `y` going down, as in the pixel data.
fn points(region: &VNFaceLandmarkRegion2D, image: CGSize) -> Vec<Point> {
    // SAFETY: the region owns `pointCount` points and outlives the slice.
    let points: &[CGPoint] = unsafe {
        std::slice::from_raw_parts(
            region.pointsInImageOfSize(image).as_ptr(),
            region.pointCount(),
        )
    };
    points
        .iter()
        .map(|p| Point::new(p.x, image.height - p.y))
        .collect()
}

/// Whether the eyelids are apart: compares the area inside them to their width.
fn is_open(outline: &[Point]) -> bool {
    const LEAST: f64 = 0.07;
    let next = outline.iter().cycle().skip(1);
    let area: f64 = outline
        .iter()
        .zip(next)
        .map(|(a, b)| a.x * b.y - b.x * a.y)
        .sum();
    let width = outline
        .iter()
        .flat_map(|a| outline.iter().map(|b| a.distance(*b)))
        .fold(0.0, f64::max);
    width > 0.0 && area.abs() / 2.0 / (width * width) >= LEAST
}

/// A locked BGRA camera frame.
struct Pixels<'a> {
    buffer: &'a CVPixelBuffer,
    data: &'a [u8],
    stride: usize,
    width: usize,
    height: usize,
}

impl<'a> Pixels<'a> {
    fn lock(buffer: &'a CVPixelBuffer) -> Result<Self> {
        ensure!(
            CVPixelBufferGetPixelFormatType(buffer) == kCVPixelFormatType_32BGRA,
            "the camera frame is not BGRA"
        );
        let status =
            unsafe { CVPixelBufferLockBaseAddress(buffer, CVPixelBufferLockFlags::ReadOnly) };
        ensure!(status == 0, "could not lock the camera frame ({status})");
        let (stride, height) = (
            CVPixelBufferGetBytesPerRow(buffer),
            CVPixelBufferGetHeight(buffer),
        );
        // SAFETY: the buffer stays locked, and so mapped, until `drop`.
        let data = unsafe {
            let base = CVPixelBufferGetBaseAddress(buffer).cast::<u8>();
            std::slice::from_raw_parts(base, stride * height)
        };
        Ok(Self {
            buffer,
            data,
            stride,
            width: CVPixelBufferGetWidth(buffer),
            height,
        })
    }

    /// One colour (0 red, 1 green, 2 blue) between pixels; black outside.
    fn sample(&self, x: f64, y: f64, colour: usize) -> f32 {
        let (left, top) = (x.floor(), y.floor());
        let (fx, fy) = ((x - left) as f32, (y - top) as f32);
        let at = |x: f64, y: f64| {
            if x < 0.0 || y < 0.0 || x >= self.width as f64 || y >= self.height as f64 {
                return 0.0;
            }
            f32::from(self.data[y as usize * self.stride + x as usize * 4 + 2 - colour])
        };
        let above = at(left, top) * (1.0 - fx) + at(left + 1.0, top) * fx;
        let below = at(left, top + 1.0) * (1.0 - fx) + at(left + 1.0, top + 1.0) * fx;
        above * (1.0 - fy) + below * fy
    }
}

impl Drop for Pixels<'_> {
    fn drop(&mut self) {
        unsafe { CVPixelBufferUnlockBaseAddress(self.buffer, CVPixelBufferLockFlags::ReadOnly) };
    }
}

struct Network {
    model: Retained<MLModel>,
    input: Retained<MLMultiArray>,
}

impl Network {
    fn load(model: &Path) -> Result<Self> {
        let path = model
            .to_str()
            .context("the model path is not valid Unicode")?;
        let url = NSURL::fileURLWithPath(&NSString::from_str(path));
        let configuration = unsafe { MLModelConfiguration::new() };
        // Leaves the GPU to the apps the user is working in.
        unsafe { configuration.setComputeUnits(MLComputeUnits::CPUAndNeuralEngine) };
        let model =
            unsafe { MLModel::modelWithContentsOfURL_configuration_error(&url, &configuration) }
                .map_err(|e| ns_error("could not load the gaze model", &e))?;
        let shape = [1, 3, SIDE, SIDE].map(NSNumber::new_usize);
        let input = unsafe {
            MLMultiArray::initWithShape_dataType_error(
                MLMultiArray::alloc(),
                &NSArray::from_retained_slice(&shape),
                MLMultiArrayDataType::Float32,
            )
        }
        .map_err(|e| ns_error("could not allocate the model input", &e))?;
        Ok(Self { model, input })
    }

    /// Runs the network on a square of the image and averages both eyes.
    fn gaze(&self, image: &Pixels, centre: Point, side: f64) -> Result<Option<Point>> {
        self.fill(image, centre, side);
        let points = self.predict()?;
        let [a, b] = [0..EYE_POINTS, EYE_POINTS..2 * EYE_POINTS].map(|eye| direction(&points[eye]));
        Ok(a.zip(b)
            .map(|(a, b)| Point::new((a.x + b.x) / 2.0, (a.y + b.y) / 2.0)))
    }

    #[expect(
        deprecated,
        reason = "the replacement only wraps the same pointer in a block"
    )]
    fn fill(&self, image: &Pixels, centre: Point, side: f64) {
        // SAFETY: a contiguous Float32 array of exactly this many elements,
        // which nothing else uses while `self` is borrowed on this thread.
        let input = unsafe {
            let data = self.input.dataPointer().cast::<f32>().as_ptr();
            std::slice::from_raw_parts_mut(data, 3 * SIDE * SIDE)
        };
        let scale = side / SIDE as f64;
        let origin = Point::new(centre.x - side / 2.0, centre.y - side / 2.0);
        for (index, value) in input.iter_mut().enumerate() {
            let (colour, pixel) = (index / (SIDE * SIDE), index % (SIDE * SIDE));
            let x = origin.x + (pixel % SIDE) as f64 * scale;
            let y = origin.y + (pixel / SIDE) as f64 * scale;
            *value = image.sample(x, y, colour) / 127.5 - 1.0;
        }
    }

    #[expect(
        deprecated,
        reason = "the replacement only wraps the same pointer in a block"
    )]
    fn predict(&self) -> Result<Vec<[f32; 3]>> {
        let features = unsafe {
            let value = MLFeatureValue::featureValueWithMultiArray(&self.input);
            let value: &AnyObject = &value;
            let values = NSDictionary::from_slices(&[&*NSString::from_str("input")], &[value]);
            MLDictionaryFeatureProvider::initWithDictionary_error(
                MLDictionaryFeatureProvider::alloc(),
                &values,
            )
        }
        .map_err(|e| ns_error("could not prepare the model input", &e))?;
        let output = unsafe {
            self.model
                .predictionFromFeatures_error(ProtocolObject::from_ref(&*features))
        }
        .map_err(|e| ns_error("the gaze model failed", &e))?;
        let vertices = unsafe { output.featureValueForName(&NSString::from_str("Identity")) }
            .and_then(|value| unsafe { value.multiArrayValue() })
            .context("the gaze model returned no eye models")?;
        unsafe {
            ensure!(
                vertices.dataType() == MLMultiArrayDataType::Float32
                    && vertices.count() as usize == 2 * EYE_POINTS * 3,
                "the gaze model returned an unexpected shape"
            );
            let strides = vertices.strides();
            let stride = |axis| strides.objectAtIndex(axis).as_usize();
            let data = vertices.dataPointer().cast::<f32>().as_ptr();
            // SAFETY: indexes stay inside the checked 1 × 962 × 3 shape.
            let value = |point: usize, axis: usize| *data.add(point * stride(1) + axis * stride(2));
            Ok((0..2 * EYE_POINTS)
                .map(|point| [0, 1, 2].map(|axis| value(point, axis)))
                .collect())
        }
    }
}

/// Gaze of one eye model, as tangents towards image right and image bottom.
fn direction(eye: &[[f32; 3]]) -> Option<Point> {
    /// Points around the back of the eyeball, whose centre is the eye's centre.
    const BACK: Range<usize> = 0..32;
    const IRIS: [usize; 8] = [248, 252, 224, 228, 232, 236, 240, 244];

    let mean = |points: &mut dyn Iterator<Item = usize>, axis: usize| {
        let values: Vec<f64> = points.map(|i| f64::from(eye[i][axis])).collect();
        values.iter().sum::<f64>() / values.len() as f64
    };
    let extent = |axis: usize| {
        let values = eye.iter().map(|p| f64::from(p[axis]));
        let (low, high) = values.fold((f64::MAX, f64::MIN), |(l, h), v| (l.min(v), h.max(v)));
        high - low
    };
    // The network stretches depth by up to six times, and most when the user
    // looks straight ahead. An eyeball is round, so its own extent undoes that.
    let round = (extent(0) + extent(1)) / 2.0;
    let offset =
        [0, 1, 2].map(|axis| mean(&mut IRIS.into_iter(), axis) - mean(&mut BACK.clone(), axis));
    let depth = -offset[2] * round / extent(2);
    (depth.is_finite() && depth > 0.0).then(|| Point::new(offset[0] / depth, offset[1] / depth))
}

pub(crate) fn ns_error(what: &str, error: &NSError) -> anyhow::Error {
    anyhow!("{what}: {}", error.localizedDescription())
}
