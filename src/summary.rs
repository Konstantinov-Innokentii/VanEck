//! Serialises observations into the text attached to a prompt.

use std::cmp::Reverse;
use std::time::Duration;

use serde::Serialize;

/// Upper bound for the instruction and JSON together, in Unicode characters.
pub const LIMIT: usize = 800;

const INSTRUCTION: &str = "Where the user's gaze rested in your earlier output. \
    Dwell can mean interest, confusion or dense text; parts not listed imply nothing.\n";

/// How the user read one Block since the chat's previous prompt.
#[derive(Clone, Debug, PartialEq)]
pub struct Observation {
    pub content: String,
    pub context: Option<String>,
    pub dwell: Duration,
    pub revisits: u32,
}

#[derive(Serialize)]
struct Item<'a> {
    content: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    context: Option<&'a str>,
    dwell_seconds: f64,
    revisits: u32,
}

impl Observation {
    /// Dwell in tenths of a second, the precision shown to the agent.
    fn tenths(&self) -> u64 {
        ((self.dwell.as_millis() + 50) / 100) as u64
    }

    fn json(&self) -> String {
        let item = Item {
            content: &self.content,
            context: self.context.as_deref(),
            dwell_seconds: self.tenths() as f64 / 10.0,
            revisits: self.revisits,
        };
        serde_json::to_string(&item).expect("strings and numbers always serialise")
    }
}

/// The instruction followed by the JSON list, most-read Blocks first, cut to
/// [`LIMIT`]. Returns none when there is nothing to say.
pub fn payload(mut observations: Vec<Observation>) -> Option<String> {
    const OPEN: &str = r#"{"attention":["#;
    const CLOSE: &str = "]}";

    observations.sort_by_key(|o| Reverse((o.tenths(), o.revisits)));
    let mut items: Vec<String> = observations.iter().map(Observation::json).collect();
    let size = |text: &str| text.chars().count();
    let commas = items.len().saturating_sub(1);
    let mut length = size(INSTRUCTION) + size(OPEN) + size(CLOSE) + commas;
    length += items.iter().map(|item| size(item)).sum::<usize>();

    for (observation, item) in observations.iter_mut().zip(&mut items).rev() {
        if length <= LIMIT {
            break;
        }
        length -= size(item);
        observation.context = None;
        *item = observation.json();
        length += size(item);
    }
    while length > LIMIT {
        // The item and the comma before it.
        length -= size(&items.pop()?) + 1;
    }
    (!items.is_empty()).then(|| format!("{INSTRUCTION}{OPEN}{}{CLOSE}", items.join(",")))
}
