# VanEck

`VanEck` is a macOS menu bar app that notices which parts of Claude Code's and Codex's output you read, then attaches a compact attention summary to your next prompt. The agent elaborates on what held your gaze and spends less time on the rest.

**Gaze & screen reading.** Estimates where you look on your MacBook's built-in display—staying aligned when you tilt the lid—and reads the closest line in the active window with Apple Vision. Calibration takes about a minute from the menu bar, with an optional click-through gaze dot.

**Attention summary.** On each prompt, matches read lines against that chat's transcript (replies and file edits) across open sessions without manual window binding. Attaches at most 800 characters of quotes, dwell times, and revisits.

**Local & non-blocking.** Camera frames are never stored, recognized text stays in a fixed-size in-memory log, and no language model runs while you read. Tracking starts off at launch; when `VanEck` is stopped or matches nothing, prompts go through unchanged.

## Install

> [!TIP]
> Send this page's link to Claude or Codex and ask it to install `VanEck`.

Requires a MacBook with macOS 14+, Rust 1.89+, and Apple's Command Line Tools (`xcode-select --install`; full Xcode is not needed). Tracking uses Camera and Screen Recording access on the built-in display.

```bash
git clone https://github.com/Konstantinov-Innokentii/VanEck.git
cd VanEck
./build.sh
open VanEck.app
./VanEck.app/Contents/MacOS/VanEck hooks install
```

In Codex, run `/hooks` once to trust the new hook, and restart open Claude Code sessions so the hook loads. Click the eye icon in the menu bar and choose **Start Tracking** to grant permissions and calibrate.

## Docs

See [docs](docs/README.md) for menu bar controls, how gaze projection and matching work, hook management, limitations, and development, or [SPEC.md](SPEC.md) for the specification.
