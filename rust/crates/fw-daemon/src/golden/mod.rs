//! Offline development bundles only. No daemon entry points or experiment writes.
mod canonical;
mod cli;
mod fingerprint;
mod limits;
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod linux;
mod provenance;
mod rank;
mod receipt;
mod redact;
mod runner;
mod schema;
mod seal;
mod suite;
#[cfg(test)]
mod tests;
mod worker;

pub use cli::main;
pub use provenance::retain as retain_build_identity;
pub(crate) use provenance::{MAX_BINARY_BYTES, frame_markers};
pub use seal::{DevelopmentBundle, seal_development};
pub use worker::worker_main;

type Result<T> = std::result::Result<T, &'static str>;
const INVALID: &str = "invalid";
const UNAVAILABLE: &str = "unavailable";
const HELD: &str = "held";

fn require(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or(INVALID)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Search,
    Evaluate,
}
