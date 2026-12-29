//! The `UserPromptSubmit` hook. Whatever goes wrong, the prompt must go through
//! unchanged, so every failure ends in silence.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use serde::Deserialize;
use serde_json::json;

use crate::attention::Prompt;
use crate::{clock, ipc};

/// How long a submitted prompt may wait for VanEck.
pub const DEADLINE: Duration = Duration::from_secs(1);

/// The fields Claude Code and Codex both send. The prompt itself is not read.
#[derive(Deserialize)]
struct Event {
    session_id: String,
    transcript_path: Option<PathBuf>,
}

/// Reads a hook event and returns the hook's output, if there is any.
pub fn run(input: impl Read + Send + 'static, socket: &Path) -> Option<String> {
    let submitted = clock::now();
    let socket = socket.to_owned();
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let context = ask(input, &socket, submitted);
        // Nobody listens any more once the deadline has passed.
        let _ = send.send(context);
    });
    let context = receive.recv_timeout(DEADLINE).ok()??;
    let output = json!({
        "hookSpecificOutput": {
            "hookEventName": "UserPromptSubmit",
            "additionalContext": context,
        }
    });
    Some(output.to_string())
}

fn ask(input: impl Read, socket: &Path, at: Duration) -> Option<String> {
    let event: Event = serde_json::from_reader(input).ok()?;
    let prompt = Prompt {
        chat: event.session_id,
        transcript: event.transcript_path,
        at,
    };
    ipc::ask(socket, &prompt).ok()?
}
