//! The hook process, its connection to the app, and its installer.

mod common;

use std::fs;
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::Session;
use vaneck::attention::{Attention, Sample};
use vaneck::hook_config::{self, Agent, Outcome, Status};
use vaneck::{clock, ipc, paths};
use serde_json::{Value, json};
use tempfile::TempDir;

const LINE: &str = "Apple Vision locates both eyes in each camera frame.";

/// A home folder with a path short enough for a Unix socket.
fn home() -> TempDir {
    let home = tempfile::Builder::new()
        .prefix("eb")
        .tempdir_in("/tmp")
        .unwrap();
    paths::create_support(home.path()).unwrap();
    home
}

fn run_hook(home: &Path, event: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_VanEck"))
        .arg("--hook")
        .env("HOME", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(event.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn event(session: &Session) -> String {
    json!({
        "session_id": "chat", "transcript_path": session.path(), "cwd": "/p",
        "hook_event_name": "UserPromptSubmit", "prompt": "Where can this break?"
    })
    .to_string()
}

#[test]
fn a_prompt_gets_the_blocks_the_user_read() {
    let (home, mut session) = (home(), Session::new());
    session.claude_reply(LINE);
    let attention = Arc::new(Attention::default());
    attention.start_tracking(clock::now());
    attention.record(Sample {
        at: clock::now(),
        window: 1,
        epoch: 0,
        line: LINE.into(),
    });
    ipc::serve(&paths::socket(home.path()), attention).unwrap();

    let output = run_hook(home.path(), &event(&session));
    assert!(output.status.success());
    let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        answer["hookSpecificOutput"]["hookEventName"],
        "UserPromptSubmit"
    );
    let context = answer["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(context.contains(LINE), "{context}");

    let again = run_hook(home.path(), &event(&session));
    assert!(
        again.status.success() && again.stdout.is_empty(),
        "nothing new was read"
    );
}

#[test]
fn the_prompt_goes_through_silently_when_the_app_is_not_running() {
    let home = home();
    for input in [event(&Session::new()).as_str(), "not json", ""] {
        let output = run_hook(home.path(), input);
        assert!(output.status.success());
        assert!(
            output.stdout.is_empty() && output.stderr.is_empty(),
            "{output:?}"
        );
    }
}

#[test]
fn a_stuck_app_delays_the_prompt_by_no_more_than_the_deadline() {
    let home = home();
    // Accepts connections in the kernel but never answers.
    let _listener = UnixListener::bind(paths::socket(home.path())).unwrap();
    let start = Instant::now();
    let output = run_hook(home.path(), &event(&Session::new()));
    assert!(output.status.success() && output.stdout.is_empty());
    assert!(
        start.elapsed() < Duration::from_millis(1700),
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn only_this_user_can_reach_the_app_and_only_one_copy_answers() {
    let home = home();
    let socket = paths::socket(home.path());
    ipc::serve(&socket, Arc::default()).unwrap();
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&socket), 0o600);
    assert_eq!(mode(&paths::support(home.path())), 0o700);
    let second = ipc::serve(&socket, Arc::default()).unwrap_err();
    assert_eq!(second.kind(), std::io::ErrorKind::AddrInUse);
}

const COMMAND: &str = "/Apps/VanEck.app/Contents/MacOS/VanEck --hook";
const SETTINGS: &str = r#"{
  "model": "opus",
  "limits": [1,2,   3],
  "hooks": {
    "Stop": [{"hooks": [{"type": "command", "command": "sync.sh"}]}],
    "UserPromptSubmit": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "guard.py",
            "timeout": 10
          }
        ]
      }
    ]
  },
  "ratio": 1.50
}
"#;

fn agent(folder: &TempDir, text: Option<&str>) -> Agent {
    let settings = folder.path().join("settings.json");
    if let Some(text) = text {
        fs::write(&settings, text).unwrap();
        fs::set_permissions(&settings, fs::Permissions::from_mode(0o600)).unwrap();
    }
    Agent {
        name: "Claude Code",
        settings,
    }
}

#[test]
fn installing_then_removing_leaves_the_settings_byte_for_byte() {
    let folder = tempfile::tempdir().unwrap();
    let agent = agent(&folder, Some(SETTINGS));
    assert_eq!(
        hook_config::status(&agent, COMMAND).unwrap(),
        Status::Missing
    );

    assert_eq!(
        hook_config::install(&agent, COMMAND).unwrap(),
        Outcome::Changed
    );
    assert_eq!(
        hook_config::status(&agent, COMMAND).unwrap(),
        Status::Installed
    );
    let text = fs::read_to_string(&agent.settings).unwrap();
    let settings: Value = serde_json::from_str(&text).unwrap();
    let groups = settings["hooks"]["UserPromptSubmit"].as_array().unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(
        groups[1],
        json!({"hooks": [{"type": "command", "command": COMMAND, "timeout": 3}]})
    );
    assert!(
        text.contains("[1,2,   3]") && text.contains("1.50"),
        "{text}"
    );
    assert_eq!(
        fs::metadata(&agent.settings).unwrap().permissions().mode() & 0o777,
        0o600
    );

    assert_eq!(
        hook_config::install(&agent, COMMAND).unwrap(),
        Outcome::AlreadyDone
    );
    assert_eq!(hook_config::remove(&agent).unwrap(), Outcome::Changed);
    assert_eq!(fs::read_to_string(&agent.settings).unwrap(), SETTINGS);
    assert_eq!(hook_config::remove(&agent).unwrap(), Outcome::AlreadyDone);
}

#[test]
fn installing_repoints_a_hook_of_another_copy_in_place() {
    let folder = tempfile::tempdir().unwrap();
    let old = SETTINGS.replace(
        "guard.py",
        "'/Old Apps/VanEck.app/Contents/MacOS/VanEck' --hook",
    );
    let agent = agent(&folder, Some(&old));
    assert!(matches!(
        hook_config::status(&agent, COMMAND).unwrap(),
        Status::Other(_)
    ));
    hook_config::install(&agent, COMMAND).unwrap();
    assert_eq!(
        fs::read_to_string(&agent.settings).unwrap(),
        SETTINGS.replace("guard.py", COMMAND)
    );
}

#[test]
fn commands_that_only_mention_vaneck_belong_to_the_user() {
    for command in [
        "echo /tmp/VanEck --hook",
        "warm-up && /Apps/VanEck.app/Contents/MacOS/VanEck --hook",
        "/usr/bin/nice /Apps/VanEck.app/Contents/MacOS/VanEck --hook",
        "bin/VanEck --hook",
    ] {
        let folder = tempfile::tempdir().unwrap();
        let settings = SETTINGS.replace("guard.py", command);
        let agent = agent(&folder, Some(&settings));
        assert_eq!(hook_config::remove(&agent).unwrap(), Outcome::AlreadyDone);
        hook_config::install(&agent, COMMAND).unwrap();
        let text = fs::read_to_string(&agent.settings).unwrap();
        assert!(text.contains(command) && text.contains(COMMAND), "{text}");
        hook_config::remove(&agent).unwrap();
        assert_eq!(fs::read_to_string(&agent.settings).unwrap(), settings);
    }
}

#[test]
fn installing_keeps_access_control_lists() {
    let folder = tempfile::tempdir().unwrap();
    let agent = agent(&folder, Some(SETTINGS));
    let chmod = Command::new("chmod")
        .args(["+a", "guest deny read"])
        .arg(&agent.settings)
        .status();
    assert!(chmod.unwrap().success());
    hook_config::install(&agent, COMMAND).unwrap();
    for file in ["", ".before-vaneck"] {
        let mut path = agent.settings.clone().into_os_string();
        path.push(file);
        let listing = Command::new("ls").arg("-le").arg(&path).output().unwrap();
        let listing = String::from_utf8(listing.stdout).unwrap();
        assert!(listing.contains("_guest deny read"), "{listing}");
    }
}

#[test]
fn installing_works_without_a_settings_file_but_not_without_the_agent() {
    let folder = tempfile::tempdir().unwrap();
    let present = agent(&folder, None);
    assert_eq!(
        hook_config::install(&present, COMMAND).unwrap(),
        Outcome::Changed
    );
    assert_eq!(
        hook_config::status(&present, COMMAND).unwrap(),
        Status::Installed
    );

    let absent = Agent {
        name: "Codex",
        settings: folder.path().join("missing/hooks.json"),
    };
    assert_eq!(
        hook_config::install(&absent, COMMAND).unwrap(),
        Outcome::NoAgent
    );
    assert!(!folder.path().join("missing").exists());
}

#[test]
fn unusual_settings_are_refused_and_left_alone() {
    for text in [
        "{ broken",
        "[]",
        r#"{"hooks": "none"}"#,
        r#"{"hooks": {"UserPromptSubmit": {}}}"#,
    ] {
        let folder = tempfile::tempdir().unwrap();
        let agent = agent(&folder, Some(text));
        assert!(hook_config::install(&agent, COMMAND).is_err(), "{text}");
        assert_eq!(fs::read_to_string(&agent.settings).unwrap(), text);
    }
}

#[test]
fn a_failed_edit_leaves_nothing_behind() {
    let folder = tempfile::tempdir().unwrap();
    let agent = agent(&folder, Some(SETTINGS));
    let set_mode = |mode| fs::set_permissions(&agent.settings, fs::Permissions::from_mode(mode));
    set_mode(0o400).unwrap();
    assert!(hook_config::install(&agent, COMMAND).is_err());
    assert_eq!(fs::read_to_string(&agent.settings).unwrap(), SETTINGS);
    set_mode(0o600).unwrap();
    assert_eq!(
        hook_config::install(&agent, COMMAND).unwrap(),
        Outcome::Changed
    );
}

#[test]
fn a_linked_settings_file_stays_a_link() {
    let folder = tempfile::tempdir().unwrap();
    let real = folder.path().join("dotfiles.json");
    fs::write(&real, SETTINGS).unwrap();
    let agent = agent(&folder, None);
    symlink(&real, &agent.settings).unwrap();
    hook_config::install(&agent, COMMAND).unwrap();
    assert!(fs::symlink_metadata(&agent.settings).unwrap().is_symlink());
    assert!(fs::read_to_string(&real).unwrap().contains(COMMAND));
    let mut beside: Vec<_> = fs::read_dir(real.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    beside.sort();
    // The copy sits next to the link, in case the linked file is in a repository.
    assert_eq!(
        beside,
        [
            "dotfiles.json",
            "settings.json",
            "settings.json.before-vaneck"
        ]
    );
}

#[test]
fn a_path_with_spaces_is_quoted_for_the_shell() {
    let command = hook_config::command(Path::new("/My Apps/VanEck")).unwrap();
    assert_eq!(command, "'/My Apps/VanEck' --hook");
}
