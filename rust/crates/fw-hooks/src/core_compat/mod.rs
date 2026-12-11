//! Local compatibility mirror of `fw-core` Section 2 (`fw-phase1-blueprint.md`).
//!
//! Keeps `fw-hooks` standalone-buildable and testable before the unified workspace
//! lands; once `fw-core` is in `rust/crates/fw-core`, these modules swap cleanly to
//! `fw_core::{json, pacing, storage}`.

pub mod json;
pub mod pacing;
pub mod storage;
