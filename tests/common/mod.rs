//! Session files in the shape Claude Code and Codex write them.
#![allow(dead_code)]

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;

use serde_json::{Value, json};
use tempfile::TempDir;

pub struct Session {
    folder: TempDir,
    calls: u32,
}

impl Session {
    pub fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("session.jsonl"), "").unwrap();
        Self { folder, calls: 0 }
    }

    pub fn path(&self) -> PathBuf {
        self.folder.path().join("session.jsonl")
    }

    pub fn append(&mut self, record: Value) -> &mut Self {
        self.append_raw(&format!("{record}\n"))
    }

    pub fn append_raw(&mut self, text: &str) -> &mut Self {
        let mut file = OpenOptions::new().append(true).open(self.path()).unwrap();
        file.write_all(text.as_bytes()).unwrap();
        self
    }

    pub fn claude_reply(&mut self, text: &str) -> &mut Self {
        self.append(json!({
            "parentUuid": null, "isSidechain": false, "type": "assistant",
            "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}
        }))
    }

    /// A Claude Code tool call and its result.
    pub fn claude_tool(&mut self, name: &str, input: Value, failed: bool) -> &mut Self {
        self.calls += 1;
        let id = format!("toolu_{}", self.calls);
        self.append(json!({
            "isSidechain": false, "type": "assistant",
            "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": id, "name": name, "input": input}
            ]}
        }));
        self.append(json!({
            "isSidechain": false, "type": "user",
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": id, "content": "done", "is_error": failed}
            ]}
        }))
    }

    /// A successful `Edit`, recorded with the lines it changed.
    pub fn claude_edit(&mut self, input: Value, structured_patch: Value) -> &mut Self {
        self.append(json!({
            "isSidechain": false, "type": "assistant",
            "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": "toolu_edit", "name": "Edit", "input": input}
            ]}
        }));
        self.append(json!({
            "isSidechain": false, "type": "user",
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_edit", "content": "done"}
            ]},
            "toolUseResult": {"structuredPatch": structured_patch}
        }))
    }

    pub fn codex_reply(&mut self, text: &str) -> &mut Self {
        // Codex writes every reply twice; only one of them may count.
        self.append(json!({"type": "event_msg", "payload": {
            "type": "item_completed",
            "item": {"type": "AgentMessage", "content": [{"type": "Text", "text": text}]}
        }}));
        self.append(json!({"type": "response_item", "payload": {
            "type": "message", "role": "assistant", "phase": "final_answer",
            "content": [{"type": "output_text", "text": text}]
        }}))
    }

    pub fn codex_change(&mut self, path: &str, change: Value) -> &mut Self {
        self.append(json!({"type": "event_msg", "payload": {
            "type": "item_completed",
            "item": {"type": "FileChange", "status": "completed", "changes": {path: change}}
        }}))
    }
}
