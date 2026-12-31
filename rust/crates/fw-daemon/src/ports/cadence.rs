pub(crate) const MIN_POLL_S: f64 = 60.0;
/// Seconds between `/usage` probes (`gemini_meter.CLI_CADENCE_S`).
pub(crate) const CLI_CADENCE_S: f64 = 600.0;
pub(crate) fn cadence(language_server: bool, interval: f64) -> f64 {
    if language_server {
        interval.max(MIN_POLL_S)
    } else {
        CLI_CADENCE_S
    }
}
