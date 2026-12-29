//! The red dot at the gaze point. Clicks go through it.

use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSScreen, NSScreenSaverWindowLevel, NSWindow,
    NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_quartz_core::{CALayer, CATransaction};

use crate::geometry::Point;

pub struct Dot {
    window: Retained<NSWindow>,
    layer: Retained<CALayer>,
}

impl Dot {
    const SIZE: f64 = 18.0;
    /// Bridges the time between camera frames.
    const GLIDE_SECONDS: f64 = 0.08;

    pub fn new(mtm: MainThreadMarker, screen: &NSScreen) -> Self {
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                screen.frame(),
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: `Retained` owns the window, so closing must not release it.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
        window.setHasShadow(false);
        window.setIgnoresMouseEvents(true);
        window.setLevel(NSScreenSaverWindowLevel);
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );

        let layer = CALayer::new();
        layer.setBounds(CGRect::new(
            CGPoint::ZERO,
            CGSize::new(Self::SIZE, Self::SIZE),
        ));
        layer.setCornerRadius(Self::SIZE / 2.0);
        layer.setBackgroundColor(Some(&NSColor::systemRedColor().CGColor()));
        layer.setBorderColor(Some(&NSColor::whiteColor().CGColor()));
        layer.setBorderWidth(1.5);
        layer.setOpacity(0.85);
        layer.setHidden(true);
        let view = window
            .contentView()
            .expect("a new window has a content view");
        view.setWantsLayer(true);
        if let Some(root) = view.layer() {
            root.addSublayer(&layer);
        }
        window.orderFrontRegardless();
        Self { window, layer }
    }

    /// Moves the dot, given in points from the display's top-left corner, or
    /// hides it when there is no gaze point.
    pub fn show(&self, gaze: Option<Point>) {
        let Some(gaze) = gaze else {
            self.layer.setHidden(true);
            return;
        };
        CATransaction::begin();
        // Appear in place instead of gliding over from where gaze was lost.
        CATransaction::setAnimationDuration(Self::GLIDE_SECONDS);
        CATransaction::setDisableActions(self.layer.isHidden());
        let height = self.window.frame().size.height;
        self.layer
            .setPosition(CGPoint::new(gaze.x, height - gaze.y));
        self.layer.setHidden(false);
        CATransaction::commit();
    }
}

impl Drop for Dot {
    fn drop(&mut self) {
        self.window.close();
    }
}
