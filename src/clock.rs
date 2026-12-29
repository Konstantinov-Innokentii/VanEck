//! A clock shared by every process on this Mac, so that a hook can tell the app
//! when a prompt was submitted. It keeps counting while the Mac sleeps.

use std::ffi::c_int;
use std::time::Duration;

unsafe extern "C" {
    safe fn clock_gettime_nsec_np(clock: c_int) -> u64;
}

const CLOCK_MONOTONIC_RAW: c_int = 4;

pub fn now() -> Duration {
    Duration::from_nanos(clock_gettime_nsec_np(CLOCK_MONOTONIC_RAW))
}
