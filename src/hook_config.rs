//! Installs, checks, and removes the hook in the settings of Claude Code and
//! Codex. Every byte outside VanEck's own entry stays as it was.

use std::ffi::{CString, c_char, c_int, c_uint, c_void};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use jsonc_parser::cst::{CstArray, CstObject, CstRootNode};
use jsonc_parser::{ParseOptions, json};
use serde_json::Value;

const EVENT: &str = "UserPromptSubmit";
/// Seconds before the agent gives up on the hook; VanEck gives up much sooner.
const TIMEOUT_SECONDS: u32 = 3;

/// An agent whose settings can hold the hook.
#[derive(Clone, Debug, PartialEq)]
pub struct Agent {
    pub name: &'static str,
    pub settings: PathBuf,
}

pub fn agents(home: &Path) -> [Agent; 2] {
    [
        Agent {
            name: "Claude Code",
            settings: home.join(".claude/settings.json"),
        },
        Agent {
            name: "Codex",
            settings: home.join(".codex/hooks.json"),
        },
    ]
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    /// The agent has no settings folder on this Mac.
    NoAgent,
    Missing,
    Installed,
    /// The hook points at another copy of VanEck.
    Other(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Outcome {
    Changed,
    AlreadyDone,
    NoAgent,
}

/// The shell command that runs `executable` as a hook.
pub fn command(executable: &Path) -> Result<String> {
    let path = executable
        .to_str()
        .context("the path to VanEck is not valid Unicode")?;
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+".contains(c);
    Ok(if path.chars().all(plain) {
        format!("{path} --hook")
    } else {
        format!("'{}' --hook", path.replace('\'', r"'\''"))
    })
}

/// Whether this is a command VanEck wrote, for this or another copy of the
/// app. A longer command that merely mentions VanEck belongs to the user.
fn is_ours(text: &str) -> bool {
    let Some(program) = text.strip_suffix(" --hook") else {
        return false;
    };
    let quoted = program
        .strip_prefix('\'')
        .and_then(|p| p.strip_suffix('\''));
    let path = quoted.map_or(program.to_owned(), |p| p.replace(r"'\''", "'"));
    path.starts_with('/')
        && path.ends_with("/VanEck")
        && command(Path::new(&path)).is_ok_and(|ours| ours == text)
}

pub fn status(agent: &Agent, command: &str) -> Result<Status> {
    let Some(text) = read(&agent.settings)? else {
        return Ok(Status::NoAgent);
    };
    let found = hooks(&parse(&text)?)?;
    Ok(match found.first() {
        None => Status::Missing,
        Some(hook) if hook.command == command => Status::Installed,
        Some(hook) => Status::Other(hook.command.clone()),
    })
}

pub fn install(agent: &Agent, command: &str) -> Result<Outcome> {
    edit(agent, |root| {
        let found = hooks(root)?;
        if let [hook] = &found[..]
            && hook.command == command
        {
            return Ok(());
        }
        if let Some((first, rest)) = found.split_first() {
            // Keep the entry's place: Codex remembers trust by position.
            let entry = first
                .entry
                .get("command")
                .context("a hook has no command")?;
            entry.set_value(json!(command));
            for extra in rest {
                extra.remove();
            }
            return Ok(());
        }
        let object = root.object_value_or_create().context("not a JSON object")?;
        let groups = object
            .object_value_or_create("hooks")
            .context("\"hooks\" is not an object")?
            .array_value_or_create(EVENT)
            .with_context(|| format!("\"{EVENT}\" is not a list"))?;
        groups.append(json!({
            "hooks": [{
                "type": "command",
                "command": command,
                "timeout": TIMEOUT_SECONDS
            }]
        }));
        groups.ensure_multiline();
        Ok(())
    })
}

pub fn remove(agent: &Agent) -> Result<Outcome> {
    edit(agent, |root| {
        for hook in hooks(root)? {
            hook.remove();
        }
        Ok(())
    })
}

/// One of VanEck's own entries.
struct Hook {
    command: String,
    entry: CstObject,
    siblings: CstArray,
    group: CstObject,
    groups: CstArray,
}

impl Hook {
    /// Removes the entry, and the group and list around it once they are empty.
    fn remove(&self) {
        self.entry.clone().remove();
        if self.siblings.elements().is_empty() {
            self.group.clone().remove();
        }
        if self.groups.elements().is_empty()
            && let Some(list) = self.groups.parent().and_then(|p| p.as_object_prop())
        {
            list.remove();
        }
    }
}

fn hooks(root: &CstRootNode) -> Result<Vec<Hook>> {
    let mut found = Vec::new();
    let object = match root.value() {
        None => return Ok(found),
        Some(value) => value.as_object().context("not a JSON object")?,
    };
    let groups = object
        .object_value("hooks")
        .and_then(|h| h.array_value(EVENT));
    let Some(groups) = groups else {
        return Ok(found);
    };
    for group in groups.elements().iter().filter_map(|g| g.as_object()) {
        let Some(siblings) = group.array_value("hooks") else {
            continue;
        };
        for entry in siblings.elements().iter().filter_map(|e| e.as_object()) {
            let command = entry
                .get("command")
                .and_then(|c| c.value()?.as_string_lit()?.decoded_value().ok());
            if let Some(command) = command.filter(|c| is_ours(c)) {
                found.push(Hook {
                    command,
                    entry,
                    siblings: siblings.clone(),
                    group: group.clone(),
                    groups: groups.clone(),
                });
            }
        }
    }
    Ok(found)
}

fn parse(text: &str) -> Result<CstRootNode> {
    let strict = ParseOptions {
        allow_comments: false,
        allow_loose_object_property_names: false,
        allow_trailing_commas: false,
        allow_missing_commas: false,
        allow_single_quoted_strings: false,
        allow_hexadecimal_numbers: false,
        allow_unary_plus_numbers: false,
        ..ParseOptions::default()
    };
    Ok(CstRootNode::parse(text, &strict)?)
}

/// The settings text; empty when the agent is present without the file, none
/// when the agent is not on this Mac.
fn read(settings: &Path) -> Result<Option<String>> {
    match fs::read_to_string(settings) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let folder = settings.parent().context("no parent folder")?;
            Ok(folder.is_dir().then(String::new))
        }
        Err(error) => Err(error).with_context(|| format!("could not read {}", settings.display())),
    }
}

fn edit(agent: &Agent, change: impl FnOnce(&CstRootNode) -> Result<()>) -> Result<Outcome> {
    let settings = &agent.settings;
    let Some(before) = read(settings)? else {
        return Ok(Outcome::NoAgent);
    };
    let explain = || format!("could not edit {}", settings.display());
    let root = parse(&before).with_context(explain)?;
    change(&root).with_context(explain)?;
    let after = root.to_string();
    if after == before {
        return Ok(Outcome::AlreadyDone);
    }
    ensure!(
        without_ours(&before)? == without_ours(&after)?,
        "{}: the edit would have changed other settings, so nothing was written",
        settings.display()
    );
    replace(settings, &before, &after).with_context(explain)?;
    Ok(Outcome::Changed)
}

/// The settings with VanEck's entries and any emptied containers left out.
fn without_ours(text: &str) -> Result<Value> {
    let mut value: Value = if text.trim().is_empty() {
        json_object()
    } else {
        serde_json::from_str(text)?
    };
    if let Some(groups) = value["hooks"][EVENT].as_array_mut() {
        groups.retain_mut(|group| {
            let Some(entries) = group["hooks"].as_array_mut() else {
                return true;
            };
            let count = entries.len();
            entries.retain(|e| !e["command"].as_str().is_some_and(is_ours));
            entries.len() == count || !entries.is_empty()
        });
    }
    let hooks = &mut value["hooks"];
    if hooks[EVENT].as_array().is_none_or(Vec::is_empty)
        && let Some(hooks) = hooks.as_object_mut()
    {
        hooks.shift_remove(EVENT);
    }
    if hooks.is_null() || hooks.as_object().is_some_and(|h| h.is_empty()) {
        value
            .as_object_mut()
            .context("not a JSON object")?
            .shift_remove("hooks");
    }
    Ok(value)
}

fn json_object() -> Value {
    Value::Object(serde_json::Map::new())
}

/// Puts `after` in place of `before` without losing a save made meanwhile.
fn replace(settings: &Path, before: &str, after: &str) -> Result<()> {
    // Dotfiles are often links into a repository; edit the file they point to.
    let existing = match fs::canonicalize(settings) {
        Ok(target) => Some(target),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let target = existing.as_deref().unwrap_or(settings);
    let beside = |file: &Path, suffix: &str| {
        let mut name = file.as_os_str().to_owned();
        name.push(suffix);
        PathBuf::from(name)
    };

    // Not beside the linked file, where it could end up in a commit.
    let backup = beside(settings, ".before-vaneck");
    if existing.is_some() && !backup.exists() {
        copy(target, &backup)?;
    }
    let staged = beside(target, ".vaneck-new");
    ensure!(
        !staged.exists(),
        "an earlier edit did not finish; look at {} and delete it",
        staged.display()
    );
    let published = stage(existing.as_deref(), &staged, after).and_then(|()| {
        // After the swap `staged` holds whatever was in place at that very moment.
        let flags = existing.as_ref().map_or(RENAME_EXCL, |_| RENAME_SWAP);
        rename(&staged, target, flags)
    });
    if let Err(error) = published {
        // It may not even exist, and the first error is the one to report.
        let _ = fs::remove_file(&staged);
        return Err(error);
    }
    if existing.is_none() {
        return Ok(());
    }
    if fs::read(&staged)? == before.as_bytes() {
        return Ok(fs::remove_file(&staged)?);
    }
    rename(&staged, target, RENAME_SWAP)?;
    // Anything that is not our own text belongs to someone else: keep it.
    if fs::read(&staged)? == after.as_bytes() {
        fs::remove_file(&staged)?;
        bail!("the file changed while it was being edited; nothing was changed, try again");
    }
    bail!(
        "the file keeps changing; the latest save is in {}",
        staged.display()
    )
}

/// Writes `text` to the new file `staged`, like `existing` in all other respects.
fn stage(existing: Option<&Path>, staged: &Path, text: &str) -> Result<()> {
    let mut options = OpenOptions::new();
    match existing {
        Some(existing) => copy(existing, staged)?,
        None => {
            options.create_new(true).mode(0o600);
        }
    }
    let mut file = options.write(true).truncate(true).open(staged)?;
    file.write_all(text.as_bytes())?;
    Ok(file.sync_all()?)
}

/// Exchange the two files.
const RENAME_SWAP: c_uint = 2;
/// Fail if the destination exists.
const RENAME_EXCL: c_uint = 4;

fn rename(from: &Path, to: &Path, flags: c_uint) -> Result<()> {
    unsafe extern "C" {
        fn renamex_np(from: *const c_char, to: *const c_char, flags: c_uint) -> c_int;
    }
    let (from, to) = (c_path(from)?, c_path(to)?);
    // SAFETY: both pointers are NUL-terminated strings that outlive the call.
    check(unsafe { renamex_np(from.as_ptr(), to.as_ptr(), flags) })
}

/// Copies a file with its permissions, which `fs::copy` does without the access
/// control list. Fails if the destination exists.
fn copy(from: &Path, to: &Path) -> Result<()> {
    unsafe extern "C" {
        fn copyfile(
            from: *const c_char,
            to: *const c_char,
            state: *mut c_void,
            flags: c_uint,
        ) -> c_int;
    }
    const COPYFILE_ALL: c_uint = 0xF;
    const COPYFILE_EXCL: c_uint = 1 << 17;
    let (from, to) = (c_path(from)?, c_path(to)?);
    let state = std::ptr::null_mut();
    // SAFETY: as above; a null state asks for the defaults.
    check(unsafe {
        copyfile(
            from.as_ptr(),
            to.as_ptr(),
            state,
            COPYFILE_ALL | COPYFILE_EXCL,
        )
    })
}

fn c_path(path: &Path) -> Result<CString> {
    Ok(CString::new(path.as_os_str().as_bytes())?)
}

fn check(result: c_int) -> Result<()> {
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error().into())
    }
}
