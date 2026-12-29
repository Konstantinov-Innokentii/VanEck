//! From text in a window on screen to what the hook hands to the agent. Only the
//! gaze points are made up. The window opens behind all others.

mod common;

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::Session;
use vaneck::attention::Attention;
use vaneck::geometry::Point;
use vaneck::reader::{Glance, Reader};
use vaneck::screen::{Window, active_window};
use vaneck::{clock, ipc, paths};
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSColor, NSFont, NSTextField,
    NSWindow, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::CGPreflightScreenCaptureAccess;
use objc2_foundation::{NSDate, NSRunLoop, NSString};
use serde_json::{Value, json};

/// As the agent wrote it, and as a narrow window wraps it.
const REPLY: &str = "The hinge sensor reports the lid angle in hundredths of a degree.\n\n\
    Камера находит оба глаза пользователя и передаёт изображение модели.";
const WRAPPED: [&str; 4] = [
    "The hinge sensor reports the lid",
    "angle in hundredths of a degree.",
    "Камера находит оба глаза",
    "пользователя и передаёт изображение модели.",
];
const LINE_HEIGHT: f64 = 24.0;

fn main() {
    if !CGPreflightScreenCaptureAccess() {
        println!("skipped: this terminal has no Screen Recording permission");
        return;
    }
    what_the_user_read_in_a_window_reaches_the_prompt();
    println!("test what_the_user_read_in_a_window_reaches_the_prompt ... ok");
}

fn what_the_user_read_in_a_window_reaches_the_prompt() {
    let _window = open_window(&WRAPPED);
    let window = Window {
        // It lies behind whatever is open on this Mac.
        covers: Vec::new(),
        ..active_window(std::process::id() as i32, CGRect::ZERO).expect("the window is on screen")
    };
    let mut session = Session::new();
    session.claude_reply(REPLY);
    let home = tempfile::Builder::new()
        .prefix("eb")
        .tempdir_in("/tmp")
        .unwrap();
    paths::create_support(home.path()).unwrap();
    let attention = Arc::new(Attention::default());
    ipc::serve(&paths::socket(home.path()), attention.clone()).unwrap();
    let reader = Reader::new(attention.clone(), |error| eprintln!("{error:#}"));
    let start = clock::now();
    attention.start_tracking(start);

    // The user reads the Russian paragraph: both of its lines, for 0.8 seconds.
    for (index, row) in [2.0, 2.0, 3.0].into_iter().enumerate() {
        let glance = Glance {
            at: start + Duration::from_millis(400) * (index as u32 + 1),
            epoch: 0,
            window: window.clone(),
            gaze: Point::new(
                window.frame.origin.x + 100.0,
                window.frame.origin.y + (row + 0.5) * LINE_HEIGHT,
            ),
            scale: 2.0,
        };
        wait_until("the line is logged", || {
            reader.read(glance.clone());
            attention.samples().len() > index
        });
    }

    let context = submit_prompt(home.path(), &session);
    let json: Value = serde_json::from_str(&context[context.find('{').unwrap()..]).unwrap();
    let items = json["attention"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{json}");
    let content = items[0]["content"].as_str().unwrap();
    assert!(content.starts_with("Камера находит оба глаза"), "{json}");
    assert_eq!(items[0]["dwell_seconds"], 0.8, "{json}");
    assert_eq!(items[0]["revisits"], 0, "{json}");
}

fn open_window(lines: &[&str]) -> objc2::rc::Retained<NSWindow> {
    let mtm = MainThreadMarker::new().unwrap();
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let size = CGSize::new(420.0, LINE_HEIGHT * lines.len() as f64);
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            CGRect::new(CGPoint::new(200.0, 300.0), size),
            NSWindowStyleMask::Borderless,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { window.setReleasedWhenClosed(false) };
    window.setBackgroundColor(Some(&NSColor::whiteColor()));
    window.setIgnoresMouseEvents(true);
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary,
    );
    for (row, line) in lines.iter().enumerate() {
        let label = NSTextField::labelWithString(&NSString::from_str(line), mtm);
        label.setTextColor(Some(&NSColor::blackColor()));
        label.setFont(Some(&NSFont::systemFontOfSize(13.0)));
        let bottom = size.height - (row + 1) as f64 * LINE_HEIGHT;
        label.setFrame(CGRect::new(
            CGPoint::new(8.0, bottom),
            CGSize::new(400.0, 20.0),
        ));
        window.contentView().unwrap().addSubview(&label);
    }
    window.orderBack(None);
    let id = std::process::id() as i32;
    wait_until("the window is on screen", || {
        active_window(id, CGRect::ZERO).is_some()
    });
    window
}

fn submit_prompt(home: &std::path::Path, session: &Session) -> String {
    let event = json!({
        "session_id": "chat", "transcript_path": session.path(),
        "hook_event_name": "UserPromptSubmit", "prompt": "Почему так?"
    });
    // The samples' times may be ahead of the clock.
    let ready = clock::now() + Duration::from_millis(1200);
    wait_until("reading is over", || clock::now() > ready);
    let mut child = Command::new(env!("CARGO_BIN_EXE_VanEck"))
        .arg("--hook")
        .env("HOME", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(event.to_string().as_bytes())
        .unwrap();
    let output = String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap();
    let output: Value = serde_json::from_str(&output).expect(&output);
    output["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// Runs the main thread's event loop until `done`.
fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out before {what}");
        NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.02));
    }
}
