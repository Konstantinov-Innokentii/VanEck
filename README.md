# VanEck

`VanEck` is a macOS menu bar app that notices which parts of Claude Code's and Codex's output you read, then attaches a compact attention summary to your next prompt.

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
