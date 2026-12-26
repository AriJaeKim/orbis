#[derive(Deserialize)]
struct EnvelopeCommand {
    name: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QuotaSource {
    Response,
    CommandData,
}

/// Mirrors `fw_meters::meter::antigravity`: an object `response` supplies the
/// quota buckets; otherwise `command.data` does.
fn selected_quota_source(payload: &Value) -> QuotaSource {
    match payload.get("response") {
        Some(Value::Object(_)) => QuotaSource::Response,
        _ => QuotaSource::CommandData,
    }
}

fn collect_accounts_in_object<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
    let Some(obj) = value.as_object() else {
        return;
    };
    for key in ["account", "email", "user_email", "userEmail"] {
        if let Some(s) = obj
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            out.push(s);
        }
    }
    for container in ["account", "user", "userStatus", "user_status"] {
        if let Some(nested) = obj.get(container).and_then(Value::as_object) {
            for key in ["email", "user_email", "userEmail", "account"] {
                if let Some(s) = nested
                    .get(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    out.push(s);
                }
            }
        }
    }
}

fn reported_account(payload: &Value) -> Option<String> {
    let (selected, unselected) = match selected_quota_source(payload) {
        QuotaSource::Response => (&payload["response"], &payload["command"]["data"]),
        QuotaSource::CommandData => (&payload["command"]["data"], &payload["response"]),
    };

    let mut bound = Vec::new();
    collect_accounts_in_object(selected, &mut bound);
    collect_accounts_in_object(payload, &mut bound);
    let primary = *bound.first()?;

    let mut all = bound;
    collect_accounts_in_object(&payload["command"], &mut all);
    collect_accounts_in_object(unselected, &mut all);

    if all
        .iter()
        .any(|identity| !identity.eq_ignore_ascii_case(primary))
    {
        return None;
    }
    Some(primary.to_owned())
}

fn account_matches(reported: Option<&str>, expected: &str) -> bool {
    let expected = expected.trim();
    if expected.is_empty() {
        return false;
    }
    reported
        .map(str::trim)
        .is_some_and(|got| !got.is_empty() && got.eq_ignore_ascii_case(expected))
}

fn parse_usage_json(bytes: &[u8], observed_at: f64) -> Result<UsageReport, MeterError> {
    if !observed_at.is_finite() || !(1.0..=253_402_300_799.0).contains(&observed_at) {
        return Err(MeterError::InvalidClock);
    }
    if bytes.len() > MAX_QUOTA_RESPONSE_BYTES {
        return Err(MeterError::InvalidData);
    }
    let trimmed = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let payload: Value = serde_json::from_slice(trimmed).map_err(|_| MeterError::InvalidData)?;
    let Some(root) = payload.as_object() else {
        return Err(MeterError::InvalidData);
    };
    if matches!(root.get("usage"), Some(v) if !v.is_null() && !v.is_object())
        || matches!(root.get("command"), Some(v) if !v.is_null() && !v.is_object())
    {
        return Err(MeterError::InvalidData);
    }
    let envelope: UsageEnvelope =
        serde_json::from_slice(trimmed).map_err(|_| MeterError::InvalidData)?;
    match envelope.finished_reason.as_deref() {
        Some("print_timeout") => return Err(MeterError::Timeout),
        Some("interrupted" | "error") => return Err(MeterError::InvalidData),
        _ => {}
    }
    if envelope.status.as_deref() != Some("SUCCESS") {
        return Err(MeterError::InvalidData);
    }
    if !envelope.is_usage_command() {
        return Err(MeterError::NotSlashCommand);
    }
    if matches!(
        root.get("response"),
        Some(v) if !matches!(v, Value::Null | Value::Object(_) | Value::String(_))
    ) || matches!(
        root.get("command")
            .and_then(Value::as_object)
            .and_then(|cmd| cmd.get("data")),
        Some(v) if !v.is_null() && !v.is_object()
    ) {
        return Err(MeterError::InvalidData);
    }
    // Both selectors read the same validated response, without another CLI call.
    let pool = |claude| {
        fw_meters::poll(
            MeterSource::AntigravityBuckets {
                json: trimmed,
                observed_at,
                claude,
            },
            observed_at,
            QUOTA_MAX_AGE,
        )
    };
    let claude = pool(true).ok();
    let gemini = match pool(false) {
        Ok(meter) => Some(meter),
        Err(MeterError::Unavailable) if claude.is_some() => None,
        Err(err) => return Err(err),
    };
    Ok(UsageReport {
        gemini,
        claude,
        account: reported_account(&payload),
    })
}

fn window(minutes: u32, w: &fw_meters::Window) -> Option<Value> {
    let [percent, reset] = fw_meters::compact_window(w)?;
    let pct: f64 = format!("{percent:.2}").parse().ok()?;
    Some(
        json!({"window_min": minutes, "pct": if pct == 0.0 { 0.0 } else { pct },
                "resets_at_epoch": reset.trunc() as i64}),
    )
}

fn pool_value(meter: &Meter) -> Option<Value> {
    let MeterLimits::Subscription { five_hour, weekly } = &meter.limits else {
        return None;
    };
    let primary = five_hour.as_ref().and_then(|w| window(300, w));
    let secondary = weekly.as_ref().and_then(|w| window(10_080, w));
    if primary.is_none() && secondary.is_none() {
        return None;
    }
    let mut out = json!({"as_of": meter.observed_at.trunc() as i64, "source": "agy_cli"});
    if let Some(primary) = primary {
        out["primary"] = primary;
    }
    if let Some(secondary) = secondary {
        out["secondary"] = secondary;
    }
    Some(out)
}

/// Both pools share one observation clock and account verification.
fn meter_value(report: &UsageReport, account_verified: bool) -> Value {
    let gemini = report.gemini.as_ref().and_then(pool_value);
    let claude = report.claude.as_ref().and_then(pool_value);
    let mut out = match (gemini, &claude) {
        (Some(mut value), _) => {
            value["reason"] = json!("ok");
            value
        }
        (None, Some(pool)) => json!({
            "reason": "missing_buckets", "source": "agy_cli", "as_of": pool["as_of"]
        }),
        (None, None) => return reason("missing_buckets"),
    };
    out["ok"] = json!(true);
    out["stale"] = json!(false);
    out["checked_at"] = out["as_of"].clone();
    out["account_verified"] = json!(account_verified);
    if let Some(claude) = claude {
        out["antigravity_claude"] = claude;
    }
    out
}

/// Decides when `/usage` may run and remembers what earlier runs showed.
pub(crate) struct Prober<C: Cli = SystemCli> {
    cli: C,
    state_file: Option<PathBuf>,
    /// The build whose help advertised a dedicated usage subcommand.
    verified: Option<Identity>,
    /// A build not to run again in this process, and the reason reported for it.
    blocked: Option<(Identity, &'static str)>,
    failures: u32,
    backoff: Option<(f64, &'static str)>,
    /// The last failed run, kept while the probe backs off.
    diagnostics: Option<Value>,
}

impl Prober<SystemCli> {
    pub(crate) fn system(quota: Option<crate::t3_quota::T3QuotaConfig>) -> Self {
        Self::new(SystemCli::new(quota), state_file())
    }
}

impl<C: Cli> Prober<C> {
    fn new(cli: C, state_file: Option<PathBuf>) -> Self {
        Self {
            cli,
            state_file,
            verified: None,
            blocked: None,
            failures: 0,
            backoff: None,
            diagnostics: None,
        }
    }

    fn failed(&mut self, why: &'static str, now: f64) -> Value {
        self.failures += 1;
        if self.failures >= BACKOFF_THRESHOLD {
            self.backoff = Some((now + BACKOFF_S, why));
        }
        self.diagnostics = self.cli.take_diagnostics();
        self.diagnosed(why)
    }

    fn diagnosed(&self, why: &str) -> Value {
        let mut out = reason(why);
        if let Some(diagnostics) = &self.diagnostics {
            out["diagnostics"] = diagnostics.clone();
        }
        out
    }

    /// One collection at Unix time `now`: the `gemini_meter` object, or
    /// `{"reason": ...}` when no quota was read. May block for the CLI timeout.
    ///
    /// When `expected_account` is configured, the official `agy usage --output-format json`
    /// payload must report a matching account; otherwise this fails closed with
    /// `account_unverified`.
    pub(crate) fn collect(
        &mut self,
        exe: Option<&Path>,
        now: f64,
        expected_account: Option<&str>,
    ) -> Value {
        let Some((exe, id)) = exe.and_then(|exe| Some((exe, Identity::of(exe)?))) else {
            return reason("cli_unavailable");
        };
        if let Some((_, why)) = self.blocked.as_ref().filter(|(blocked, _)| *blocked == id) {
            return reason(why);
        }
        let recorded = self
            .state_file
            .as_deref()
            .and_then(|path| storage::read(path, STATE_MAX_BYTES).ok())
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .and_then(|state| recorded_block(&state, &id, now));
        if let Some(why) = recorded {
            return reason(why);
        }
        if let Some((until, why)) = self.backoff {
            if now < until {
                return self.diagnosed(why);
            }
            self.backoff = None;
        }
        if self.verified.as_ref() != Some(&id) {
            match self.cli.help(exe) {
                Err(why) => return self.failed(why, now),
                Ok((false, _)) => return self.failed("cli_failed", now),
                Ok((true, help)) if !supports_usage_subcommand(&help) => {
                    self.blocked = Some((id, "cli_not_slash_command"));
                    return reason("cli_not_slash_command");
                }
                Ok(_) => self.verified = Some(id.clone()),
            }
        }
        match self.cli.usage(exe, now) {
            Ok(report) => {
                self.failures = 0;
                self.diagnostics = None;
                if let Some(expected) = expected_account.map(str::trim).filter(|s| !s.is_empty()) {
                    if !account_matches(report.account.as_deref(), expected) {
                        return reason("account_unverified");
                    }
                    return meter_value(&report, true);
                }
                meter_value(&report, false)
            }
            Err(MeterError::Timeout) => self.failed("cli_timeout", now),
            Err(MeterError::NotSlashCommand) => {
                // The successful answer lacked proof that it ran as /usage.
                self.blocked = Some((id, "cli_not_slash_command"));
                reason("cli_not_slash_command")
            }
            Err(_) => self.failed("cli_failed", now),
        }
    }
}

/// What `status.json` shows at `now` for the latest collection: an ok result with
/// `checked_at` moved to now, anything else as is; `cli_pending` before the first.
pub(crate) fn status_value(latest: Option<&Value>, now: f64, interval: f64) -> Value {
    match latest {
        None => reason("cli_pending"),
        Some(result) if result["ok"] == Value::Bool(true) => {
            let mut out = result.clone();
            let as_of = result["as_of"].as_f64();
            out["checked_at"] = json!(as_of.map_or(now, |at| now.max(at)).trunc() as i64);
            let every = cadence(result["source"] == "language_server", interval);
            out["stale"] = json!(as_of.is_none_or(|at| !(0.0..=3.0 * every).contains(&(now - at))));
            out
        }
        Some(result) => result.clone(),
    }
}

/// A collection as a `meters.gemini` entry, in the form of the other meters:
/// ISO times, `ok`, and the failure reason as `error`.
pub(crate) fn meter_entry(result: &Value, zone: &Zone) -> Value {
    let source = if result["source"] == "language_server" {
        "language_server"
    } else {
        "agy_cli"
    };
    let fail = |why| json!({"ok": false, "source": source, "error": why});
    if result["ok"] != Value::Bool(true) {
        let mut out = fail(result["reason"].as_str().unwrap_or("discovery_failed"));
        if result["diagnostics"].is_object() {
            out["diagnostics"] = result["diagnostics"].clone();
        }
        return out;
    }
    let Some(as_of) = result["as_of"].as_f64().and_then(|t| zone.iso(t)) else {
        return fail("invalid meter observation clock");
    };
    let mut out = json!({"ok": true, "source": source, "as_of": as_of});
    for (slot, duration) in [("primary", 300), ("secondary", 10_080)] {
        let window = &result[slot];
        let pct = window["pct"].as_f64().filter(|p| (0.0..=100.0).contains(p));
        let epoch = window["resets_at_epoch"].as_f64();
        if let Some((pct, (epoch, reset))) =
            pct.zip(epoch.and_then(|r| zone.iso(r).map(|at| (r, at))))
            && window["window_min"].as_u64() == Some(duration)
        {
            out[slot] = json!({"pct": pct, "window_min": duration,
                "resets_at_epoch": epoch.trunc() as i64, "resets_at": reset});
        }
    }
    if out["primary"].is_null() && out["secondary"].is_null() {
        return fail("missing_buckets");
    }
    out
}
