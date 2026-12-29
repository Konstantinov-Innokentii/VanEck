//! From logged lines to the text attached to a prompt (SCR-2, MAT, SUM).

mod common;

use std::time::Duration;

use common::Session;
use vaneck::attention::{Attention, Prompt, Sample};
use vaneck::summary::{Observation, payload};
use serde_json::{Value, json};

const CAMERA: &str = "Apple Vision locates both eyes in each camera frame.";
const CHATS: &str = "The same line can appear in two chats.";
const HINGE: &str = "The hinge sensor reports the lid angle.";

fn ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

fn tracking() -> Attention {
    let attention = Attention::default();
    attention.start_tracking(ms(0));
    attention
}

/// A line read in window 1 without interruption.
fn read(attention: &Attention, at: u64, line: &str) {
    read_in(attention, at, line, 1, 0);
}

fn read_in(attention: &Attention, at: u64, line: &str, window: u32, epoch: u64) {
    attention.record(Sample {
        at: ms(at),
        window,
        epoch,
        line: line.into(),
    });
}

fn submit(attention: &Attention, chat: &str, session: &Session, at: u64) -> Option<String> {
    attention.submit(&Prompt {
        chat: chat.into(),
        transcript: Some(session.path()),
        at: ms(at),
    })
}

/// The JSON part of an attached payload.
fn items(payload: Option<String>) -> Vec<Value> {
    let payload = payload.expect("something was read");
    let json = &payload[payload.find('{').unwrap()..];
    let parsed: Value = serde_json::from_str(json).expect("valid JSON");
    parsed["attention"].as_array().unwrap().clone()
}

fn chat_with(reply: &str) -> Session {
    let mut session = Session::new();
    session.claude_reply(reply);
    session
}

#[test]
fn a_read_block_is_attached_with_its_heading_and_nearest_sentence() {
    let session = chat_with(&format!(
        "## Camera\n\nIt starts on demand. {CAMERA}\n\n{CHATS}"
    ));
    let attention = tracking();
    read(&attention, 100, "locates both eyes in each");
    read(&attention, 400, "both eyes in each camera frame.");

    let payload = submit(&attention, "a", &session, 500).unwrap();
    assert!(payload.contains("the user's gaze"), "{payload}");
    assert_eq!(
        items(Some(payload)),
        [json!({"content": "Camera", "context": CAMERA, "dwell_seconds": 0.3, "revisits": 0})]
    );
}

#[test]
fn a_block_without_a_heading_is_quoted() {
    let session = chat_with(CAMERA);
    let attention = tracking();
    read(&attention, 100, "Apple Vision locates both eyes");
    let items = items(submit(&attention, "a", &session, 500));
    let quote = items[0]["content"].as_str().unwrap().trim_end_matches('…');
    assert!(CAMERA.starts_with(quote) && quote.len() > 10, "{quote}");
}

#[test]
fn dwell_adds_up_across_lines_of_one_block_without_double_counting() {
    let session = chat_with(&format!("{CAMERA} {HINGE}\n\n{CHATS}"));
    let attention = tracking();
    read(&attention, 100, "Apple Vision locates both");
    read(&attention, 600, "eyes in each camera frame.");
    read(&attention, 1100, "hinge sensor reports the lid");
    read(&attention, 1400, CHATS);
    read(&attention, 1550, CHATS);
    read(&attention, 1700, CHATS);
    read(&attention, 2000, "Apple Vision locates both");
    read(&attention, 2200, "Apple Vision locates both");
    read(&attention, 2400, "eyes in each camera frame.");

    let items = items(submit(&attention, "a", &session, 3000));
    assert_eq!(items.len(), 2);
    // 0.5 + 0.5 on the first visit and 0.4 on the second; moves between Blocks do not count.
    assert_eq!(
        (&items[0]["dwell_seconds"], &items[0]["revisits"]),
        (&json!(1.4), &json!(1))
    );
    assert_eq!(
        (&items[1]["dwell_seconds"], &items[1]["revisits"]),
        (&json!(0.3), &json!(0))
    );
}

#[test]
fn a_gap_longer_than_a_second_is_not_dwell() {
    let session = chat_with(CAMERA);
    let attention = tracking();
    for at in [100, 1100, 2101] {
        read(&attention, at, CAMERA);
    }
    assert_eq!(
        items(submit(&attention, "a", &session, 3000))[0]["dwell_seconds"],
        1.0
    );
}

#[test]
fn a_blink_stops_the_interval_but_is_not_a_revisit() {
    let session = chat_with(CAMERA);
    let attention = tracking();
    read_in(&attention, 100, CAMERA, 1, 0);
    read_in(&attention, 400, CAMERA, 1, 0);
    read_in(&attention, 800, CAMERA, 1, 1);
    read_in(&attention, 1000, CAMERA, 1, 1);
    let items = items(submit(&attention, "a", &session, 3000));
    assert_eq!(
        (&items[0]["dwell_seconds"], &items[0]["revisits"]),
        (&json!(0.5), &json!(0))
    );
}

#[test]
fn a_window_change_stops_the_interval() {
    let session = chat_with(CAMERA);
    let attention = tracking();
    read_in(&attention, 100, CAMERA, 1, 0);
    read_in(&attention, 400, CAMERA, 2, 0);
    assert_eq!(
        items(submit(&attention, "a", &session, 3000))[0]["dwell_seconds"],
        0.0
    );
}

#[test]
fn reading_something_else_in_between_is_not_dwell() {
    let session = chat_with(CAMERA);
    let attention = tracking();
    read(&attention, 100, CAMERA);
    read(&attention, 200, CAMERA);
    for at in [300, 400, 500] {
        read(&attention, at, "A line from the terminal");
    }
    read(&attention, 700, CAMERA);
    read(&attention, 800, CAMERA);
    let items = items(submit(&attention, "a", &session, 3000));
    assert_eq!(
        (&items[0]["dwell_seconds"], &items[0]["revisits"]),
        (&json!(0.2), &json!(0))
    );
}

#[test]
fn one_or_two_looks_at_a_neighbour_do_not_interrupt_reading() {
    let session = chat_with(&format!("{CAMERA}\n\n{CHATS}\n\n{HINGE}"));
    let attention = tracking();
    // How the gaze of someone who reads the middle paragraph wobbles.
    let looks = [
        CHATS, CAMERA, CHATS, CHATS, HINGE, CAMERA, CHATS, HINGE, CHATS,
    ];
    for (at, line) in (100..).step_by(300).zip(looks) {
        read(&attention, at, line);
    }
    let items = items(submit(&attention, "a", &session, 3000));
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0]["context"], CHATS);
    assert_eq!(
        (&items[0]["dwell_seconds"], &items[0]["revisits"]),
        (&json!(2.4), &json!(0))
    );
}

#[test]
fn a_look_after_a_pause_counts_on_its_own() {
    let session = chat_with(&format!("{CAMERA}\n\n{CHATS}"));
    let attention = tracking();
    for at in [100, 400, 700] {
        read(&attention, at, CAMERA);
    }
    read(&attention, 9000, CHATS);
    assert_eq!(items(submit(&attention, "a", &session, 9100)).len(), 2);
}

#[test]
fn each_chat_has_its_own_last_prompt() {
    let (first, second) = (chat_with(CAMERA), chat_with(CHATS));
    let attention = tracking();
    read(&attention, 100, CAMERA);
    read(&attention, 400, CHATS);

    assert_eq!(
        items(submit(&attention, "a", &first, 500))[0]["context"],
        CAMERA
    );
    assert_eq!(
        items(submit(&attention, "b", &second, 600))[0]["context"],
        CHATS
    );
    assert_eq!(
        submit(&attention, "a", &first, 700),
        None,
        "nothing new was read"
    );

    read(&attention, 800, CAMERA);
    assert_eq!(items(submit(&attention, "a", &first, 900)).len(), 1);
}

#[test]
fn a_first_prompt_only_sees_reading_since_tracking_started() {
    let session = chat_with(&format!("{CAMERA}\n\n{CHATS}"));
    let attention = tracking();
    read(&attention, 100, CAMERA);
    attention.stop_tracking();
    attention.start_tracking(ms(1000));
    read(&attention, 1100, CHATS);
    let items = items(submit(&attention, "a", &session, 2000));
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["context"], CHATS);
}

#[test]
fn nothing_is_attached_when_tracking_is_off() {
    let session = chat_with(CAMERA);
    let attention = tracking();
    read(&attention, 100, CAMERA);
    attention.stop_tracking();
    read(&attention, 200, CAMERA);
    assert_eq!(submit(&attention, "a", &session, 500), None);
    assert_eq!(attention.samples().len(), 1, "a late capture is not logged");
}

#[test]
fn nothing_is_attached_without_a_transcript_or_a_match() {
    let session = chat_with(CAMERA);
    let attention = tracking();
    read(&attention, 100, "Inbox: 3 unread messages");
    assert_eq!(submit(&attention, "a", &session, 200), None);
    read(&attention, 300, CAMERA);
    let gone = Prompt {
        chat: "a".into(),
        transcript: Some("/nowhere.jsonl".into()),
        at: ms(400),
    };
    assert_eq!(attention.submit(&gone), None);
    let unnamed = Prompt {
        chat: "a".into(),
        transcript: None,
        at: ms(500),
    };
    assert_eq!(attention.submit(&unnamed), None);
}

#[test]
fn a_line_of_two_other_blocks_in_between_is_not_dwell() {
    let session = chat_with(&format!(
        "{CAMERA}\n\nRun the tests again.\n\nRun the tests again."
    ));
    let attention = tracking();
    read(&attention, 100, CAMERA);
    read(&attention, 200, CAMERA);
    for at in [300, 400, 500] {
        read(&attention, at, "Run the tests again.");
    }
    read(&attention, 700, CAMERA);
    read(&attention, 800, CAMERA);
    let items = items(submit(&attention, "a", &session, 3000));
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(
        (&items[0]["dwell_seconds"], &items[0]["revisits"]),
        (&json!(0.2), &json!(0))
    );
}

#[test]
fn neighbouring_lines_decide_between_blocks_with_the_same_line() {
    let session = chat_with(&format!(
        "{CAMERA} Run the tests again.\n\n{CHATS} Run the tests again."
    ));
    let attention = tracking();
    read(&attention, 100, "Run the tests again.");
    read(&attention, 400, "line can appear in two chats.");
    let items = items(submit(&attention, "a", &session, 500));
    assert_eq!(items.len(), 1);
    assert_eq!(
        (&items[0]["dwell_seconds"], &items[0]["revisits"]),
        (&json!(0.3), &json!(0))
    );
    assert!(
        items[0]["content"]
            .as_str()
            .unwrap()
            .starts_with("The same line"),
        "{items:?}"
    );
}

#[test]
fn a_neighbour_in_the_same_block_outweighs_a_closer_one_from_the_chat_shown_before() {
    let first = chat_with(&format!("{CAMERA}\n\nRun the tests again."));
    let second = chat_with(&format!("{CHATS} Run the tests again."));
    let attention = tracking();
    submit(&attention, "a", &first, 10);
    submit(&attention, "b", &second, 20);
    read(&attention, 100, CAMERA);
    // The user switches the terminal's tab to the second chat.
    read(&attention, 300, "Run the tests again.");
    read(&attention, 900, "line can appear in two chats.");

    let in_second = items(submit(&attention, "b", &second, 1000));
    assert_eq!(in_second.len(), 1, "{in_second:?}");
    assert_eq!(in_second[0]["dwell_seconds"], 0.6);
}

#[test]
fn an_ambiguous_line_without_helpful_neighbours_is_skipped() {
    let mut session = chat_with("Run the tests again.");
    session.claude_reply("Run the tests again.");
    let attention = tracking();
    read(&attention, 100, "Run the tests again.");
    read_in(&attention, 400, CAMERA, 2, 0);
    assert_eq!(submit(&attention, "a", &session, 500), None);
}

#[test]
fn a_line_shown_in_two_chats_goes_to_the_chat_of_its_neighbours() {
    let first = chat_with(&format!("{CAMERA}\n\nRun the tests again."));
    let second = chat_with(&format!("{CHATS}\n\nRun the tests again."));
    let attention = tracking();
    // Both chats become known with their first prompt.
    submit(&attention, "a", &first, 10);
    submit(&attention, "b", &second, 20);
    read(&attention, 100, CHATS);
    read(&attention, 200, CHATS);
    read(&attention, 400, "Run the tests again.");
    read(&attention, 500, "Run the tests again.");

    assert_eq!(submit(&attention, "a", &first, 600), None);
    let in_second = items(submit(&attention, "b", &second, 700));
    assert_eq!(in_second.len(), 2, "{in_second:?}");
}

#[test]
fn terminal_decoration_does_not_prevent_a_match() {
    let mut session = chat_with(&format!("- {CAMERA}"));
    session.claude_tool(
        "Write",
        json!({"file_path": "/p/a.rs", "content": "let angle = lid.read();"}),
        false,
    );
    let attention = tracking();
    read(&attention, 100, &format!("⏺ │ {CAMERA} │"));
    read(&attention, 200, &format!("⏺ │ {CAMERA} │"));
    read(&attention, 400, "12 + let angle = lid.read();");
    read(&attention, 500, "12 + let angle = lid.read();");
    assert_eq!(items(submit(&attention, "a", &session, 600)).len(), 2);
}

#[test]
fn the_log_drops_its_oldest_lines_when_full() {
    let attention = tracking();
    for at in 0..=Attention::CAPACITY as u64 {
        read(&attention, at + 1, "line");
    }
    let samples = attention.samples();
    assert_eq!(samples.len(), Attention::CAPACITY);
    assert_eq!(samples[0].at, ms(2));
}

fn observation(content: &str, dwell_ms: u64, revisits: u32) -> Observation {
    Observation {
        content: content.into(),
        context: Some(format!("Context of {content}. {}", "слово ".repeat(12))),
        dwell: ms(dwell_ms),
        revisits,
    }
}

#[test]
fn items_are_ordered_by_dwell_then_revisits() {
    let shown = items(payload(vec![
        observation("short", 900, 9),
        observation("tie, fewer", 4_010, 1),
        observation("tie, more", 3_990, 2),
        observation("long", 8_200, 0),
    ]));
    let order: Vec<&str> = shown
        .iter()
        .map(|i| i["content"].as_str().unwrap())
        .collect();
    assert_eq!(order, ["long", "tie, more", "tie, fewer", "short"]);
}

#[test]
fn contexts_of_lower_ranked_items_go_first() {
    let shown = items(payload(
        (0..6)
            .map(|i| observation(&format!("Block {i}"), 9000 - i * 1000, 0))
            .collect(),
    ));
    assert_eq!(shown.len(), 6);
    assert!(shown[0].get("context").is_some());
    assert!(shown[5].get("context").is_none());
}

#[test]
fn many_items_fit_the_limit_after_escaping_and_stay_valid() {
    // Quotes, newlines and backslashes double in JSON; emoji are one character.
    let content = "\"path\\to\\file\"\n\t👁 глаз";
    let many = (0..60)
        .map(|i| observation(content, 60_000 - i * 100, 0))
        .collect();
    let payload = payload(many).unwrap();
    let length = payload.chars().count();
    assert!((700..=800).contains(&length), "{length} characters");
    let shown = items(Some(payload));
    assert!(shown.iter().all(|i| i["content"] == content));
    assert_eq!(
        shown[0]["dwell_seconds"], 60.0,
        "the most-read Block survives"
    );
}

#[test]
fn no_observations_make_no_payload() {
    assert_eq!(payload(Vec::new()), None);
}
