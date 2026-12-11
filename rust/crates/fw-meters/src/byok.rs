use crate::meter::{Meter, MeterError, MeterLimits, Provider, Window, iso_time, valid_epoch};

/// A caller-owned capture of the provider's HTTP rate-limit response headers.
/// Only the documented rate-limit headers are inspected.
pub enum ApiHeaders<'a> {
    OpenAi {
        headers: &'a [(&'a str, &'a str)],
        observed_at: f64,
    },
    Anthropic {
        headers: &'a [(&'a str, &'a str)],
        observed_at: f64,
    },
}

impl ApiHeaders<'_> {
    pub(crate) fn observed_at(&self) -> f64 {
        match *self {
            Self::OpenAi { observed_at, .. } | Self::Anthropic { observed_at, .. } => observed_at,
        }
    }

    pub(crate) fn normalize(self, now: f64) -> Result<Meter, MeterError> {
        let observed_at = self.observed_at();
        let (provider, headers) = match self {
            Self::OpenAi { headers, .. } => (Provider::OpenAiCompatible, headers),
            Self::Anthropic { headers, .. } => (Provider::AnthropicCompatible, headers),
        };
        let window = |resource: &str| read_window(provider, headers, resource, observed_at);
        let requests = window("requests")?;
        let tokens = window("tokens")?;
        let (input_tokens, output_tokens) = if provider == Provider::AnthropicCompatible {
            (window("input-tokens")?, window("output-tokens")?)
        } else {
            (None, None)
        };
        let [requests, tokens, input_tokens, output_tokens] =
            [requests, tokens, input_tokens, output_tokens].map(|w| w.filter(|w| w.reset_at > now));
        if [requests, tokens, input_tokens, output_tokens]
            .iter()
            .all(Option::is_none)
        {
            return Err(MeterError::Unavailable);
        }
        Ok(Meter {
            provider,
            observed_at,
            limits: MeterLimits::Api {
                requests,
                tokens,
                input_tokens,
                output_tokens,
            },
        })
    }
}

fn read_window(
    provider: Provider,
    headers: &[(&str, &str)],
    resource: &str,
    observed_at: f64,
) -> Result<Option<Window>, MeterError> {
    let openai = provider == Provider::OpenAiCompatible;
    let read = |field| {
        let key = if openai {
            format!("x-ratelimit-{field}-{resource}")
        } else {
            format!("anthropic-ratelimit-{resource}-{field}")
        };
        let mut values = headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case(&key));
        let value = values.next().map(|(_, value)| value.trim());
        if values.next().is_some() {
            return Err(MeterError::InvalidData);
        }
        Ok(value)
    };
    let fields = (read("limit")?, read("remaining")?, read("reset")?);
    let (limit, remaining, reset) = match fields {
        (None, None, None) => return Ok(None),
        (Some(limit), Some(remaining), Some(reset)) => (limit, remaining, reset),
        _ => return Err(MeterError::InvalidData),
    };
    let limit: u64 = limit.parse().map_err(|_| MeterError::InvalidData)?;
    let remaining: u64 = remaining.parse().map_err(|_| MeterError::InvalidData)?;
    if limit == 0 || remaining > limit {
        return Err(MeterError::InvalidData);
    }
    let reset_at = if openai {
        relative_seconds(reset).map(|seconds| observed_at + seconds)
    } else {
        iso_time(reset)
    }
    .filter(|&reset| valid_epoch(reset))
    .ok_or(MeterError::InvalidData)?;
    Ok(Some(Window {
        usage_percent: 100.0 * ((limit - remaining) as f64 / limit as f64),
        reset_at,
    }))
}

fn relative_seconds(mut value: &str) -> Option<f64> {
    if value.is_empty() || value.len() > 64 {
        return None;
    }
    let mut seconds = 0.0;
    let mut previous_scale = f64::INFINITY;
    while !value.is_empty() {
        let n = value.find(|c: char| !c.is_ascii_digit() && c != '.')?;
        let count = value[..n].parse::<f64>().ok()?;
        let suffix = &value[n..];
        let (unit, scale) = [
            ("ms", 0.001),
            ("s", 1.0),
            ("m", 60.0),
            ("h", 3600.0),
            ("d", 86_400.0),
        ]
        .into_iter()
        .find(|(unit, _)| suffix.starts_with(unit))?;
        if scale >= previous_scale {
            return None;
        }
        previous_scale = scale;
        seconds += count * scale;
        value = &suffix[unit.len()..];
    }
    seconds.is_finite().then_some(seconds)
}
