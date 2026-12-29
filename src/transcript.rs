//! Reads Claude Code and Codex session files into Blocks, incrementally.

use std::collections::HashMap;
use std::fs::File;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, BufRead, BufReader, Seek, SeekFrom};
use std::ops::Range;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use memchr::memmem;
use serde_json::Value;

use crate::blocks::{Block, Kind, split};

/// The Blocks of one chat, kept up to date with its session file.
#[derive(Debug)]
pub struct Transcript {
    path: PathBuf,
    inode: u64,
    /// Everything before this byte has been read.
    offset: u64,
    entries: Vec<Entry>,
    /// Blocks of file edits by file, text, and occurrence within the edit.
    edited: HashMap<u64, usize>,
    /// Claude and Codex tool calls whose outcome is not known yet.
    pending: HashMap<String, Vec<Edit>>,
    messages: u32,
    cwd: PathBuf,
}

#[derive(Debug)]
pub struct Entry {
    pub block: Block,
    /// The reply or edit the Block was last seen in.
    pub message: u32,
}

/// New text of one file.
#[derive(Debug, PartialEq)]
struct Edit {
    path: PathBuf,
    kind: Kind,
    text: String,
    /// The parts of `text` that the agent changed; none means all of it.
    changed: Option<Vec<Range<usize>>>,
    /// `text` may start or end in the middle of a line.
    partial: bool,
}

impl Edit {
    fn new(path: impl Into<PathBuf>, text: impl Into<String>) -> Self {
        let path = path.into();
        Self {
            kind: Kind::of(&path),
            path,
            text: text.into(),
            changed: None,
            partial: false,
        }
    }

    fn partial(path: impl Into<PathBuf>, text: impl Into<String>) -> Self {
        Self {
            partial: true,
            ..Self::new(path, text)
        }
    }
}

impl Transcript {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            inode: 0,
            offset: 0,
            entries: Vec::new(),
            edited: HashMap::new(),
            pending: HashMap::new(),
            messages: 0,
            cwd: PathBuf::new(),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Reads whatever was appended to the session file since the last call.
    pub fn refresh(&mut self) -> io::Result<()> {
        let file = File::open(&self.path)?;
        let meta = file.metadata()?;
        if meta.ino() != self.inode || meta.len() < self.offset {
            *self = Self::new(std::mem::take(&mut self.path));
            self.inode = meta.ino();
        }
        let mut reader = BufReader::with_capacity(1 << 20, file);
        reader.seek(SeekFrom::Start(self.offset))?;
        let mut line = Vec::new();
        loop {
            line.clear();
            let read = reader.read_until(b'\n', &mut line)?;
            // The agent may still be writing the last line.
            if line.last() != Some(&b'\n') {
                return Ok(());
            }
            self.offset += read as u64;
            if self.is_relevant(&line)
                && let Ok(record) = serde_json::from_slice(&line)
            {
                self.read(&record);
            }
        }
    }

    /// Cheap check that skips most of a session file without parsing it.
    fn is_relevant(&self, line: &[u8]) -> bool {
        let has = |needle: &str| memmem::find(line, needle.as_bytes()).is_some();
        has("\"assistant\"")
            || has("\"FileChange\"")
            || has("\"apply_patch\"")
            || has("\"session_meta\"")
            || (has("\"CommandExecution\"") && has("<<"))
            || (!self.pending.is_empty() && (has("\"tool_result\"") || has("_call_output\"")))
    }

    fn read(&mut self, record: &Value) {
        match record.get("payload") {
            Some(payload) => self.read_codex(payload),
            None => self.read_claude(record),
        }
    }

    fn read_claude(&mut self, record: &Value) {
        // Subagents talk to the main agent, not to the user.
        if record["isSidechain"] == true {
            return;
        }
        let content = &record["message"]["content"];
        let parts = content.as_array().map_or(&[][..], Vec::as_slice);
        match record["type"].as_str() {
            Some("assistant") => {
                if let Some(text) = content.as_str() {
                    self.add_reply(text);
                }
                for part in parts {
                    match part["type"].as_str() {
                        Some("text") => self.add_reply(string(&part["text"])),
                        Some("tool_use") => {
                            let edits = claude_edits(string(&part["name"]), &part["input"]);
                            self.expect(&part["id"], edits);
                        }
                        _ => {}
                    }
                }
            }
            Some("user") => {
                let results: Vec<&Value> = parts
                    .iter()
                    .filter(|p| p["type"] == "tool_result")
                    .collect();
                if let [only] = results[..] {
                    self.complete_lines(&only["tool_use_id"], &record["toolUseResult"]);
                }
                for part in results {
                    self.settle(&part["tool_use_id"], part["is_error"] != true);
                }
            }
            _ => {}
        }
    }

    fn read_codex(&mut self, payload: &Value) {
        let item = &payload["item"];
        match payload["type"].as_str() {
            Some("message") if payload["role"] == "assistant" => {
                for part in payload["content"].as_array().into_iter().flatten() {
                    self.add_reply(string(&part["text"]));
                }
            }
            Some("item_completed") if item["type"] == "FileChange" => {
                if item["status"] == "completed" {
                    let edits = item["changes"].as_object().into_iter().flatten();
                    self.add_edits(
                        edits
                            .filter_map(|(path, c)| codex_change(path, c))
                            .collect(),
                    );
                }
            }
            Some("item_completed") if item["type"] == "CommandExecution" => {
                if item["exit_code"] == 0 {
                    let script = item["command"].as_array().and_then(|c| c.last());
                    self.add_edits(heredocs(script.map_or("", string)));
                }
            }
            Some("custom_tool_call") if payload["name"] == "apply_patch" => {
                let edits = patch_edits(string(&payload["input"]), &self.cwd);
                self.expect(&payload["call_id"], edits);
            }
            Some("custom_tool_call_output") => {
                let done = payload["output"].to_string().contains("Success");
                self.settle(&payload["call_id"], done);
            }
            None => {
                if let Some(cwd) = payload["cwd"].as_str() {
                    self.cwd = cwd.into();
                }
            }
            _ => {}
        }
    }

    fn add_reply(&mut self, text: &str) {
        let blocks = split(Kind::Markdown, text, None);
        self.messages += 1;
        let message = self.messages;
        self.entries
            .extend(blocks.into_iter().map(|block| Entry { block, message }));
    }

    fn expect(&mut self, call: &Value, edits: Vec<Edit>) {
        if !edits.is_empty() {
            self.pending.insert(string(call).to_owned(), edits);
        }
    }

    /// Replaces the fragment an `Edit` call typed by the whole lines it changed,
    /// which is what the user sees.
    fn complete_lines(&mut self, call: &Value, result: &Value) {
        let hunks = result["structuredPatch"].as_array().into_iter().flatten();
        let lines: Vec<&str> = hunks
            .flat_map(|hunk| {
                let lines = hunk["lines"].as_array().into_iter().flatten();
                std::iter::once("@@").chain(lines.map(string))
            })
            .collect();
        if let Some(edits) = self.pending.get_mut(string(call))
            && let Some(first) = edits.first_mut()
            && first.partial
            && !lines.is_empty()
        {
            // All replacements of one call are in the same file.
            let whole = diff_edit(first.path.clone(), lines.into_iter());
            *edits = vec![whole];
        }
    }

    fn settle(&mut self, call: &Value, succeeded: bool) {
        if let Some(edits) = self.pending.remove(string(call))
            && succeeded
        {
            self.add_edits(edits);
        }
    }

    fn add_edits(&mut self, edits: Vec<Edit>) {
        for edit in edits {
            self.messages += 1;
            let mut seen: HashMap<u64, u32> = HashMap::new();
            for block in split(edit.kind, &edit.text, edit.changed.as_deref()) {
                // The same paragraph of the same file is one Block, however
                // often the agent rewrites the file around it.
                let nth = seen.entry(hash(&block.key())).or_default();
                let key = hash(&(&edit.path, block.key(), *nth));
                *nth += 1;
                match self.edited.get(&key) {
                    Some(&index) => self.entries[index].message = self.messages,
                    None => {
                        self.edited.insert(key, self.entries.len());
                        self.entries.push(Entry {
                            block,
                            message: self.messages,
                        });
                    }
                }
            }
        }
    }
}

fn string(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

fn hash(value: &impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

fn claude_edits(tool: &str, input: &Value) -> Vec<Edit> {
    let path = string(&input["file_path"]);
    match tool {
        "Write" => vec![Edit::new(path, string(&input["content"]))],
        "Edit" => vec![Edit::partial(path, string(&input["new_string"]))],
        "MultiEdit" => replacements(path, &input["edits"], "new_string"),
        "NotebookEdit" => {
            let mut edit = Edit::new(
                string(&input["notebook_path"]),
                string(&input["new_source"]),
            );
            if input["cell_type"] == "markdown" {
                edit.kind = Kind::Markdown;
            }
            vec![edit]
        }
        "Bash" => heredocs(string(&input["command"])),
        tool if tool.contains("rtifact") => artifact_edits(input),
        _ => Vec::new(),
    }
}

/// Artifact pages published or edited through a tool call. Pages published from
/// a file on disk are covered by the edit that wrote the file.
fn artifact_edits(input: &Value) -> Vec<Edit> {
    let file = input["path"].as_str().unwrap_or("index.html");
    let path = format!("artifact:{}/{file}", string(&input["slug"]));
    let mut edits = replacements(&path, &input["edits"], "new_text");
    for field in ["content", "new_str"] {
        if let Some(text) = input[field].as_str() {
            edits.push(Edit::new(&path, text));
        }
    }
    // Values stored in an artifact's database are captions, not source files.
    for edit in &mut edits {
        if edit.kind == Kind::Code && edit.path.extension().is_none() {
            edit.kind = Kind::Html;
        }
    }
    edits
}

fn replacements(path: &str, edits: &Value, field: &str) -> Vec<Edit> {
    let edits = edits.as_array().into_iter().flatten();
    edits
        .filter_map(|edit| Some(Edit::partial(path, edit[field].as_str()?)))
        .collect()
}

fn codex_change(path: &str, change: &Value) -> Option<Edit> {
    match change["type"].as_str()? {
        "add" => Some(Edit::new(path, change["content"].as_str()?)),
        "update" => {
            let path = change["move_path"].as_str().unwrap_or(path);
            Some(diff_edit(
                path.into(),
                change["unified_diff"].as_str()?.lines(),
            ))
        }
        _ => None,
    }
}

/// Rebuilds the new text of a file around the changed lines of a diff.
fn diff_edit<'a>(path: PathBuf, lines: impl Iterator<Item = &'a str>) -> Edit {
    let mut edit = Edit::new(path, "");
    let mut changed: Vec<Range<usize>> = Vec::new();
    for line in lines {
        let start = edit.text.len();
        if line.starts_with("@@") {
            // Hunks come from different places; keep their paragraphs apart.
            edit.text.push_str("\n\n");
        } else if let Some(added) = line.strip_prefix('+') {
            edit.text.push_str(added);
            edit.text.push('\n');
            changed.push(start..edit.text.len());
        } else if !line.starts_with(['-', '\\']) {
            edit.text.push_str(line.strip_prefix(' ').unwrap_or(line));
            edit.text.push('\n');
        }
    }
    edit.changed = Some(changed);
    edit
}

/// Parses the `*** Begin Patch` format of Codex's `apply_patch` tool.
fn patch_edits(patch: &str, cwd: &Path) -> Vec<Edit> {
    let mut files: Vec<(PathBuf, Vec<&str>)> = Vec::new();
    for line in patch.lines() {
        if let Some(header) = line.strip_prefix("*** ") {
            let path = |p: &str| cwd.join(p.trim());
            if let Some(name) = header
                .strip_prefix("Add File: ")
                .or_else(|| header.strip_prefix("Update File: "))
            {
                files.push((path(name), Vec::new()));
            } else if let Some(name) = header.strip_prefix("Move to: ")
                && let Some(file) = files.last_mut()
            {
                file.0 = path(name);
            }
        } else if let Some((_, lines)) = files.last_mut() {
            lines.push(line);
        }
    }
    let edit = |(path, lines): (_, Vec<&str>)| diff_edit(path, lines.into_iter());
    files.into_iter().map(edit).collect()
}

/// Files written by a shell script with `cat > file <<'EOF'` or `tee file <<EOF`.
fn heredocs(script: &str) -> Vec<Edit> {
    let mut edits = Vec::new();
    let mut lines = script.split_inclusive('\n');
    while let Some(line) = lines.next() {
        let Some((command, rest)) = line.split_once("<<") else {
            continue;
        };
        let (rest, indented) = match rest.strip_prefix('-') {
            Some(rest) => (rest, true),
            None => (rest, false),
        };
        let quoted = rest.trim_start().trim_start_matches(['\'', '"', '\\']);
        let end = quoted
            .find(|c: char| !(c.is_alphanumeric() || c == '_'))
            .unwrap_or(quoted.len());
        let (delimiter, after) = quoted.split_at(end);
        if delimiter.is_empty() {
            continue;
        }
        let mut body = String::new();
        for line in lines.by_ref() {
            let line = if indented {
                line.trim_start_matches('\t')
            } else {
                line
            };
            if line.trim_end() == delimiter {
                break;
            }
            body.push_str(line);
        }
        // Only `cat` and `tee` copy the text as is; `python <<EOF > out` does not.
        let reader = command
            .rsplit(['|', ';', '&', '('])
            .next()
            .unwrap_or("")
            .trim_start();
        if reader.starts_with("cat") || reader.starts_with("tee ") {
            let target = output_file(reader).or_else(|| output_file(after));
            edits.extend(target.map(|path| Edit::new(path, body)));
        }
    }
    edits
}

/// The file a `cat` or `tee` command writes to.
fn output_file(command: &str) -> Option<&str> {
    let target = match command.split_once('>') {
        Some((before, _)) if before.ends_with(|c: char| c.is_ascii_digit()) => None,
        Some((_, target)) => Some(target.trim_start_matches('>')),
        None => command
            .trim_start_matches(['|', ' '])
            .strip_prefix("tee ")
            .map(|rest| rest.trim_start().trim_start_matches("-a ")),
    }?;
    let target = target.split_whitespace().next()?.trim_matches(['\'', '"']);
    (!target.is_empty() && !target.starts_with("/dev/")).then_some(target)
}
