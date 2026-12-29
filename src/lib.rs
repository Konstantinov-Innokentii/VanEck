//! VanEck tells Claude Code and Codex which parts of their output the user has
//! been reading. See SPEC.md.

pub mod app;
pub mod attention;
pub mod blocks;
pub mod calibration;
pub mod camera;
pub mod clock;
pub mod eyes;
pub mod geometry;
pub mod hook;
pub mod hook_config;
pub mod ipc;
pub mod lid;
pub mod ocr;
pub mod paths;
pub mod reader;
pub mod screen;
pub mod summary;
pub mod text;
pub mod transcript;
