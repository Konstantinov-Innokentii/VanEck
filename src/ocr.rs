//! Reads the line of text closest to the gaze point.

use anyhow::Result;
use objc2::AllocAnyThread;
use objc2_core_foundation::CGRect;
use objc2_core_graphics::CGImage;
use objc2_foundation::{NSArray, NSDictionary, NSRange, NSString};
use objc2_vision::{
    VNImageRequestHandler, VNRecognizeTextRequest, VNRecognizedText, VNRequest,
    VNRequestTextRecognitionLevel,
};

use crate::eyes::ns_error;
use crate::geometry::Point;

/// Sides of an image where the window continues past the edge.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Cut {
    pub left: bool,
    pub right: bool,
    pub top: bool,
    pub bottom: bool,
}

/// The line closest to `gaze`, given in fractions of the image from its
/// top-left corner. Words cut by the image's edge are left out.
pub fn closest_line(image: &CGImage, gaze: Point, cut: Cut) -> Result<Option<String>> {
    let request = VNRecognizeTextRequest::new();
    request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
    let languages = ["en-US", "ru-RU"].map(NSString::from_str);
    request.setRecognitionLanguages(&NSArray::from_retained_slice(&languages));
    // Correction rewrites identifiers and quotes that must match exactly.
    request.setUsesLanguageCorrection(false);
    let handler = unsafe {
        VNImageRequestHandler::initWithCGImage_options(
            VNImageRequestHandler::alloc(),
            image,
            &NSDictionary::new(),
        )
    };
    let request_list: [&VNRequest; 1] = [&request];
    handler
        .performRequests_error(&NSArray::from_slice(&request_list))
        .map_err(|e| ns_error("Vision could not read the text", &e))?;

    let aspect = CGImage::width(Some(image)) as f64 / CGImage::height(Some(image)) as f64;
    let lines = request.results().map(|r| r.to_vec()).unwrap_or_default();
    let closest = lines
        .iter()
        .map(|line| (line, unsafe { line.boundingBox() }))
        .filter(|(_, area)| !is_sliced(*area, cut))
        .min_by(|(_, a), (_, b)| distance(*a, gaze, aspect).total_cmp(&distance(*b, gaze, aspect)));
    Ok(closest
        .and_then(|(line, area)| Some((line.topCandidates(1).firstObject()?, area)))
        .map(|(text, area)| whole_words(&text, area.size.width, cut))
        .filter(|text| !text.is_empty()))
}

/// Vision measures from the bottom-left corner.
fn distance(area: CGRect, gaze: Point, aspect: f64) -> f64 {
    let y = 1.0 - gaze.y;
    let outside = |v: f64, start: f64, length: f64| (start - v).max(v - start - length).max(0.0);
    let dx = outside(gaze.x, area.origin.x, area.size.width) * aspect;
    let dy = outside(y, area.origin.y, area.size.height);
    dx.hypot(dy)
}

/// Whether the top or bottom of the line may be missing.
fn is_sliced(area: CGRect, cut: Cut) -> bool {
    const MARGIN: f64 = 0.01;
    (cut.bottom && area.origin.y < MARGIN)
        || (cut.top && area.origin.y + area.size.height > 1.0 - MARGIN)
}

/// Drops the first and last word where the image's edge may have cut them.
fn whole_words(text: &VNRecognizedText, width: f64, cut: Cut) -> String {
    let string = text.string().to_string();
    // A letter cut to a sliver is not recognised at all, so a word that ends
    // within one letter of the edge may be missing its end.
    let letter = 1.2 * width / string.chars().count().max(1) as f64;
    let area = |start: usize, end: usize| {
        let utf16 = |s: &str| s.encode_utf16().count();
        let range = NSRange::new(utf16(&string[..start]), utf16(&string[start..end]));
        // A word Vision cannot place is kept: matching will sort it out.
        let place = unsafe { text.boundingBoxForRange_error(range) };
        place.ok().map(|area| unsafe { area.boundingBox() })
    };
    let mut left = string.as_str();
    if cut.left {
        let word = left.split(char::is_whitespace).next().unwrap_or("");
        if area(0, word.len()).is_some_and(|a| a.origin.x < letter) {
            left = &left[word.len()..];
        }
    }
    if cut.right {
        let word = left.rsplit(char::is_whitespace).next().unwrap_or("");
        let right = area(string.len() - word.len(), string.len());
        if right.is_some_and(|a| a.origin.x + a.size.width > 1.0 - letter) {
            left = &left[..left.len() - word.len()];
        }
    }
    left.trim().to_owned()
}
