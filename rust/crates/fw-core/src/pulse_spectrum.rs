//! A deterministic snapshot of observed fleet telemetry.

use serde::Serialize;
use std::collections::BTreeSet;

pub const MAX_BANDS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PulseSpectrumStatus {
    Live,
    Partial,
    Unavailable,
}

/// A real observation for a provider on a host. A source that has not
/// reported must be omitted. An observed idle source can report zero energy.
#[derive(Debug, Clone, Copy)]
pub struct PulseBandObservation<'a> {
    pub provider_id: &'a str,
    /// Stable band ID, unique to this provider and host.
    pub id: &'a str,
    pub label: &'a str,
    pub intensity: Option<f64>,
    /// Explicit activity reported by the source.
    pub firing: bool,
}

/// Inputs from a single sampling window. Missing readings remain `None`,
/// including when a collector has not yet reported its first idle sample.
#[derive(Debug, Default, Clone, Copy)]
pub struct PulseSpectrumTelemetry<'a> {
    pub total_providers: usize,
    pub active_agents: Option<usize>,
    pub cache_hit_pct: Option<f64>,
    pub burn_intensity: Option<f64>,
    pub observations: &'a [PulseBandObservation<'a>],
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PulseSpectrumBand {
    pub provider_id: String,
    pub id: String,
    pub label: String,
    pub intensity: Option<f64>,
    pub firing: bool,
    pub observed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PulseSpectrumSnapshot {
    pub observed_providers: usize,
    pub total_providers: usize,
    pub coverage_pct: Option<f64>,
    pub active_agents: Option<usize>,
    pub cache_hit_pct: Option<f64>,
    pub burn_intensity: Option<f64>,
    pub status: PulseSpectrumStatus,
    pub bands: Vec<PulseSpectrumBand>,
}

/// Live requires full provider coverage and all three aggregate readings.
/// Any valid reading or provider observation can establish partial telemetry.
pub fn pulse_spectrum(telemetry: PulseSpectrumTelemetry<'_>) -> PulseSpectrumSnapshot {
    let mut providers = BTreeSet::new();
    let mut observations = Vec::new();
    for observation in telemetry.observations {
        let provider_id = observation.provider_id.trim();
        let id = observation.id.trim();
        if provider_id.is_empty() || id.is_empty() {
            continue;
        }
        providers.insert(provider_id);
        observations.push(PulseBandObservation {
            provider_id,
            id,
            intensity: observation
                .intensity
                .filter(|value| (0.0..=1.0).contains(value)),
            ..*observation
        });
    }

    let observed_providers = providers.len();
    let total_providers = telemetry.total_providers;
    let coverage_pct = (total_providers > 0 && observed_providers <= total_providers)
        .then_some(100.0 * (observed_providers as f64 / total_providers as f64));
    let active_agents = telemetry.active_agents;
    let cache_hit_pct = telemetry
        .cache_hit_pct
        .filter(|pct| (0.0..=100.0).contains(pct));
    let burn_intensity = telemetry
        .burn_intensity
        .filter(|value| (0.0..=1.0).contains(value));

    let status = match (
        observed_providers,
        active_agents,
        cache_hit_pct,
        burn_intensity,
    ) {
        (0, None, None, None) => PulseSpectrumStatus::Unavailable,
        (_, Some(_), Some(_), Some(_))
            if coverage_pct == Some(100.0) && observed_providers == total_providers =>
        {
            PulseSpectrumStatus::Live
        }
        _ => PulseSpectrumStatus::Partial,
    };

    observations.sort_unstable_by(|left, right| {
        left.id
            .cmp(right.id)
            .then_with(|| left.provider_id.cmp(right.provider_id))
            .then_with(|| right.firing.cmp(&left.firing))
            .then_with(|| right.intensity.is_some().cmp(&left.intensity.is_some()))
            .then_with(|| left.label.cmp(right.label))
            .then_with(|| {
                left.intensity
                    .unwrap_or_default()
                    .total_cmp(&right.intensity.unwrap_or_default())
            })
    });
    observations.dedup_by_key(|observation| (observation.id, observation.provider_id));
    let bands = observations
        .into_iter()
        .take(MAX_BANDS)
        .map(|observation| PulseSpectrumBand {
            provider_id: observation.provider_id.to_owned(),
            id: observation.id.to_owned(),
            label: observation.label.to_owned(),
            intensity: observation.intensity,
            firing: observation.firing,
            observed: true,
        })
        .collect();

    PulseSpectrumSnapshot {
        observed_providers,
        total_providers,
        coverage_pct,
        active_agents,
        cache_hit_pct,
        burn_intensity,
        status,
        bands,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idle_band<'a>(provider_id: &'a str, id: &'a str) -> PulseBandObservation<'a> {
        PulseBandObservation {
            provider_id,
            id,
            label: id,
            intensity: Some(0.0),
            firing: false,
        }
    }

    #[test]
    fn empty_telemetry_is_unavailable() {
        let snapshot = pulse_spectrum(PulseSpectrumTelemetry::default());
        assert_eq!(snapshot.status, PulseSpectrumStatus::Unavailable);
        assert_eq!(snapshot.coverage_pct, None);
        assert_eq!(snapshot.active_agents, None);
        assert_eq!(snapshot.cache_hit_pct, None);
        assert_eq!(snapshot.burn_intensity, None);
        assert!(snapshot.bands.is_empty());

        let snapshot = pulse_spectrum(PulseSpectrumTelemetry {
            total_providers: 2,
            ..Default::default()
        });
        assert_eq!(snapshot.status, PulseSpectrumStatus::Unavailable);
        assert_eq!(snapshot.coverage_pct, Some(0.0));
    }

    #[test]
    fn partial_coverage_counts_providers_once_across_hosts() {
        let snapshot = pulse_spectrum(PulseSpectrumTelemetry {
            total_providers: 2,
            active_agents: Some(1),
            cache_hit_pct: Some(40.0),
            burn_intensity: Some(0.5),
            observations: &[
                idle_band("provider", "host-a"),
                idle_band("provider", "host-b"),
            ],
        });
        assert_eq!(snapshot.status, PulseSpectrumStatus::Partial);
        assert_eq!(snapshot.observed_providers, 1);
        assert_eq!(snapshot.total_providers, 2);
        assert_eq!(snapshot.coverage_pct, Some(50.0));
        assert_eq!(snapshot.bands.len(), 2);
    }

    #[test]
    fn unknown_or_inconsistent_totals_have_no_coverage() {
        for total_providers in [0, 1] {
            let snapshot = pulse_spectrum(PulseSpectrumTelemetry {
                total_providers,
                observations: &[idle_band("a", "host-a"), idle_band("b", "host-b")],
                ..Default::default()
            });
            assert_eq!(snapshot.coverage_pct, None);
            assert_eq!(snapshot.status, PulseSpectrumStatus::Partial);
        }
    }

    #[test]
    fn invalid_values_fail_closed() {
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0, 101.0] {
            let snapshot = pulse_spectrum(PulseSpectrumTelemetry {
                cache_hit_pct: Some(value),
                burn_intensity: Some(value),
                observations: &[PulseBandObservation {
                    intensity: Some(value),
                    ..idle_band("a", "host-a")
                }],
                ..Default::default()
            });
            assert_eq!(snapshot.cache_hit_pct, None);
            assert_eq!(snapshot.burn_intensity, None);
            assert_eq!(snapshot.bands[0].intensity, None);
            assert!(!snapshot.bands[0].firing);
        }

        let snapshot = pulse_spectrum(PulseSpectrumTelemetry {
            cache_hit_pct: Some(f64::NAN),
            burn_intensity: Some(f64::INFINITY),
            observations: &[idle_band("", "host-a"), idle_band("a", "")],
            ..Default::default()
        });
        assert_eq!(snapshot.status, PulseSpectrumStatus::Unavailable);
        assert!(snapshot.bands.is_empty());
    }

    #[test]
    fn providers_can_report_the_same_host() {
        let snapshot = pulse_spectrum(PulseSpectrumTelemetry {
            observations: &[idle_band("b", "host-a"), idle_band("a", "host-a")],
            ..Default::default()
        });

        let keys: Vec<_> = snapshot
            .bands
            .iter()
            .map(|band| (band.id.as_str(), band.provider_id.as_str()))
            .collect();
        assert_eq!(keys, [("host-a", "a"), ("host-a", "b")]);
    }

    #[test]
    fn duplicate_bands_prefer_firing_then_valid_intensity() {
        let idle = idle_band("a", "host-a");
        let firing = PulseBandObservation {
            label: "firing",
            firing: true,
            intensity: None,
            ..idle
        };
        let invalid = PulseBandObservation {
            label: "invalid",
            intensity: Some(2.0),
            ..firing
        };
        let measured = PulseBandObservation {
            label: "measured",
            intensity: Some(0.5),
            ..firing
        };

        let snapshot = pulse_spectrum(PulseSpectrumTelemetry {
            observations: &[idle, firing, invalid],
            ..Default::default()
        });
        assert_eq!(snapshot.bands.len(), 1);
        assert!(snapshot.bands[0].firing);
        assert_eq!(snapshot.bands[0].intensity, None);

        let snapshot = pulse_spectrum(PulseSpectrumTelemetry {
            observations: &[invalid, measured, idle, firing],
            ..Default::default()
        });
        assert_eq!(snapshot.bands.len(), 1);
        assert_eq!(snapshot.bands[0].label, "measured");
        assert!(snapshot.bands[0].firing);
        assert_eq!(snapshot.bands[0].intensity, Some(0.5));
    }

    #[test]
    fn band_and_provider_ids_are_trimmed_before_deduplication() {
        let snapshot = pulse_spectrum(PulseSpectrumTelemetry {
            total_providers: 1,
            observations: &[
                idle_band("a ", " host-a "),
                idle_band("a", "host-a"),
                idle_band(" a", " host-b"),
            ],
            ..Default::default()
        });

        let keys: Vec<_> = snapshot
            .bands
            .iter()
            .map(|band| (band.id.as_str(), band.provider_id.as_str()))
            .collect();
        assert_eq!(keys, [("host-a", "a"), ("host-b", "a")]);
        assert_eq!(snapshot.observed_providers, 1);
        assert_eq!(snapshot.coverage_pct, Some(100.0));
    }

    #[test]
    fn bands_are_sorted_capped_and_preserve_explicit_activity() {
        let ids: Vec<_> = (0..40).map(|index| format!("host-{index:02}")).collect();
        let mut observations: Vec<_> = ids
            .iter()
            .map(|id| PulseBandObservation {
                firing: true,
                ..idle_band(id, id)
            })
            .collect();
        let forward = pulse_spectrum(PulseSpectrumTelemetry {
            observations: &observations,
            ..Default::default()
        });
        observations.reverse();
        let reverse = pulse_spectrum(PulseSpectrumTelemetry {
            observations: &observations,
            ..Default::default()
        });
        assert_eq!(forward, reverse);
        assert_eq!(forward.observed_providers, 40);
        assert_eq!(forward.bands.len(), MAX_BANDS);
        assert!(
            forward
                .bands
                .iter()
                .zip(&ids)
                .all(|(band, id)| { band.id == *id && band.firing && band.observed })
        );
    }

    #[test]
    fn fully_observed_idle_telemetry_is_live_without_firing() {
        let snapshot = pulse_spectrum(PulseSpectrumTelemetry {
            total_providers: 1,
            active_agents: Some(0),
            cache_hit_pct: Some(0.0),
            burn_intensity: Some(0.0),
            observations: &[idle_band("a", "host-a")],
        });
        assert_eq!(snapshot.status, PulseSpectrumStatus::Live);
        assert_eq!(snapshot.coverage_pct, Some(100.0));
        assert_eq!(snapshot.active_agents, Some(0));
        assert_eq!(snapshot.cache_hit_pct, Some(0.0));
        assert_eq!(snapshot.burn_intensity, Some(0.0));
        assert_eq!(snapshot.bands[0].intensity, Some(0.0));
        assert!(snapshot.bands[0].observed);
        assert!(!snapshot.bands[0].firing);
    }
}
