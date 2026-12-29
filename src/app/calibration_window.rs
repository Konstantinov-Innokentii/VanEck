//! The full-screen calibration window: an introduction, one target after
//! another, a few lines of text, and the result.

use std::cell::Cell;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAppearanceCustomization, NSApplication, NSBackingStoreType, NSButton, NSColor, NSControlSize,
    NSCursor, NSEvent, NSFont, NSFontTextStyleBody, NSFontTextStyleLargeTitle, NSLayoutAttribute,
    NSPopUpMenuWindowLevel, NSScreen, NSStackView, NSTextAlignment, NSTextField,
    NSUserInterfaceLayoutOrientation, NSView, NSWindow, NSWindowCollectionBehavior,
    NSWindowStyleMask, NSWorkspace,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::CGPath;
use objc2_foundation::{NSArray, NSDictionary, NSString};
use objc2_quartz_core::{CABasicAnimation, CAMediaTiming, CAShapeLayer, CATransaction};

use crate::geometry::Point;

define_class!(
    // SAFETY: NSWindow allows subclassing; both overrides keep its contract.
    #[unsafe(super(NSWindow))]
    #[thread_kind = MainThreadOnly]
    #[name = "VanEckCalibrationWindow"]
    #[ivars = Cell<Option<Sel>>]
    struct KeyWindow;

    impl KeyWindow {
        /// Borderless windows refuse the keyboard by default.
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            const ESCAPE: u16 = 53;
            if event.keyCode() == ESCAPE {
                let app = NSApplication::sharedApplication(self.mtm());
                if let Some(cancel) = self.ivars().get() {
                    // Without a target the action goes to the app's delegate.
                    unsafe { app.sendAction_to_from(cancel, None, Some(self)) };
                }
            }
        }
    }
);

/// A button and the delegate method it calls.
pub struct Choice {
    pub title: &'static str,
    pub action: Sel,
}

pub struct CalibrationWindow {
    window: Retained<KeyWindow>,
    root: Retained<NSView>,
    panel: Option<Retained<NSStackView>>,
    note: Retained<NSTextField>,
    line: Retained<NSTextField>,
    confirm: Option<Retained<NSButton>>,
    target: Retained<CAShapeLayer>,
}

impl CalibrationWindow {
    const TARGET_RADIUS: f64 = 22.0;
    /// Makes a line of the calibration text fill most of the display's width.
    const LINE_FONT_SIZE: f64 = 22.0;

    /// `cancel` is called on the app's delegate when the user presses Escape.
    pub fn new(mtm: MainThreadMarker, screen: &NSScreen, cancel: Sel) -> Self {
        let this = KeyWindow::alloc(mtm).set_ivars(Cell::new(Some(cancel)));
        // SAFETY: NSWindow's designated initialiser.
        let window: Retained<KeyWindow> = unsafe {
            msg_send![
                super(this),
                initWithContentRect: screen.frame(),
                styleMask: NSWindowStyleMask::Borderless,
                backing: NSBackingStoreType::Buffered,
                defer: false,
            ]
        };
        // SAFETY: `Retained` owns the window, so closing must not release it.
        unsafe { window.setReleasedWhenClosed(false) };
        // Above the menu bar and the Dock.
        window.setLevel(NSPopUpMenuWindowLevel);
        // Also when the user is in a full-screen app.
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::MoveToActiveSpace
                | NSWindowCollectionBehavior::FullScreenAuxiliary,
        );
        window.setBackgroundColor(Some(&NSColor::windowBackgroundColor()));
        let root = window
            .contentView()
            .expect("a new window has a content view");
        root.setWantsLayer(true);

        let target = CAShapeLayer::new();
        let size = Self::TARGET_RADIUS * 2.0;
        target.setBounds(CGRect::new(CGPoint::ZERO, CGSize::new(size, size)));
        target.setHidden(true);
        target.setLineWidth(3.0);
        if let Some(layer) = root.layer() {
            layer.addSublayer(&target);
        }

        let note = NSTextField::labelWithString(&NSString::new(), mtm);
        note.setTextColor(Some(&NSColor::secondaryLabelColor()));
        note.setAlignment(NSTextAlignment::Center);
        let line = NSTextField::labelWithString(&NSString::new(), mtm);
        line.setFont(Some(&NSFont::systemFontOfSize(Self::LINE_FONT_SIZE)));

        let app = NSApplication::sharedApplication(mtm);
        window.makeKeyAndOrderFront(None);
        app.activate();
        Self {
            window,
            root,
            panel: None,
            note,
            line,
            confirm: None,
            target,
        }
    }

    /// Shows a message in the middle of the screen. The first choice is the
    /// default button; the last one also answers to Escape.
    pub fn show_message(&mut self, title: &str, text: &str, choices: &[Choice]) {
        self.clear();
        let mtm = self.window.mtm();
        let heading = NSTextField::labelWithString(&NSString::from_str(title), mtm);
        heading.setFont(Some(&font(unsafe { NSFontTextStyleLargeTitle })));
        let body = NSTextField::wrappingLabelWithString(&NSString::from_str(text), mtm);
        body.setFont(Some(&font(unsafe { NSFontTextStyleBody })));
        body.setAlignment(NSTextAlignment::Center);
        body.setSelectable(false);
        body.setPreferredMaxLayoutWidth(420.0);

        // macOS puts the default button on the right.
        let buttons: Vec<Retained<NSButton>> = choices
            .iter()
            .enumerate()
            .map(|(index, choice)| {
                let title = NSString::from_str(choice.title);
                let button = unsafe {
                    NSButton::buttonWithTitle_target_action(&title, None, Some(choice.action), mtm)
                };
                button.setControlSize(NSControlSize::Large);
                let key = if index == 0 { "\r" } else { "\u{1b}" };
                button.setKeyEquivalent(&NSString::from_str(key));
                button
            })
            .collect();
        self.confirm = buttons.first().cloned();
        let row: Vec<&NSView> = buttons.iter().rev().map(|b| b.as_ref()).collect();
        let row = NSStackView::stackViewWithViews(&NSArray::from_slice(&row), mtm);
        row.setSpacing(12.0);

        let views: [&NSView; 4] = [&heading, &body, &self.note, &row];
        let panel = NSStackView::stackViewWithViews(&NSArray::from_slice(&views), mtm);
        panel.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
        panel.setAlignment(NSLayoutAttribute::CenterX);
        panel.setSpacing(16.0);
        self.place(&panel);
        self.panel = Some(panel);
    }

    /// Text under the message or, between targets, in the middle of the screen.
    pub fn set_note(&self, text: &str) {
        self.note.setStringValue(&NSString::from_str(text));
    }

    /// Lets the user press the default button or not.
    pub fn set_confirmable(&self, enabled: bool) {
        if let Some(button) = &self.confirm {
            button.setEnabled(enabled);
        }
    }

    /// Moves the target to a point given from the display's top-left corner and
    /// plays its countdown.
    pub fn show_target(&mut self, at: Point, seconds: f64) {
        if self.panel.is_some() {
            self.clear();
            self.place(&self.note);
            NSCursor::setHiddenUntilMouseMoves(true);
        }
        let reduce_motion = NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
        let height = self.root.bounds().size.height;
        CATransaction::begin();
        CATransaction::setAnimationDuration(0.35);
        CATransaction::setDisableActions(self.target.isHidden() || reduce_motion);
        self.target.setPosition(CGPoint::new(at.x, height - at.y));
        self.target.setHidden(false);
        CATransaction::commit();

        // Colours follow the current appearance when the target is drawn.
        self.root
            .effectiveAppearance()
            .performAsCurrentDrawingAppearance(&block2::StackBlock::new({
                let target = self.target.clone();
                move || {
                    let accent = NSColor::controlAccentColor();
                    target.setFillColor(Some(&accent.CGColor()));
                    target.setStrokeColor(Some(&accent.colorWithAlphaComponent(0.35).CGColor()));
                }
            }));
        let dot = circle(5.0);
        self.target.setPath(Some(&dot));
        if reduce_motion {
            return;
        }
        // The shrinking circle draws the eye to its centre.
        let shrink = CABasicAnimation::animationWithKeyPath(Some(&NSString::from_str("path")));
        unsafe {
            shrink.setFromValue(Some(circle(Self::TARGET_RADIUS).as_ref()));
            shrink.setToValue(Some(dot.as_ref()));
        }
        shrink.setDuration(seconds);
        self.target
            .addAnimation_forKey(&shrink, Some(&NSString::from_str("shrink")));
    }

    /// Shows one line of text with its middle `y` points below the display's top.
    pub fn show_line(&mut self, text: &str, y: f64) {
        self.target.setHidden(true);
        self.line.setStringValue(&NSString::from_str(text));
        self.line.sizeToFit();
        let (screen, line) = (self.root.bounds().size, self.line.frame().size);
        self.line.setFrameOrigin(CGPoint::new(
            (screen.width - line.width) / 2.0,
            screen.height - y - line.height / 2.0,
        ));
        self.root.addSubview(&self.line);
    }

    fn clear(&mut self) {
        self.target.setHidden(true);
        self.line.removeFromSuperview();
        self.confirm = None;
        self.note.removeFromSuperview();
        self.set_note("");
        if let Some(panel) = self.panel.take() {
            panel.removeFromSuperview();
        }
    }

    /// Adds a view to the middle of the screen.
    fn place(&self, view: &NSView) {
        view.setTranslatesAutoresizingMaskIntoConstraints(false);
        self.root.addSubview(view);
        let centre = |a: &objc2_app_kit::NSLayoutXAxisAnchor, b| a.constraintEqualToAnchor(b);
        centre(&view.centerXAnchor(), &self.root.centerXAnchor()).setActive(true);
        view.centerYAnchor()
            .constraintEqualToAnchor(&self.root.centerYAnchor())
            .setActive(true);
    }
}

impl Drop for CalibrationWindow {
    fn drop(&mut self) {
        self.window.close();
    }
}

fn font(style: &NSString) -> Retained<NSFont> {
    // SAFETY: there are no options whose types could be wrong.
    unsafe {
        NSFont::preferredFontForTextStyle_options(
            style,
            &NSDictionary::<NSString, AnyObject>::new(),
        )
    }
}

fn circle(radius: f64) -> objc2_core_foundation::CFRetained<CGPath> {
    let middle = CalibrationWindow::TARGET_RADIUS;
    let origin = CGPoint::new(middle - radius, middle - radius);
    let square = CGRect::new(origin, CGSize::new(radius * 2.0, radius * 2.0));
    // SAFETY: a null transform means none.
    unsafe { CGPath::with_ellipse_in_rect(square, std::ptr::null()) }
}
