//! Reads the text under the gaze point on a background thread.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::thread;
use std::time::Duration;

use anyhow::Result;
use objc2::rc::autoreleasepool;

use crate::attention::{Attention, Sample};
use crate::geometry::Point;
use crate::ocr::closest_line;
use crate::screen::{Capturer, Window, crop};

/// One look at the screen.
#[derive(Clone, Debug)]
pub struct Glance {
    pub at: Duration,
    pub epoch: u64,
    pub window: Window,
    /// In points from the main display's top-left corner.
    pub gaze: Point,
    /// Pixels per point.
    pub scale: f64,
}

pub struct Reader {
    glances: Sender<(u64, Glance)>,
    busy: Arc<AtomicBool>,
    /// Work started under an earlier number has been cancelled.
    current: Arc<AtomicU64>,
}

impl Reader {
    /// `on_error` is called on the reader's thread.
    pub fn new(
        attention: Arc<Attention>,
        on_error: impl Fn(anyhow::Error) + Send + 'static,
    ) -> Self {
        let (glances, inbox) = channel::<(u64, Glance)>();
        let busy = Arc::new(AtomicBool::new(false));
        let current = Arc::new(AtomicU64::new(0));
        let (done, latest) = (busy.clone(), current.clone());
        thread::spawn(move || {
            let mut capturer = Capturer::default();
            for (number, glance) in inbox {
                let is_current = || latest.load(Ordering::SeqCst) == number;
                match autoreleasepool(|_| read(&mut capturer, &glance, &is_current)) {
                    Ok(Some(line)) if is_current() => attention.record(Sample {
                        at: glance.at,
                        window: glance.window.id,
                        epoch: glance.epoch,
                        line,
                    }),
                    Err(error) if is_current() => on_error(error),
                    _ => {}
                }
                done.store(false, Ordering::SeqCst);
            }
        });
        Self {
            glances,
            busy,
            current,
        }
    }

    /// Logs the line under the gaze, unless the previous glance is still being read.
    pub fn read(&self, glance: Glance) {
        if !self.busy.swap(true, Ordering::SeqCst) {
            let number = self.current.load(Ordering::SeqCst);
            // The thread lives as long as the app.
            let _ = self.glances.send((number, glance));
        }
    }

    /// Drops whatever is being captured or recognised right now.
    pub fn cancel(&self) {
        self.current.fetch_add(1, Ordering::SeqCst);
    }
}

fn read(
    capturer: &mut Capturer,
    glance: &Glance,
    is_current: &dyn Fn() -> bool,
) -> Result<Option<String>> {
    let Some(crop) = crop(&glance.window, glance.gaze) else {
        return Ok(None);
    };
    match capturer.capture(&glance.window, crop.area, glance.scale, is_current)? {
        Some(image) if is_current() => closest_line(&image, crop.gaze, crop.cut),
        _ => Ok(None),
    }
}
