//! The connection between the hook process and the menu bar app: one JSON line
//! each way over a Unix socket.

use std::fs::{self, File, TryLockError};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::attention::{Attention, Prompt};

#[derive(Serialize, Deserialize)]
struct Request {
    chat: String,
    transcript: Option<PathBuf>,
    submitted_ns: u64,
}

#[derive(Serialize, Deserialize)]
struct Response {
    context: Option<String>,
}

/// Longest request the app reads; real ones are a few hundred bytes.
const LONGEST_REQUEST: u64 = 64 * 1024;

/// Asks the running app for the context of a prompt. The caller is expected to
/// give up after its own deadline.
pub fn ask(socket: &Path, prompt: &Prompt) -> io::Result<Option<String>> {
    let mut stream = UnixStream::connect(socket)?;
    let request = Request {
        chat: prompt.chat.clone(),
        transcript: prompt.transcript.clone(),
        submitted_ns: prompt.at.as_nanos() as u64,
    };
    let mut line = serde_json::to_vec(&request)?;
    line.push(b'\n');
    stream.write_all(&line)?;
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer)?;
    Ok(serde_json::from_str::<Response>(&answer)?.context)
}

/// Starts answering hooks in the background. Fails with `AddrInUse` when
/// another copy of the app already does.
pub fn serve(socket: &Path, attention: Arc<Attention>) -> io::Result<()> {
    let lock = File::create(socket.with_extension("lock"))?;
    match lock.try_lock() {
        Err(TryLockError::WouldBlock) => return Err(io::ErrorKind::AddrInUse.into()),
        locked => locked?,
    }
    // Left behind by a copy that is gone.
    match fs::remove_file(socket) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let listener = UnixListener::bind(socket)?;
    fs::set_permissions(socket, fs::Permissions::from_mode(0o600))?;
    thread::spawn(move || {
        // Held for as long as this copy answers.
        let _lock = lock;
        for stream in listener.incoming().flatten() {
            let attention = attention.clone();
            thread::spawn(move || {
                if let Err(error) = answer(stream, &attention) {
                    eprintln!("VanEck could not answer a hook: {error}");
                }
            });
        }
    });
    Ok(())
}

fn answer(mut stream: UnixStream, attention: &Attention) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(1)))?;
    let mut line = String::new();
    BufReader::new((&stream).take(LONGEST_REQUEST)).read_line(&mut line)?;
    let request: Request = serde_json::from_str(&line)?;
    let prompt = Prompt {
        chat: request.chat,
        transcript: request.transcript,
        at: Duration::from_nanos(request.submitted_ns),
    };
    let context = attention.submit(&prompt);
    let mut reply = serde_json::to_vec(&Response { context })?;
    reply.push(b'\n');
    // The hook may have given up already; its prompt went through unchanged.
    let sent = stream.write_all(&reply);
    drop(stream);
    attention.prepare(&prompt.chat);
    match sent {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        sent => sent,
    }
}
