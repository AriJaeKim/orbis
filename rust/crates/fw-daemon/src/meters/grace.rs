impl View {
    /// Remember what `agent` returned at Unix time `at`.
    pub(crate) fn record(&mut self, agent: &str, at: f64, meter: Value) {
        if meter["ok"] == Value::Bool(true) {
            self.ok.insert(agent.to_owned(), (at, meter.clone()));
            self.misses.remove(agent);
        } else {
            let misses = self.misses.entry(agent.to_owned()).or_default();
            *misses = misses.saturating_add(1);
        }
        self.got.insert(agent.to_owned(), (at, meter));
    }

    /// The good reading still shown after one transient failed poll of a CLI meter.
    /// It keeps its own clock, so the normal age limit still ends it.
    fn graced(&self, agent: &str, now: f64, interval: f64) -> Option<&(f64, Value)> {
        let (_, failed) = self.got.get(agent)?;
        let misses = self.misses.get(agent).copied().unwrap_or_default();
        self.ok.get(agent).filter(|(at, last)| {
            matches!(agent, "codex" | "gemini")
                && (1..=GRACE_POLLS).contains(&misses)
                && transient(failed)
                && !aged(agent, *at, last, now, interval)
        })
    }

    /// The failure behind a good reading that [`Self::render`] still shows.
    pub(crate) fn graced_error(
        &self,
        agent: &str,
        zone: &Zone,
        now: f64,
        interval: f64,
    ) -> Option<Value> {
        self.graced(agent, now, interval)?;
        let (at, failed) = self.got.get(agent)?;
        let mut out = json!({"error": failed["error"], "checked_at": zone.iso(*at)});
        if failed["diagnostics"].is_object() {
            out["diagnostics"] = failed["diagnostics"].clone();
        }
        Some(out)
    }

    /// `status.json` "meters": each read as is, plus `checked_at`, `stale`, and
    /// `last_ok` after a failure (`usage_daemon.Meters.view`). One transient failed
    /// poll keeps the good reading and names the failure in `last_error`.
    pub(crate) fn render(
        &self,
        agents: &[&str],
        zone: &Zone,
        now: f64,
        interval: f64,
    ) -> Map<String, Value> {
        let stamped = |at: f64, meter: &Value| {
            let mut entry = meter.as_object().cloned().unwrap_or_default();
            entry.insert("checked_at".into(), json!(zone.iso(at)));
            entry
        };
        let mut out = Map::new();
        for &agent in agents {
            let graced = self.graced(agent, now, interval);
            let Some((at, meter)) = graced.or_else(|| self.got.get(agent)) else {
                out.insert(
                    agent.to_owned(),
                    json!({"ok": false, "error": "not read yet", "stale": true, "checked_at": null}),
                );
                continue;
            };
            let ok = meter["ok"] == Value::Bool(true);
            let mut entry = stamped(*at, meter);
            let stale = !ok || aged(agent, *at, meter, now, interval);
            entry.insert("stale".into(), json!(stale));
            if let Some(error) = self.graced_error(agent, zone, now, interval) {
                entry.insert("last_error".into(), error);
            }
            if !ok && let Some((ok_at, last)) = self.ok.get(agent) {
                entry.insert("last_ok".into(), Value::Object(stamped(*ok_at, last)));
            }
            out.insert(agent.to_owned(), Value::Object(entry));
        }
        out
    }
}
