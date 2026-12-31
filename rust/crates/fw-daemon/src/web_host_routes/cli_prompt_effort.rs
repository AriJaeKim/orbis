//! Recheck the effective model and effort after routing, including fallbacks.
use super::*;
use crate::dispatch_eval::{self, MeterReading, ProviderKind};
use crate::slot_refill_publisher::live::MeterUpdates;
use fw_core::direct_cli_runner::Provider;
use fw_core::quant_risk::{EffortAuthorization, guard_effort, headroom_pct};

impl StdCliPromptRunner {
    pub(crate) fn with_effort_meters(mut self, meters: MeterUpdates) -> Self {
        self.effort_meters = meters;
        self
    }

    fn burn_authorization(&self) -> Option<EffortAuthorization<'static>> {
        let toggles = ToggleStore::new(self.media_state.as_ref()?).load().ok()?;
        let status = self.effort_meters.current().ok()??;
        let now = chrono::Utc::now();
        let kind = ProviderKind::Codex;
        let reading = dispatch_eval::read_cloud_meter(&status, kind, now);
        let MeterReading::Known {
            session: Some(session),
            weekly: Some(weekly),
            limit_reached: false,
        } = &reading
        else {
            return None;
        };
        let (session_cap, weekly_cap) = dispatch_eval::usage::pacing_caps(Some(&toggles), "codex")?;
        if dispatch_eval::is_demo_object(&status)
            || headroom_pct(Some(session.pct), session_cap)? <= 0.0
            || headroom_pct(Some(weekly.pct), weekly_cap)? <= 0.0
        {
            return None;
        }
        dispatch_eval::pre_reset_burn_active_with_toggles(
            &status,
            Some(&toggles),
            kind,
            &reading,
            now,
        )?
        .then_some(EffortAuthorization::LivePreReset)
    }

    pub(super) fn guard_prompt_effort(
        &self,
        request: &ResolvedPromptRequest,
        model: Option<&str>,
    ) -> Result<(), PromptError> {
        let effort = request.effort.as_deref();
        let authorization =
            if request.provider == "codex" && matches!(effort, Some("ultra" | "persistent")) {
                self.burn_authorization()
            } else {
                None
            };
        guard_effort(
            Provider::Codex,
            model.unwrap_or_default(),
            effort,
            authorization,
        )
        .map_err(|_| PromptError::InvalidInput("restricted_effort_unauthorized".into()))
    }
}

#[cfg(test)]
pub(super) mod cli_prompt_runner_tests {
    use super::*;
    use serde_json::json;

    const MODEL: &str = "gpt-6.3-astra";

    fn request(level: &str) -> ResolvedPromptRequest {
        ResolvedPromptRequest {
            prompt: "hello".into(),
            provider: "codex".into(),
            model: Some(MODEL.into()),
            effort: Some(level.into()),
            project: None,
            attachments: vec![],
            history: vec![],
            prompt_id: None,
            permission_mode: None,
            agy_mode: Default::default(),
        }
    }

    #[test]
    fn denies_explicit_and_saved_restricted_effort_before_launch() {
        let runner = StdCliPromptRunner::new();
        for level in ["ultra", "persistent"] {
            let mut req = request(level);
            let denied = || PromptError::InvalidInput("restricted_effort_unauthorized".into());
            assert_eq!(runner.launch_request(&req).unwrap_err(), denied());
            req.effort = supported_thread_effort(Some(level), Some(MODEL), "codex", &json!({}));
            assert_eq!(req.effort.as_deref(), Some(level));
            assert_eq!(runner.launch_request(&req).unwrap_err(), denied());
            assert_eq!(build_cli_command_spec(&req).unwrap_err(), denied());
            assert_eq!(build_cli_stdin_command_spec(&req).unwrap_err(), denied());
        }
    }

    pub(in crate::web_host_routes) fn burn_runner() -> StdCliPromptRunner {
        let root = crate::storage::tests::temp_root("fw-effort-burn");
        std::fs::create_dir_all(&root).unwrap();
        let runner = StdCliPromptRunner::new().with_media_state(root.clone());
        let req = request("persistent");
        let now = chrono::Utc::now().timestamp();
        let status = json!({"meters":{"codex":{
            "ok":true,"stale":false,"as_of":now,
            "five_hour":{"pct":20,"window_min":300,"resets_at_epoch":now+300},
            "weekly":{"pct":30,"window_min":10080,"resets_at_epoch":now+86400}
        }}});
        let publish = |s: &Value| runner.effort_meters.publish(s, Some(now as f64));
        publish(&status);
        assert!(runner.launch_request(&req).is_err());
        let mut settings = serde_json::to_value(ToggleState::default()).unwrap();
        settings["provider_pacing"]["codex"]["pre_reset_burn_window_mins"] = json!(30);
        std::fs::write(root.join("toggles.json"), settings.to_string()).unwrap();
        runner
    }

    #[test]
    fn persistent_requires_current_codex_burn_on_both_transports_and_turn_start() {
        let runner = burn_runner();
        let req = request("persistent");
        let mut status = (*runner.effort_meters.current().unwrap().unwrap()).clone();
        let now = chrono::Utc::now().timestamp();
        let publish = |s: &Value| runner.effort_meters.publish(s, Some(now as f64));
        let launch = runner.launch_request(&req).unwrap();
        for args in [
            build_cli_command_spec_for_runner(&runner, runner.turn_budget(), &launch, true)
                .unwrap()
                .1,
            build_cli_stdin_command_spec_for_runner(&runner, runner.turn_budget(), &launch, false)
                .unwrap()
                .1,
        ] {
            assert!(args.iter().any(|s| s.contains("persistent")));
        }
        assert!(
            runner
                .guard_prompt_effort(&launch, Some("gpt-6.2-astra"))
                .is_err()
        );
        status["meters"]["codex"]["weekly"]["pct"] = json!(85);
        publish(&status);
        assert!(runner.guard_prompt_effort(&launch, Some(MODEL)).is_err());
        status["meters"]["codex"]["weekly"] = Value::Null;
        publish(&status);
        assert!(runner.launch_request(&req).is_err());
        runner.effort_meters.publish(&status, None);
        assert!(runner.launch_request(&req).is_err());
    }
}
