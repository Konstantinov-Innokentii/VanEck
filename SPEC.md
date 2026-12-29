# VanEck

*For agents: this spec is the source of truth. Where it disagrees with the code, the code is wrong. Don't edit the spec unless explicitly asked.*

VanEck is a macOS app that tracks which parts of an AI agent's output hold the user's gaze while reading, so Codex and Claude Code can explain those parts in greater detail on the next prompt. VanEck estimates the gaze point on the built-in display, reads nearby text in the active window into a local log, matches read lines to Blocks in the target chat when the user submits a prompt, attaches a bounded attention summary, and exposes tracking controls in the menu bar.

An explicit question always overrides gaze data.

Unread text implies nothing about the user's interest.

VanEck records observations locally without calling a language model while the user reads, leaving interpretation to the agent's model on the next prompt because a long dwell can reflect interest, confusion, or a dense passage.

Attention shifts detail toward observed Blocks at the expense of others without increasing reply length or rewriting chat history.

## Terms

Block: a paragraph, fenced code snippet, or artifact element caption in an agent's reply or file edit, regardless of how lines wrap on screen.

## Gaze tracking

VanEck uses the built-in camera to estimate where the user is looking on the Mac's built-in display.

### Requirements

GAZ-1. VanEck runs an initial on-screen target calibration on the built-in display before tracking is used for the first time, and whenever the user starts calibration again.

GAZ-2. When the user changes the laptop lid angle, VanEck keeps gaze coordinates aligned with the built-in display without requiring recalibration.

GAZ-3. When the camera cannot detect both eyes, VanEck reports no gaze point until both eyes are visible again.

### Implementation

Apple Vision locates both eyes in each camera frame, the Screen Eye Tracking Core ML model reconstructs 3D eye models, and Rust projects the gaze point onto the built-in display.

## Screen reading

While tracking is active and a gaze point is present, VanEck periodically samples the text under the user's gaze in the active window of any frontmost application.

### Requirements

SCR-1. Each sample selects at most one recognized line: the line closest to the gaze point.

SCR-2. VanEck appends each recognized line, its timestamp, and its window to a fixed-capacity in-memory log, dropping the oldest entries when full.

### Implementation

ScreenCaptureKit captures up to 520 × 190 points around the gaze point within the active window, and Apple Vision recognizes text in the captured image.

## Chat matching

When the user submits a prompt in Codex or Claude Code, VanEck matches recent logged lines against that chat's transcript to find which Blocks the user read, without manual binding between windows or tabs.

### Requirements

MAT-1. VanEck records the last prompt submission time separately for each chat. When the user submits a prompt, VanEck inspects samples recorded after that chat's previous prompt, or since tracking started on the first prompt in that chat. When the user submits a prompt in one chat, VanEck keeps samples for other open chats available. When the user submits another prompt in the same chat without new reading, VanEck adds nothing.

MAT-2. VanEck matches each full recognized line against the agent's replies and file edits in the target chat's transcript, ignoring case and extra whitespace.

MAT-2.1. When a line matches multiple Blocks or multiple known chats, VanEck checks neighboring logged lines to resolve the match. If multiple candidates remain, VanEck skips the sample.

MAT-3. Samples matching lines of the same Block map to a single Block observation.

MAT-4. When tracking is off, the transcript is unavailable, no lines match, or the hook times out, VanEck adds nothing and the prompt goes through unchanged.

### Implementation

Codex and Claude Code invoke VanEck on `UserPromptSubmit`, passing the chat identifier and transcript path in the hook event when available.

## Attention summary

VanEck attaches matched Blocks to the submitted prompt as a short instruction and a JSON list of observations. For example, if the user revisited a Block on chat separation twice and glanced briefly at a Block on the camera before asking "Where can this break?", VanEck attaches:

```json
{
  "attention": [
    {
      "content": "Chat separation",
      "context": "The same line can appear in two chats.",
      "dwell_seconds": 8.2,
      "revisits": 2
    },
    {
      "content": "Camera",
      "context": "Apple Vision locates both eyes in each camera frame.",
      "dwell_seconds": 1.4,
      "revisits": 0
    }
  ]
}
```

### Requirements

SUM-1. Each item in `attention` represents one Block and merges all visits to that Block since the chat's previous prompt. `content` holds the Block's heading or a short quote from the Block, and `context` holds the nearest sentence or line of code from the same Block.

SUM-2. VanEck computes `dwell_seconds` as the sum of time intervals between consecutive samples mapped to the same Block, including transitions across lines within that Block. When gaze is lost, the active window changes, or more than 1 second passes between samples, VanEck stops the current interval instead of counting the gap.

SUM-3. VanEck computes `revisits` as the number of times gaze returns to a Block after matching a different Block, so reading Block A, then Block B, then Block A records 1 revisit to Block A. Blinks, brief gaze loss, and moving across lines of the same Block do not increment `revisits`.

SUM-4. VanEck sorts `attention` by `dwell_seconds` descending, breaking ties by `revisits` descending.

SUM-5. VanEck caps the complete payload, combining the instruction and serialized JSON, at 800 Unicode characters (about 200 tokens) to bound the context added to a single prompt.

SUM-5.1. VanEck checks length after JSON serialization so escaped characters are counted. When the payload exceeds 800 Unicode characters, VanEck drops `context` from lower-ranked items first and then removes whole items from the end of `attention` until valid JSON fits.

SUM-5.2. When `attention` is empty, VanEck sends nothing. VanEck puts no programmatic limit on the length of the agent's reply, code, or edited files.

### Implementation

The `UserPromptSubmit` hook returns the instruction and JSON string in `hookSpecificOutput.additionalContext`.

## Menu bar

VanEck runs as a Rust app in the macOS menu bar with tracking off at launch. From the menu, the user starts and stops tracking, runs gaze calibration, and turns a click-through red dot at the current gaze point on and off. When the user stops tracking, VanEck turns off the camera, hides the red dot, and cancels in-flight screen captures.

## References

[GazeSummary](https://arxiv.org/html/2601.17676v1#A1) studies selecting summary content from gaze within a fixed length budget. [From Gaze to Guidance](https://arxiv.org/html/2604.08062v1#A1) separates recording gaze observations from interpreting reader behavior.
