# VanEck docs

## Usage

Click the eye icon in the macOS menu bar:

- **Start Tracking.** Asks for Camera and Screen Recording access, and calibrates on first use. Tracking is always off when `VanEck` launches.
- **Calibrate…** Shows nine targets twice each (repeating a target once if your eyes seemed elsewhere) and then five lines of text, taking about a minute. The lines matter because eyes and eyelids move differently when reading than when looking at fixed dots. Recalibrate if you change glasses or the gaze dot drifts; tilting the lid does not require recalibration.
- **Show Gaze Dot.** Toggles a click-through red dot at the estimated gaze point.

Read and write prompts as usual. When `VanEck` is off, not running, or has matched nothing, prompts are sent unchanged; the hook never delays a prompt by more than a second.

## How it works

1. Apple Vision locates both eyes in each camera frame, and a [Core ML gaze model](https://github.com/PINTO0309/screen-eye-tracking) estimates where each eye points.
2. `VanEck` places the eyes in 3D in front of the camera and projects the gaze ray onto the built-in display. Because the camera and display move together with the lid, coordinates stay aligned across lid angles. Comparing the hinge sensor angle with how far the eyes move in the frame teaches `VanEck` the camera's focal length, which macOS does not report.
3. Roughly three times a second, ScreenCaptureKit captures up to `520 × 190 pt` around the gaze point inside the active window, and Apple Vision reads the closest line (in English or Russian) into a fixed-capacity in-memory log.
4. On `UserPromptSubmit`, the hook queries `VanEck` over a private Unix socket (`~/Library/Application Support/VanEck/vaneck.sock`). `VanEck` matches logged lines against that chat's transcript (replies and file edits) and returns up to 800 Unicode characters of quotes, dwell times, and revisits. One or two stray glances at a neighboring paragraph do not count as reading it.

See [SPEC.md](../SPEC.md) for exact matching, dwell, revisit, and payload-budget rules.

## Installation & CLI

### Build and hooks

`./build.sh` downloads and compiles the gaze model (`86 MB`, verified by SHA-256) on first run and bundles `VanEck.app`.

```bash
./VanEck.app/Contents/MacOS/VanEck hooks install
./VanEck.app/Contents/MacOS/VanEck hooks check
./VanEck.app/Contents/MacOS/VanEck hooks remove
```

`hooks install` and `hooks remove` edit `~/.claude/settings.json` and `~/.codex/hooks.json` while keeping every other byte (and symlinks) intact, saving a copy from before the first edit as `*.before-vaneck`. Because the hook records the path to `VanEck.app`, run `hooks install` again after moving the app (for example to `/Applications/VanEck.app`).

### Uninstall

```bash
./VanEck.app/Contents/MacOS/VanEck hooks remove
rm -rf VanEck.app "$HOME/Library/Application Support/VanEck"
```

## Limitations

- **Built-in display only.** Gaze tracking requires the MacBook's built-in camera and display.
- **Spatial resolution.** Webcam gaze is accurate to `1–2 cm`, so adjacent lines can occasionally be confused. Good lighting on your face and minimal glare on glasses help.
- **Focal length learning.** `VanEck` learns your camera's focal length from the first lid tilt seen while tracking and stores it in `calibration.json`. Before that—and on MacBooks without a readable hinge sensor—it uses a typical value, so a large tilt can shift the gaze point by `1–2 cm`.
- **Ad-hoc signing.** To keep macOS Camera and Screen Recording permissions across rebuilds, `build.sh` ties the ad-hoc signature requirement to the identifier `local.vaneck.VanEck`. Another local program on your Mac could claim that identifier and use those permissions; sign with your own certificate if that matters to you.

## Development

```bash
./build.sh model   # once: fetches and compiles the real Core ML model
cargo test
```

The window-reading integration test (`tests/reading.rs`) requires Screen Recording access for your terminal and skips automatically without it.
