//! Cargo feature unification only. The generated manifest selects the shared
//! features. Explicit imports keep these intentional dependencies visible.
#![forbid(unsafe_code)]

use chrono as _;
use memchr as _;
use num_traits as _;
use once_cell as _;
use serde as _;
use serde_core as _;
use serde_json as _;
#[cfg(all(target_os = "windows", target_arch = "x86_64", target_env = "msvc"))]
use windows_sys as _;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use libc as _;
