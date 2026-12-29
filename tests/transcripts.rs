//! Which text of a session file becomes a Block (SPEC "Terms", MAT-2).

mod common;

use common::Session;
use vaneck::blocks::Line;
use vaneck::text::normalize;
use vaneck::transcript::Transcript;
use serde_json::json;

fn read(session: &Session) -> Transcript {
    let mut transcript = Transcript::new(session.path());
    transcript.refresh().unwrap();
    transcript
}

/// Heading or opening words of each Block, in order.
fn openings(transcript: &Transcript) -> Vec<&str> {
    transcript
        .entries()
        .iter()
        .map(|e| e.block.heading.as_deref().unwrap_or(e.block.opening()))
        .collect()
}

/// How many Blocks contain the line.
fn matches(transcript: &Transcript, line: &str) -> usize {
    let line = normalize(line);
    let line = Line::new(&line).unwrap();
    transcript
        .entries()
        .iter()
        .filter(|e| e.block.find(&line).is_some())
        .count()
}

#[test]
fn a_reply_splits_into_paragraphs_list_items_code_and_table_rows() {
    let mut session = Session::new();
    session.claude_reply(
        "## Camera\n\nApple Vision locates\nboth eyes.\n\nSecond paragraph.\n\n\
         - **Lid.** Tilting is fine.\n- Plain item\n  - Nested item\n\n\
         ```rust\nlet a = 1;\n\nlet b = 2;\n```\n\n\
         | Name | Use |\n|---|---|\n| hinge | angle |\n",
    );
    assert_eq!(
        openings(&read(&session)),
        [
            "Camera",
            "Second paragraph.",
            "Lid",
            "Plain item",
            "Nested item",
            "let a = 1;",
            "Name Use",
            "hinge angle"
        ]
    );
}

#[test]
fn a_line_matches_however_the_paragraph_wraps_and_is_marked_up() {
    let mut session = Session::new();
    session.claude_reply("VanEck **estimates** the `gaze point` on\nthe [built-in display](https://x.test) of the Mac.");
    let transcript = read(&session);
    assert_eq!(
        matches(&transcript, "ESTIMATES the  gaze point on the built-in"),
        1
    );
    assert_eq!(
        matches(&transcript, "VanEck **estimates** the `gaze"),
        1,
        "raw source"
    );
    assert_eq!(matches(&transcript, "estimates a gaze point"), 0);
}

#[test]
fn a_short_word_does_not_match_inside_a_longer_one() {
    let mut session = Session::new();
    session.claude_reply("Restart the app.");
    let transcript = read(&session);
    assert_eq!(matches(&transcript, "art"), 0);
    assert_eq!(matches(&transcript, "the app"), 1);
}

#[test]
fn russian_replies_match() {
    let mut session = Session::new();
    session.claude_reply("Камера находит оба глаза. Крышку можно наклонять.");
    assert_eq!(matches(&read(&session), "КРЫШКУ можно  наклонять"), 1);
}

#[test]
fn claude_edits_count_once_they_succeed() {
    let mut session = Session::new();
    session
        .claude_tool(
            "Write",
            json!({"file_path": "/p/a.rs", "content": "fn first() {}\n\nfn second() {}\n"}),
            false,
        )
        .claude_tool(
            "Edit",
            json!({"file_path": "/p/b.rs", "old_string": "old()", "new_string": "fn third() {}"}),
            false,
        )
        .claude_tool(
            "Edit",
            json!({"file_path": "/p/c.rs", "old_string": "x", "new_string": "fn rejected() {}"}),
            true,
        );
    let transcript = read(&session);
    assert_eq!(
        openings(&transcript),
        ["fn first() {}", "fn second() {}", "fn third() {}"]
    );
    assert_eq!(matches(&transcript, "old()"), 0);
}

#[test]
fn an_edit_inside_a_line_counts_as_the_whole_line() {
    let mut session = Session::new();
    session.claude_edit(
        json!({"file_path": "/p/a.rs", "old_string": "false", "new_string": "true"}),
        json!([{"oldStart": 7, "oldLines": 3, "newStart": 7, "newLines": 3, "lines": [
            " fn unrelated() {}",
            " ",
            "-const ENABLED: bool = false;",
            "+const ENABLED: bool = true;"
        ]}]),
    );
    let transcript = read(&session);
    assert_eq!(matches(&transcript, "const ENABLED: bool = true;"), 1);
    assert_eq!(matches(&transcript, "const ENABLED: bool = false;"), 0);
    assert_eq!(matches(&transcript, "fn unrelated() {}"), 0);
}

#[test]
fn files_written_from_the_shell_are_edits() {
    let mut session = Session::new();
    let script = "cd /p && cat > notes.md <<'EOF'\n# Plan\n\nShip on Friday.\nEOF\necho done";
    session
        .claude_tool(
            "Bash",
            json!({"command": script, "description": "Write notes"}),
            false,
        )
        .claude_tool(
            "Bash",
            json!({"command": "python3 - <<'EOF' > out.txt\nprint('not a file')\nEOF"}),
            false,
        );
    assert_eq!(openings(&read(&session)), ["Plan"]);
}

#[test]
fn rewriting_a_file_does_not_duplicate_its_unchanged_paragraphs() {
    let mut session = Session::new();
    for ending in ["one()", "two()"] {
        let content = format!("shared()\n\nshared()\n\n{ending}\n");
        session.claude_tool(
            "Write",
            json!({"file_path": "/p/a.rs", "content": content}),
            false,
        );
    }
    assert_eq!(
        openings(&read(&session)),
        ["shared()", "shared()", "one()", "two()"]
    );
}

#[test]
fn repeated_text_in_separate_replies_stays_separate() {
    let mut session = Session::new();
    session
        .claude_reply("All tests pass.")
        .claude_reply("All tests pass.");
    assert_eq!(matches(&read(&session), "All tests pass."), 2);
}

#[test]
fn artifact_captions_are_blocks() {
    let mut session = Session::new();
    let page = "<html><head><style>p{color:red}</style></head><body><h1>Gaze map</h1>\
                <p>Where <b>people</b> look</p><svg><text>Left eye</text></svg>\
                <figure><img src=x><figcaption>Dwell by Block</figcaption></figure></body></html>";
    session
        .claude_tool(
            "mcp__claude-artifacts__publish_version",
            json!({"title": "Map", "content": page}),
            false,
        )
        .claude_tool(
            "mcp__claude-artifacts__edit_version",
            json!({"slug": "s", "base_version": "v", "edits": [
                {"old_text": "<p>a</p>", "new_text": "<button>Start again</button>"}
            ]}),
            false,
        );
    let transcript = read(&session);
    assert_eq!(
        openings(&transcript),
        ["Gaze map", "Left eye", "Dwell by Block", "Start again"]
    );
    assert_eq!(matches(&transcript, "Where people look"), 1);
}

#[test]
fn codex_replies_and_file_changes_are_blocks() {
    let mut session = Session::new();
    session
        .codex_reply("Two chats can show the same line.")
        .codex_change("/p/new.md", json!({"type": "add", "content": "# Title\n\nBody text.\n"}))
        .codex_change("/p/gone.rs", json!({"type": "delete", "content": "fn removed() {}"}))
        .codex_change(
            "/p/a.rs",
            json!({"type": "update", "move_path": null, "unified_diff":
                "@@ -1,4 +1,4 @@\n fn untouched() {}\n \n-let old = 1;\n+let new = 2;\n keep_going();\n"}),
        );
    let transcript = read(&session);
    assert_eq!(
        openings(&transcript),
        ["Two chats can show the same line.", "Title", "let new = 2;"]
    );
    assert_eq!(
        matches(&transcript, "let new = 2; keep_going();"),
        1,
        "context completes the paragraph"
    );
}

#[test]
fn apply_patch_calls_and_their_file_change_are_one_edit() {
    let mut session = Session::new();
    let patch = "*** Begin Patch\n*** Update File: src/a.rs\n@@\n-old();\n+fresh();\n*** End Patch";
    let result = |text: &str, id: &str| {
        json!({"type": "response_item", "payload": {
        "type": "custom_tool_call_output", "call_id": id, "output": text}})
    };
    let call = |id: &str, input: &str| {
        json!({"type": "response_item", "payload": {
        "type": "custom_tool_call", "call_id": id, "name": "apply_patch", "input": input}})
    };
    session
        .append(json!({"type": "session_meta", "payload": {"cwd": "/p"}}))
        .append(call("1", patch))
        .append(result(
            "Success. Updated the following files:\nM src/a.rs",
            "1",
        ))
        .codex_change(
            "/p/src/a.rs",
            json!({"type": "update", "unified_diff": "@@ -1 +1 @@\n-old();\n+fresh();\n"}),
        )
        .append(call("2", &patch.replace("fresh", "refused")))
        .append(result("apply_patch verification failed", "2"));
    assert_eq!(openings(&read(&session)), ["fresh();"]);
}

#[test]
fn only_new_and_complete_lines_are_read() {
    let mut session = Session::new();
    session.claude_reply("First reply.");
    let mut transcript = read(&session);

    session
        .claude_reply("Second reply.")
        .append_raw(r#"{"type":"assistant","mess"#);
    transcript.refresh().unwrap();
    assert_eq!(openings(&transcript), ["First reply.", "Second reply."]);

    session.append_raw("age\":{\"content\":[{\"type\":\"text\",\"text\":\"Third reply.\"}]}}\n");
    transcript.refresh().unwrap();
    assert_eq!(
        openings(&transcript),
        ["First reply.", "Second reply.", "Third reply."]
    );
}
