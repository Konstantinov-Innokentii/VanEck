//! The menu bar app. All state lives on the main thread; the camera and the
//! screen reader report to it.

mod calibration_window;
mod dot;

use std::cell::{OnceCell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use std::{fs, io};

use anyhow::{Context, Result};
use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSApplication, NSApplicationActivationPolicy,
    NSApplicationDelegate, NSControlStateValueOff, NSControlStateValueOn, NSImage, NSMenu,
    NSMenuItem, NSScreen, NSStatusBar, NSStatusItem, NSVariableStatusItemLength, NSWorkspace,
};
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeVideo};
use objc2_core_foundation::CGRect;
use objc2_core_graphics::{
    CGDisplayBounds, CGDisplayIsBuiltin, CGDisplayScreenSize, CGPreflightScreenCaptureAccess,
    CGRequestScreenCaptureAccess,
};
use objc2_core_video::CVPixelBuffer;
use objc2_foundation::{
    NSNotification, NSNumber, NSRunLoop, NSRunLoopCommonModes, NSString, NSTimer, NSURL,
};

use self::calibration_window::{CalibrationWindow, Choice};
use self::dot::Dot;
use crate::attention::Attention;
use crate::calibration::{Calibration, LINES, Projector, Session, Step, on_display};
use crate::camera::Camera;
use crate::eyes::EyeTracker;
use crate::geometry::{Display, Observation, Point};
use crate::lid::LidSensor;
use crate::reader::{Glance, Reader};
use crate::screen::active_window;
use crate::{clock, ipc, paths};

/// What the user reads during calibration. Each line takes about three seconds.
const TEXT: [&str; LINES.len()] = [
    "Now read each line as it appears, from left to right, at the speed you usually read on a screen.",
    "A cloud can weigh as much as a hundred elephants, yet it floats because its drops are so small.",
    "Honeybees tell each other where to find flowers with a dance that points the way from the Sun.",
    "The deepest part of the ocean is so far down that Mount Everest would disappear under the water.",
    "Some bamboo plants grow almost a metre in a single day, faster than any other plant in the world.",
];

/// Time between looks at the screen. Three fit in the longest pause that still
/// counts as reading, so one slow capture does not break an interval.
const GLANCE_EVERY: Duration = Duration::from_millis(300);
/// Time between processed camera frames.
const FRAME_EVERY: Duration = Duration::from_millis(60);
/// A gaze point older than this is not where the user looks now.
const FRESH: Duration = Duration::from_millis(250);

/// Runs the app until the user quits. `model` is the compiled gaze model.
pub fn run(home: &Path, model: PathBuf) -> Result<()> {
    let mtm = MainThreadMarker::new().context("the app must start on the main thread")?;
    paths::create_support(home).context("could not create VanEck's folder")?;
    let application = NSApplication::sharedApplication(mtm);
    application.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let app = App::new(mtm, home.to_owned(), model);
    application.setDelegate(Some(ProtocolObject::from_ref(&*app)));
    APP.with(|slot| slot.set(app).ok())
        .context("the app is already running")?;
    application.run();
    Ok(())
}

thread_local! {
    /// Set on the main thread only.
    static APP: OnceCell<Retained<App>> = const { OnceCell::new() };
}

/// Calls the app from any thread, later, on the main thread.
fn on_main(work: impl FnOnce(&App) + Send + 'static) {
    DispatchQueue::main().exec_async(move || {
        APP.with(|slot| slot.get().map(|app| work(app)));
    });
}

/// What one camera frame showed.
struct Frame {
    at: Duration,
    lid_degrees: Option<f64>,
    eyes: Option<Observation>,
}

#[derive(Clone, Copy, PartialEq)]
enum Goal {
    Track,
    Calibrate,
}

enum Mode {
    Off,
    Calibrating {
        window: CalibrationWindow,
        stage: Stage,
        /// Start or go on tracking afterwards.
        then_track: bool,
    },
    Tracking(Box<Projector>),
}

enum Stage {
    Introduction,
    Targets(Session),
    Failed,
    /// Waiting for the user to accept the result.
    Done(Calibration),
}

struct State {
    mode: Mode,
    camera: Option<Camera>,
    calibration: Option<Calibration>,
    gaze: Option<(Duration, Point)>,
    epoch: u64,
    window: Option<u32>,
    shows_dot: bool,
    dot: Option<Dot>,
}

struct Menu {
    status: Retained<NSStatusItem>,
    track: Retained<NSMenuItem>,
    dot: Retained<NSMenuItem>,
}

struct Ivars {
    home: PathBuf,
    model: PathBuf,
    attention: Arc<Attention>,
    reader: Reader,
    menu: OnceCell<Menu>,
    state: RefCell<State>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "VanEckApp"]
    #[ivars = Ivars]
    struct App;

    unsafe impl NSObjectProtocol for App {}

    unsafe impl NSApplicationDelegate for App {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_launch(&self, _: &NSNotification) {
            self.launch();
        }

        #[unsafe(method(applicationWillTerminate:))]
        fn will_terminate(&self, _: &NSNotification) {
            self.stop();
        }

        #[unsafe(method(applicationDidChangeScreenParameters:))]
        fn screens_changed(&self, _: &NSNotification) {
            self.adapt_to_screens();
        }
    }

    impl App {
        #[unsafe(method(toggleTracking:))]
        fn toggle_tracking(&self, _: Option<&AnyObject>) {
            if matches!(self.state().borrow().mode, Mode::Off) {
                self.begin(Goal::Track);
            } else {
                self.stop();
            }
        }

        #[unsafe(method(calibrate:))]
        fn calibrate(&self, _: Option<&AnyObject>) {
            self.begin(Goal::Calibrate);
        }

        #[unsafe(method(toggleDot:))]
        fn toggle_dot(&self, _: Option<&AnyObject>) {
            let shows = !self.state().borrow().shows_dot;
            self.state().borrow_mut().shows_dot = shows;
            self.refresh_dot();
        }

        #[unsafe(method(startTargets:))]
        fn start_targets(&self, _: Option<&AnyObject>) {
            if let Mode::Calibrating { stage, .. } = &mut self.state().borrow_mut().mode {
                *stage = Stage::Targets(Session::default());
            }
            self.show_step();
        }

        #[unsafe(method(acceptCalibration:))]
        fn accept_calibration(&self, _: Option<&AnyObject>) {
            self.finish_calibration(true);
        }

        #[unsafe(method(cancelCalibration:))]
        fn cancel_calibration(&self, _: Option<&AnyObject>) {
            self.finish_calibration(false);
        }
    }
);

impl App {
    fn new(mtm: MainThreadMarker, home: PathBuf, model: PathBuf) -> Retained<Self> {
        let attention = Arc::new(Attention::default());
        let reader = Reader::new(attention.clone(), |error| {
            eprintln!("VanEck could not read the screen: {error:#}");
            if !CGPreflightScreenCaptureAccess() {
                on_main(|app| {
                    app.stop();
                    app.ask_for_screen_access();
                });
            }
        });
        // A missing or unreadable file only means calibrating again.
        let calibration = fs::read(paths::calibration(&home))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        let this = Self::alloc(mtm).set_ivars(Ivars {
            home,
            model,
            attention,
            reader,
            menu: OnceCell::new(),
            state: RefCell::new(State {
                mode: Mode::Off,
                camera: None,
                calibration,
                gaze: None,
                epoch: 0,
                window: None,
                shows_dot: false,
                dot: None,
            }),
        });
        // SAFETY: NSObject's designated initialiser.
        unsafe { msg_send![super(this), init] }
    }

    fn state(&self) -> &RefCell<State> {
        &self.ivars().state
    }

    fn launch(&self) {
        let menu = self.build_menu();
        self.ivars()
            .menu
            .set(menu)
            .ok()
            .expect("the app launches once");
        self.refresh_menu();
        match ipc::serve(
            &paths::socket(&self.ivars().home),
            self.ivars().attention.clone(),
        ) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
                NSApplication::sharedApplication(self.mtm()).terminate(None);
            }
            Err(error) => {
                self.alert(
                    "VanEck can’t talk to Claude Code and Codex",
                    &format!("What you read will not reach your prompts: {error}."),
                    None,
                );
            }
        }

        let tick = RcBlock::new(|_| {
            APP.with(|slot| slot.get().map(|app| app.glance()));
        });
        // SAFETY: the timer runs on the main run loop, where its block belongs.
        unsafe {
            let timer = NSTimer::timerWithTimeInterval_repeats_block(
                GLANCE_EVERY.as_secs_f64(),
                true,
                &tick,
            );
            // Common modes keep it running while a menu is open.
            NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
        }
    }

    // Menu

    fn build_menu(&self) -> Menu {
        let mtm = self.mtm();
        let menu = NSMenu::new(mtm);
        let add = |title: &str, action: Sel, key: &str| {
            // SAFETY: every action below takes one optional sender.
            unsafe {
                let item = NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    &NSString::from_str(title),
                    Some(action),
                    &NSString::from_str(key),
                );
                menu.addItem(&item);
                item
            }
        };
        let track = add("Start Tracking", sel!(toggleTracking:), "");
        let calibrate = add("Calibrate…", sel!(calibrate:), "");
        let dot = add("Show Gaze Dot", sel!(toggleDot:), "");
        for item in [&track, &calibrate, &dot] {
            // SAFETY: the app outlives its menu.
            unsafe { item.setTarget(Some(self)) };
        }
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        add("Quit VanEck", sel!(terminate:), "q");

        let status =
            NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        status.setMenu(Some(&menu));
        Menu { status, track, dot }
    }

    fn refresh_menu(&self) {
        let Some(menu) = self.ivars().menu.get() else {
            return;
        };
        let state = self.state().borrow();
        let (title, symbol, description) = match state.mode {
            Mode::Off => ("Start Tracking", "eye", "VanEck is off"),
            Mode::Calibrating { .. } => ("Cancel Calibration", "eye", "VanEck is calibrating"),
            Mode::Tracking(_) => ("Stop Tracking", "eye.fill", "VanEck is tracking"),
        };
        menu.track.setTitle(&NSString::from_str(title));
        menu.dot.setState(if state.shows_dot {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        if let Some(button) = menu.status.button(self.mtm()) {
            button.setImage(
                NSImage::imageWithSystemSymbolName_accessibilityDescription(
                    &NSString::from_str(symbol),
                    Some(&NSString::from_str(description)),
                )
                .as_deref(),
            );
        }
    }

    // Starting and stopping

    /// Checks permissions, then calibrates or tracks. Tracking for the first
    /// time calibrates first.
    fn begin(&self, goal: Goal) {
        let video = unsafe { AVMediaTypeVideo }.expect("macOS has video");
        match unsafe { AVCaptureDevice::authorizationStatusForMediaType(video) } {
            AVAuthorizationStatus::Authorized => {}
            AVAuthorizationStatus::NotDetermined => {
                let answered = RcBlock::new(move |granted: Bool| {
                    if granted.as_bool() {
                        on_main(move |app| app.begin(goal));
                    }
                });
                unsafe {
                    AVCaptureDevice::requestAccessForMediaType_completionHandler(video, &answered);
                }
                return;
            }
            _ => {
                self.alert(
                    "VanEck needs the camera",
                    "Allow VanEck under Privacy & Security > Camera, then start again. \
                     Images stay on this Mac and are not stored.",
                    Some("Privacy_Camera"),
                );
                return;
            }
        }
        if goal == Goal::Track && !CGPreflightScreenCaptureAccess() {
            self.ask_for_screen_access();
            return;
        }
        if let Err(error) = self.start(goal) {
            self.stop();
            self.alert("VanEck can’t start", &format!("{error:#}"), None);
        }
    }

    fn start(&self, goal: Goal) -> Result<()> {
        let mtm = self.mtm();
        let screen = BuiltIn::find(mtm)
            .context("VanEck works on the built-in display. Open the lid and try again.")?;
        let was_tracking = matches!(self.state().borrow().mode, Mode::Tracking(_));
        if self.state().borrow().camera.is_none() {
            let camera = self.start_camera()?;
            self.state().borrow_mut().camera = Some(camera);
        }
        if goal == Goal::Track && self.track(&screen) {
            return Ok(());
        }
        self.pause();
        self.ivars().attention.stop_tracking();
        let mut window = CalibrationWindow::new(mtm, &screen.screen, sel!(cancelCalibration:));
        window.show_message(
            "Calibrate VanEck",
            "Sit as you usually do. First look at each dot until it moves; every dot \
             comes twice. Then read five lines of text. This takes about a minute.",
            &[
                Choice {
                    title: "Start",
                    action: sel!(startTargets:),
                },
                Choice {
                    title: "Cancel",
                    action: sel!(cancelCalibration:),
                },
            ],
        );
        window.set_note("Looking for your eyes…");
        window.set_confirmable(false);
        self.state().borrow_mut().mode = Mode::Calibrating {
            window,
            stage: Stage::Introduction,
            then_track: goal == Goal::Track || was_tracking,
        };
        self.refresh_menu();
        Ok(())
    }

    /// Starts tracking with the stored calibration. Returns false when there is
    /// none that works.
    fn track(&self, screen: &BuiltIn) -> bool {
        let projector = self
            .state()
            .borrow()
            .calibration
            .clone()
            .and_then(|calibration| Projector::new(calibration, screen.display));
        let Some(projector) = projector else {
            return false;
        };
        self.ivars().attention.start_tracking(clock::now());
        self.state().borrow_mut().mode = Mode::Tracking(Box::new(projector));
        self.refresh_dot();
        true
    }

    /// Stops reading the screen but leaves the camera on.
    fn pause(&self) {
        self.ivars().reader.cancel();
        let mut state = self.state().borrow_mut();
        state.lose_gaze();
        state.window = None;
        state.dot = None;
        if let Mode::Tracking(projector) = &state.mode {
            let learnt = projector.calibration().clone();
            if state.calibration.as_ref() != Some(&learnt) {
                // Losing what a lid tilt taught only means learning it again.
                if let Err(error) = save(&self.ivars().home, &learnt) {
                    eprintln!("VanEck could not save the calibration: {error:#}");
                }
                state.calibration = Some(learnt);
            }
        }
    }

    fn stop(&self) {
        self.pause();
        self.ivars().attention.stop_tracking();
        let mut state = self.state().borrow_mut();
        state.camera = None;
        state.mode = Mode::Off;
        drop(state);
        self.refresh_menu();
    }

    fn start_camera(&self) -> Result<Camera> {
        let model = self.ivars().model.clone();
        let mut sensors: Option<(EyeTracker, Option<LidSensor>)> = None;
        let mut last = Duration::ZERO;
        let mut failed = false;
        let on_frame = move |image: &CVPixelBuffer| {
            let at = clock::now();
            if failed || at.saturating_sub(last) < FRAME_EVERY {
                return;
            }
            last = at;
            if sensors.is_none() {
                match EyeTracker::new(&model) {
                    Ok(eyes) => sensors = Some((eyes, LidSensor::open())),
                    Err(error) => {
                        failed = true;
                        on_main(move |app| {
                            app.stop();
                            app.alert("VanEck can’t start", &format!("{error:#}"), None);
                        });
                        return;
                    }
                }
            }
            let Some((tracker, lid)) = &sensors else {
                return;
            };
            let eyes = tracker.observe(image).unwrap_or_else(|error| {
                eprintln!("VanEck skipped a camera frame: {error:#}");
                None
            });
            let lid_degrees = lid.as_ref().and_then(LidSensor::degrees);
            on_main(move |app| {
                app.on_frame(&Frame {
                    at,
                    lid_degrees,
                    eyes,
                })
            });
        };
        Camera::start(on_frame, || {
            on_main(|app| {
                app.stop();
                app.alert(
                    "The camera did not start",
                    "Another app may be holding it. Close other video apps and try again.",
                    None,
                );
            });
        })
    }

    // Tracking

    fn on_frame(&self, frame: &Frame) {
        let mut guard = self.state().borrow_mut();
        let state = &mut *guard;
        match &mut state.mode {
            Mode::Off => {}
            Mode::Tracking(projector) => {
                match projector.project(frame.at, frame.lid_degrees, frame.eyes.as_ref()) {
                    Some(point) => state.gaze = Some((frame.at, point)),
                    None => state.lose_gaze(),
                }
                if let Some(dot) = &state.dot {
                    dot.show(state.gaze.map(|(_, point)| point));
                }
            }
            Mode::Calibrating { window, stage, .. } => {
                let sees_eyes = frame.eyes.is_some();
                match stage {
                    Stage::Introduction => {
                        window.set_note(if sees_eyes {
                            "Both eyes are in view"
                        } else {
                            "VanEck can’t see both of your eyes. Face the camera and check the light."
                        });
                        window.set_confirmable(sees_eyes);
                    }
                    Stage::Targets(session) => {
                        window.set_note(if sees_eyes {
                            ""
                        } else {
                            "VanEck can’t see both of your eyes"
                        });
                        if session.feed(frame.at, frame.eyes.as_ref()) {
                            drop(guard);
                            self.show_step();
                        }
                    }
                    Stage::Failed | Stage::Done(_) => {}
                }
            }
        }
    }

    /// Looks at the active window and has the line under the gaze read.
    fn glance(&self) {
        let mut state = self.state().borrow_mut();
        if !matches!(state.mode, Mode::Tracking(_)) {
            return;
        }
        let now = clock::now();
        if state
            .gaze
            .is_some_and(|(at, _)| now.saturating_sub(at) > FRESH)
        {
            state.lose_gaze();
            if let Some(dot) = &state.dot {
                dot.show(None);
            }
        }
        let Some(screen) = BuiltIn::find(self.mtm()) else {
            return;
        };
        let Some((at, gaze)) = state.gaze else {
            return;
        };
        let window = NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .and_then(|app| active_window(app.processIdentifier(), screen.bounds));
        let id = window.as_ref().map(|w| w.id);
        if state.window != id {
            state.window = id;
            state.epoch += 1;
        }
        let Some(window) = window else {
            return;
        };
        self.ivars().reader.read(Glance {
            at,
            epoch: state.epoch,
            window,
            gaze: Point::new(
                screen.bounds.origin.x + gaze.x,
                screen.bounds.origin.y + gaze.y,
            ),
            scale: screen.screen.backingScaleFactor(),
        });
    }

    fn refresh_dot(&self) {
        let mtm = self.mtm();
        let mut state = self.state().borrow_mut();
        let wanted = state.shows_dot && matches!(state.mode, Mode::Tracking(_));
        state.dot = BuiltIn::find(mtm)
            .filter(|_| wanted)
            .map(|screen| Dot::new(mtm, &screen.screen));
        drop(state);
        self.refresh_menu();
    }

    fn adapt_to_screens(&self) {
        let tracking = matches!(self.state().borrow().mode, Mode::Tracking(_));
        match BuiltIn::find(self.mtm()) {
            Some(screen) if tracking => {
                self.pause();
                if !self.track(&screen) {
                    self.stop();
                }
            }
            // The targets are no longer where the display is.
            _ if !matches!(self.state().borrow().mode, Mode::Off) => self.stop(),
            _ => {}
        }
    }

    // Calibration

    /// Shows the current target or line, or the result once all are done.
    fn show_step(&self) {
        let Some(screen) = BuiltIn::find(self.mtm()) else {
            self.stop();
            return;
        };
        let mut guard = self.state().borrow_mut();
        let state = &mut *guard;
        let Mode::Calibrating { window, stage, .. } = &mut state.mode else {
            return;
        };
        let Stage::Targets(session) = stage else {
            return;
        };
        // Keep what lid tilts have taught about the camera.
        let focal = state
            .calibration
            .as_ref()
            .map(Calibration::focal)
            .unwrap_or_default();
        if let Some(step) = session.step(focal, &screen.display) {
            match step {
                Step::Target(target) => {
                    let seconds = Session::SETTLE.as_secs_f64() + 1.0;
                    window.show_target(on_display(target, &screen.display), seconds);
                }
                Step::Line(line) => {
                    window.show_line(TEXT[line], LINES[line] * screen.display.size.y);
                }
            }
            session.step_shown(clock::now());
            return;
        }
        let calibration = std::mem::take(session).finish(focal, &screen.display);
        let error = calibration
            .as_ref()
            .and_then(|c| c.reading_error_mm(&screen.display));
        *stage = calibration.map_or(Stage::Failed, Stage::Done);
        match error {
            Some(millimetres) => window.show_message(
                "Calibration complete",
                &format!(
                    "VanEck finds the line you read within about {:.1} cm. \
                     Tilting the lid later is fine.",
                    millimetres / 10.0
                ),
                &[
                    Choice {
                        title: "Done",
                        action: sel!(acceptCalibration:),
                    },
                    Choice {
                        title: "Calibrate Again",
                        action: sel!(startTargets:),
                    },
                ],
            ),
            None => window.show_message(
                "Calibration didn’t work",
                "VanEck could not follow your eyes from dot to dot and line to line. More \
                 light on your face and less glare on glasses may help.",
                &[
                    Choice {
                        title: "Try Again",
                        action: sel!(startTargets:),
                    },
                    Choice {
                        title: "Cancel",
                        action: sel!(cancelCalibration:),
                    },
                ],
            ),
        }
    }

    fn finish_calibration(&self, accepted: bool) {
        let mode = std::mem::replace(&mut self.state().borrow_mut().mode, Mode::Off);
        let Mode::Calibrating {
            window,
            stage,
            then_track,
        } = mode
        else {
            self.state().borrow_mut().mode = mode;
            return;
        };
        drop(window);
        let mut problem = None;
        if let Stage::Done(calibration) = stage
            && accepted
        {
            problem = save(&self.ivars().home, &calibration).err();
            self.state().borrow_mut().calibration = Some(calibration);
        }
        let tracks =
            then_track && BuiltIn::find(self.mtm()).is_some_and(|screen| self.track(&screen));
        if !tracks {
            self.stop();
        }
        if let Some(error) = problem {
            self.alert(
                "The calibration was not saved",
                &format!("It works until you quit VanEck: {error:#}."),
                None,
            );
        }
    }

    // Messages

    fn ask_for_screen_access(&self) {
        let opened = self.alert(
            "VanEck needs to read the screen",
            "Allow VanEck under Privacy & Security > Screen & System Audio Recording, then \
             start tracking again. Text is kept in memory on this Mac only.",
            Some("Privacy_ScreenCapture"),
        );
        if opened {
            // Adds VanEck to the list the user is about to see.
            CGRequestScreenCaptureAccess();
        }
    }

    /// Shows a message. With `settings`, offers to open that privacy pane and
    /// returns whether the user did.
    fn alert(&self, title: &str, text: &str, settings: Option<&str>) -> bool {
        let mtm = self.mtm();
        NSApplication::sharedApplication(mtm).activate();
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str(title));
        alert.setInformativeText(&NSString::from_str(text));
        let Some(pane) = settings else {
            alert.runModal();
            return false;
        };
        alert.addButtonWithTitle(&NSString::from_str("Open System Settings"));
        alert.addButtonWithTitle(&NSString::from_str("Cancel"));
        if alert.runModal() != NSAlertFirstButtonReturn {
            return false;
        }
        let url = format!("x-apple.systempreferences:com.apple.preference.security?{pane}");
        NSURL::URLWithString(&NSString::from_str(&url))
            .is_some_and(|url| NSWorkspace::sharedWorkspace().openURL(&url))
    }
}

impl State {
    fn lose_gaze(&mut self) {
        if self.gaze.take().is_some() {
            self.epoch += 1;
        }
    }
}

/// The built-in display.
struct BuiltIn {
    screen: Retained<NSScreen>,
    display: Display,
    /// In points from the main display's top-left corner.
    bounds: CGRect,
}

impl BuiltIn {
    fn find(mtm: MainThreadMarker) -> Option<Self> {
        let number = NSString::from_str("NSScreenNumber");
        NSScreen::screens(mtm).iter().find_map(|screen| {
            let id = screen.deviceDescription().objectForKey(&number)?;
            let id = id.downcast::<NSNumber>().ok()?.as_u32();
            if !CGDisplayIsBuiltin(id) {
                return None;
            }
            let bounds = CGDisplayBounds(id);
            let size_mm = CGDisplayScreenSize(id);
            let notch = screen.safeAreaInsets().top;
            // The lens is in the notch, or in the bezel of displays without one.
            let camera_y = if notch > 0.0 {
                notch / 2.0 * size_mm.height / bounds.size.height
            } else {
                -6.0
            };
            Some(Self {
                display: Display {
                    size: Point::new(bounds.size.width, bounds.size.height),
                    size_mm: Point::new(size_mm.width, size_mm.height),
                    camera_mm: Point::new(size_mm.width / 2.0, camera_y),
                },
                bounds,
                screen,
            })
        })
    }
}

fn save(home: &Path, calibration: &Calibration) -> Result<()> {
    let path = paths::calibration(home);
    let staged = path.with_extension("json.new");
    fs::write(&staged, serde_json::to_vec_pretty(calibration)?)?;
    Ok(fs::rename(&staged, &path)?)
}
