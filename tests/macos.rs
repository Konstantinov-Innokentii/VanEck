//! VanEck on top of the real Apple Vision, Core ML, and hinge sensor.
//! Run `./build.sh model` once first.
//!
//! `collins.jpg` is NASA's portrait of Eileen Collins, looking into the lens.
//! `ermine.jpg` is Leonardo's "Lady with an Ermine", looking to image right.
//! Both are in the public domain.

use std::path::Path;
use std::ptr::NonNull;

use vaneck::eyes::EyeTracker;
use vaneck::geometry::{Observation, Point, Vec3, hit};
use vaneck::lid::LidSensor;
use vaneck::ocr::{Cut, closest_line};
use vaneck::screen::{AREA, Window, crop};
use objc2::rc::Retained;
use objc2_app_kit::{
    NSBitmapImageRep, NSFont, NSFontAttributeName, NSGraphicsContext, NSImageRep, NSStringDrawing,
};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGBitmapContextCreate, CGColorSpace, CGContext, CGImage};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferCreate, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
    kCVPixelFormatType_32BGRA,
};
use objc2_foundation::{NSDictionary, NSString};

/// Little-endian BGRA with the alpha byte ignored.
const BGRX: u32 = 2 << 12 | 6;

fn tracker() -> EyeTracker {
    let model = Path::new(env!("CARGO_MANIFEST_DIR")).join("build/Gaze.mlmodelc");
    assert!(model.exists(), "run ./build.sh model first");
    EyeTracker::new(&model).unwrap()
}

fn load(name: &str) -> CFRetained<CGImage> {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    let file = NSImageRep::imageRepWithContentsOfFile(&NSString::from_str(&path)).unwrap();
    let file = file.downcast::<NSBitmapImageRep>().unwrap();
    file.CGImage().unwrap().into()
}

/// A camera frame showing the part of `image` that starts at `offset`.
fn frame(
    image: &CGImage,
    offset: Point,
    width: usize,
    height: usize,
    mirrored: bool,
) -> CFRetained<CVPixelBuffer> {
    let mut buffer = std::ptr::null_mut();
    unsafe {
        let made = CVPixelBufferCreate(
            None,
            width,
            height,
            kCVPixelFormatType_32BGRA,
            None,
            NonNull::from(&mut buffer),
        );
        assert_eq!(made, 0);
        let buffer = CFRetained::from_raw(NonNull::new(buffer).unwrap());
        CVPixelBufferLockBaseAddress(&buffer, CVPixelBufferLockFlags(0));
        let context = CGBitmapContextCreate(
            CVPixelBufferGetBaseAddress(&buffer),
            width,
            height,
            8,
            CVPixelBufferGetBytesPerRow(&buffer),
            CGColorSpace::new_device_rgb().as_deref(),
            BGRX,
        );
        let context = context.as_deref();
        if mirrored {
            CGContext::translate_ctm(context, width as f64, 0.0);
            CGContext::scale_ctm(context, -1.0, 1.0);
        }
        let size = CGSize::new(
            CGImage::width(Some(image)) as f64,
            CGImage::height(Some(image)) as f64,
        );
        let origin = CGPoint::new(-offset.x, height as f64 - size.height + offset.y);
        CGContext::draw_image(context, CGRect::new(origin, size), Some(image));
        CVPixelBufferUnlockBaseAddress(&buffer, CVPixelBufferLockFlags(0));
        buffer
    }
}

fn whole(image: &CGImage, mirrored: bool) -> CFRetained<CVPixelBuffer> {
    let (width, height) = (CGImage::width(Some(image)), CGImage::height(Some(image)));
    frame(image, Point::default(), width, height, mirrored)
}

/// Where an uncalibrated look lands, from the camera, for a typical focal length.
fn landing(eyes: &Observation) -> Vec3 {
    hit(eyes.eye(0.741), eyes.gaze).expect("looks at the display")
}

#[test]
fn a_look_into_the_lens_stays_at_the_lens_when_the_lid_tilts() {
    // Tilting the lid moves the face up or down the frame. Her eyes go from 22
    // degrees above the camera's axis to 12 below it; taking gaze relative to
    // the axis instead of the eyes would move the result by 40 cm.
    let image = load("collins.jpg");
    let tracker = tracker();
    let landed = [0.0, 150.0, 300.0].map(|down| {
        let buffer = frame(&image, Point::new(0.0, -down), 512, 640, false);
        landing(&tracker.observe(&buffer).unwrap().expect("two eyes"))
    });
    for at in landed {
        // The few degrees left over are what calibration removes.
        assert!(at.x.hypot(at.y) < 90.0, "{landed:?}");
        assert!((at.y - landed[0].y).abs() < 40.0, "{landed:?}");
    }
}

#[test]
fn averted_eyes_give_an_averted_gaze_on_the_right_side() {
    let image = load("ermine.jpg");
    let tracker = tracker();
    let gaze = |mirrored| {
        tracker
            .observe(&whole(&image, mirrored))
            .unwrap()
            .expect("two eyes")
            .gaze
    };
    let (right, left) = (gaze(false), gaze(true));
    // Around 28 degrees either way.
    assert!((0.35..0.75).contains(&right.x), "{right:?}");
    assert!((-0.75..-0.35).contains(&left.x), "{left:?}");
}

#[test]
fn one_visible_eye_or_no_face_gives_no_observation() {
    let image = load("collins.jpg");
    let tracker = tracker();
    // The frame starts between the eyes, then below the face.
    let one_eye = frame(&image, Point::new(228.0, 0.0), 284, 512, false);
    assert_eq!(tracker.observe(&one_eye).unwrap(), None);
    let no_face = frame(&image, Point::new(0.0, 250.0), 512, 262, false);
    assert_eq!(tracker.observe(&no_face).unwrap(), None);
}

#[test]
fn the_hinge_sensor_reports_a_plausible_angle() {
    // Desktops and some older MacBooks have no sensor.
    if let Some(sensor) = LidSensor::open() {
        let degrees = sensor.degrees().unwrap();
        assert!((0.0..=190.0).contains(&degrees), "{degrees}");
    }
}

/// Black 13 pt text on white, one line every 20 pt, at Retina scale.
fn page(lines: &[&str], width: f64) -> CFRetained<CGImage> {
    let size = CGSize::new(width, lines.len() as f64 * 20.0 + 10.0);
    let (columns, rows) = ((size.width * 2.0) as usize, (size.height * 2.0) as usize);
    let context = unsafe {
        CGBitmapContextCreate(
            std::ptr::null_mut(),
            columns,
            rows,
            8,
            0,
            CGColorSpace::new_device_rgb().as_deref(),
            BGRX,
        )
    }
    .unwrap();
    CGContext::set_rgb_fill_color(Some(&context), 1.0, 1.0, 1.0, 1.0);
    CGContext::fill_rect(
        Some(&context),
        CGRect::new(CGPoint::ZERO, CGSize::new(columns as f64, rows as f64)),
    );
    CGContext::scale_ctm(Some(&context), 2.0, 2.0);
    let graphics = NSGraphicsContext::graphicsContextWithCGContext_flipped(&context, false);
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&graphics));
    let font: Retained<NSFont> = NSFont::systemFontOfSize(13.0);
    let attributes = NSDictionary::from_slices(
        &[unsafe { NSFontAttributeName }],
        &[&**font as &objc2::runtime::AnyObject],
    );
    for (row, line) in lines.iter().enumerate() {
        let from_top = (row + 1) as f64 * 20.0;
        let at = CGPoint::new(8.0, size.height - from_top);
        unsafe { NSString::from_str(line).drawAtPoint_withAttributes(at, Some(&attributes)) };
    }
    NSGraphicsContext::restoreGraphicsState_class();
    objc2_core_graphics::CGBitmapContextCreateImage(Some(&context)).unwrap()
}

#[test]
fn the_line_closest_to_the_gaze_is_read_in_english_and_russian() {
    let lines = [
        "VanEck records the last prompt separately.",
        "Камера находит оба глаза пользователя.",
        "let angle = sensor.degrees().unwrap_or(90.0);",
    ];
    let page = page(&lines, 400.0);
    let read = |y: f64| {
        closest_line(&page, Point::new(0.3, y), Cut::default())
            .unwrap()
            .unwrap()
    };
    assert_eq!(read(0.2), lines[0]);
    assert_eq!(read(0.5), lines[1]);
    assert_eq!(read(0.95), lines[2]);
}

#[test]
fn words_cut_by_the_right_edge_are_left_out() {
    // 200 pt is narrower than the line, so its last visible word is cut.
    let page = page(
        &["The same recognised line can appear in two separate chats"],
        200.0,
    );
    let at = Point::new(0.5, 0.5);
    let cut = Cut {
        right: true,
        ..Cut::default()
    };
    let line = closest_line(&page, at, cut).unwrap().unwrap();
    assert!(
        "The same recognised line can appear in two separate chats".contains(&format!("{line} ")),
        "{line}"
    );
    assert!(line.starts_with("The same recognised"), "{line}");
}

#[test]
fn an_empty_area_has_no_line() {
    assert_eq!(
        closest_line(&page(&[" "], 200.0), Point::new(0.5, 0.5), Cut::default()).unwrap(),
        None
    );
}

#[test]
fn the_captured_area_is_centred_on_the_gaze_and_stays_inside_the_window() {
    let window = Window {
        id: 1,
        frame: CGRect::new(CGPoint::new(100.0, 50.0), CGSize::new(1000.0, 600.0)),
        covers: vec![CGRect::new(
            CGPoint::new(800.0, 400.0),
            CGSize::new(200.0, 100.0),
        )],
    };

    let middle = crop(&window, Point::new(600.0, 350.0)).unwrap();
    assert_eq!(middle.area, CGRect::new(CGPoint::new(240.0, 205.0), AREA));
    assert_eq!(middle.gaze, Point::new(0.5, 0.5));
    assert_eq!(
        middle.cut,
        Cut {
            left: true,
            right: true,
            top: true,
            bottom: true
        }
    );

    let corner = crop(&window, Point::new(110.0, 60.0)).unwrap();
    assert_eq!(
        corner.area,
        CGRect::new(CGPoint::ZERO, CGSize::new(270.0, 105.0))
    );
    assert_eq!(
        corner.cut,
        Cut {
            left: false,
            right: true,
            top: false,
            bottom: true
        }
    );

    assert_eq!(
        crop(&window, Point::new(50.0, 350.0)),
        None,
        "outside the window"
    );
    assert_eq!(
        crop(&window, Point::new(900.0, 450.0)),
        None,
        "on a panel in front of the window"
    );
}
