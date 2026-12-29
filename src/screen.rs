//! Finds the active window and captures the part of it around the gaze point.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use block2::RcBlock;
use objc2::AllocAnyThread;
use objc2::rc::Retained;
use objc2_core_foundation::{
    CFDictionary, CFNumber, CFRetained, CFString, CFType, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    CGImage, CGRectContainsPoint, CGRectContainsRect, CGRectMakeWithDictionaryRepresentation,
    CGWindowListCopyWindowInfo, CGWindowListOption, kCGWindowAlpha, kCGWindowBounds,
    kCGWindowLayer, kCGWindowNumber, kCGWindowOwnerPID,
};
use objc2_foundation::NSError;
use objc2_screen_capture_kit::{
    SCContentFilter, SCScreenshotManager, SCShareableContent, SCStreamConfiguration, SCWindow,
};

use crate::eyes::ns_error;
use crate::geometry::Point;
use crate::ocr::Cut;

/// Largest area read around the gaze point, in points.
pub const AREA: CGSize = CGSize {
    width: 520.0,
    height: 190.0,
};

/// A window on screen, in points from the main display's top-left corner.
#[derive(Clone, Debug, PartialEq)]
pub struct Window {
    pub id: u32,
    pub frame: CGRect,
    /// Panels, menus and other windows in front of it.
    pub covers: Vec<CGRect>,
}

/// The front window of the frontmost application, given its process id.
/// Gaze only falls on `display`.
pub fn active_window(application: i32, display: CGRect) -> Option<Window> {
    let options =
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    let windows = CGWindowListCopyWindowInfo(options, 0)?;
    // SAFETY: documented as an array of dictionaries with string keys.
    let windows = unsafe { windows.cast_unchecked::<CFDictionary<CFString, CFType>>() };
    // Listed from front to back.
    let mut covers = Vec::new();
    for window in windows.iter() {
        let Some(listed) = Listed::read(&window) else {
            continue;
        };
        let size = listed.frame.size;
        // Status bubbles and tooltips float above the window the user reads.
        let readable = size.width >= 120.0 && size.height >= 60.0;
        if listed.owner == i64::from(application) && listed.layer == 0 && readable {
            // The Dock and some utilities keep a see-through window over all of it.
            covers.retain(|&cover| !CGRectContainsRect(cover, display));
            return Some(Window {
                id: listed.id,
                frame: listed.frame,
                covers,
            });
        }
        // Up to the level of pop-up menus; the pointer is above that.
        if (0..=101).contains(&listed.layer) && listed.alpha > 0.0 {
            covers.push(listed.frame);
        }
    }
    None
}

/// One entry of the system's window list.
struct Listed {
    id: u32,
    owner: i64,
    layer: i64,
    alpha: f64,
    frame: CGRect,
}

impl Listed {
    fn read(window: &CFDictionary<CFString, CFType>) -> Option<Self> {
        let number = |key: &CFString| window.get(key)?.downcast::<CFNumber>().ok();
        // SAFETY: these keys are constants of the system.
        let (id, owner, layer, alpha, bounds) = unsafe {
            (
                kCGWindowNumber,
                kCGWindowOwnerPID,
                kCGWindowLayer,
                kCGWindowAlpha,
                kCGWindowBounds,
            )
        };
        let bounds: CFRetained<CFDictionary> = window.get(bounds)?.downcast().ok()?;
        let mut frame = CGRect::default();
        // SAFETY: `frame` is valid for writing.
        let known = unsafe { CGRectMakeWithDictionaryRepresentation(Some(&bounds), &mut frame) };
        known.then_some(Self {
            id: number(id)?.as_i64()? as u32,
            owner: number(owner)?.as_i64()?,
            layer: number(layer)?.as_i64()?,
            alpha: number(alpha)?.as_f64()?,
            frame,
        })
    }
}

/// The part of a window to read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Crop {
    /// In points from the window's top-left corner.
    pub area: CGRect,
    /// In fractions of the area.
    pub gaze: Point,
    pub cut: Cut,
}

/// The area around the gaze point, or none when the user looks outside the
/// window or at something in front of it.
pub fn crop(window: &Window, gaze: Point) -> Option<Crop> {
    let at = CGPoint::new(gaze.x, gaze.y);
    if window.covers.iter().any(|&c| CGRectContainsPoint(c, at)) {
        return None;
    }
    let size = window.frame.size;
    let (x, y) = (
        gaze.x - window.frame.origin.x,
        gaze.y - window.frame.origin.y,
    );
    if !(0.0..size.width).contains(&x) || !(0.0..size.height).contains(&y) {
        return None;
    }
    let (left, right) = (
        (x - AREA.width / 2.0).max(0.0),
        (x + AREA.width / 2.0).min(size.width),
    );
    let (top, bottom) = (
        (y - AREA.height / 2.0).max(0.0),
        (y + AREA.height / 2.0).min(size.height),
    );
    let (width, height) = (right - left, bottom - top);
    Some(Crop {
        area: CGRect::new(CGPoint::new(left, top), CGSize::new(width, height)),
        gaze: Point::new((x - left) / width, (y - top) / height),
        cut: Cut {
            left: left > 0.0,
            right: right < size.width,
            top: top > 0.0,
            bottom: bottom < size.height,
        },
    })
}

/// Captures windows, remembering the last one because looking it up is slow.
#[derive(Default)]
pub struct Capturer {
    window: Option<Retained<SCWindow>>,
}

impl Capturer {
    const TIMEOUT: Duration = Duration::from_secs(1);

    /// Blocks until the image arrives, so it must not run on the main thread.
    /// Returns none as soon as the image is no longer `wanted`.
    pub fn capture(
        &mut self,
        window: &Window,
        area: CGRect,
        scale: f64,
        wanted: &dyn Fn() -> bool,
    ) -> Result<Option<CFRetained<CGImage>>> {
        let known = self
            .window
            .take()
            .filter(|w| unsafe { w.windowID() } == window.id);
        let target = match known {
            Some(target) => target,
            None => match find(window.id, wanted)? {
                Some(target) => target,
                None => return Ok(None),
            },
        };
        let image = take(&target, area, scale, wanted)?;
        self.window = Some(target);
        Ok(image)
    }
}

fn find(id: u32, wanted: &dyn Fn() -> bool) -> Result<Option<Retained<SCWindow>>> {
    let content = wait(wanted, |done| {
        let block = RcBlock::new(
            move |content: *mut SCShareableContent, error: *mut NSError| {
                // SAFETY: the system passes a valid object or null.
                done(unsafe { Retained::retain(content) }, unsafe {
                    error.as_ref()
                });
            },
        );
        unsafe {
            SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
                true, true, &block,
            );
        }
    })?;
    let Some(content) = content else {
        return Ok(None);
    };
    let windows = unsafe { content.windows() };
    windows
        .iter()
        .find(|w| unsafe { w.windowID() } == id)
        .map(Some)
        .context("the active window is gone")
}

fn take(
    window: &SCWindow,
    area: CGRect,
    scale: f64,
    wanted: &dyn Fn() -> bool,
) -> Result<Option<CFRetained<CGImage>>> {
    if !wanted() {
        return Ok(None);
    }
    let filter = unsafe {
        SCContentFilter::initWithDesktopIndependentWindow(SCContentFilter::alloc(), window)
    };
    let configuration = unsafe {
        let configuration = SCStreamConfiguration::new();
        configuration.setSourceRect(area);
        configuration.setWidth((area.size.width * scale).round() as usize);
        configuration.setHeight((area.size.height * scale).round() as usize);
        configuration.setShowsCursor(false);
        configuration.setIgnoreShadowsSingleWindow(true);
        configuration
    };
    wait(wanted, |done| {
        let block = RcBlock::new(move |image: *mut CGImage, error: *mut NSError| {
            // SAFETY: the system passes a valid image or null.
            let image = std::ptr::NonNull::new(image).map(|i| unsafe { CFRetained::retain(i) });
            done(image, unsafe { error.as_ref() });
        });
        unsafe {
            SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(
                &filter,
                &configuration,
                Some(&block),
            );
        }
    })
}

/// Runs an asynchronous ScreenCaptureKit call, which has no way to cancel it, for
/// as long as its result is `wanted`.
fn wait<T: 'static>(
    wanted: &dyn Fn() -> bool,
    start: impl FnOnce(Box<dyn Fn(Option<T>, Option<&NSError>)>),
) -> Result<Option<T>> {
    /// Hands a result from the system's queue to this thread.
    struct Handoff<T>(T);
    // SAFETY: the sender gives the object up; reference counts are atomic.
    unsafe impl<T> Send for Handoff<T> {}

    let (send, receive) = mpsc::channel();
    start(Box::new(move |value, error| {
        let result = value.ok_or_else(|| match error {
            Some(error) => ns_error("ScreenCaptureKit failed", error),
            None => anyhow!("ScreenCaptureKit returned nothing"),
        });
        // The waiting thread may have given up.
        let _ = send.send(Handoff(result));
    }));
    let deadline = Instant::now() + Capturer::TIMEOUT;
    while Instant::now() < deadline {
        match receive.recv_timeout(Duration::from_millis(20)) {
            Ok(Handoff(result)) => return result.map(Some),
            Err(_) if !wanted() => return Ok(None),
            Err(_) => {}
        }
    }
    bail!("ScreenCaptureKit did not answer")
}
