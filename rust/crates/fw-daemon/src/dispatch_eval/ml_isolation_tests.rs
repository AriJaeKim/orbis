use super::tests::{healthy_meters, now, req};
use super::*;
use serde_json::json;

#[test]
fn ml_prefers_astra_then_helium_and_permits_current_claude() {
    let snap = healthy_meters(5.0, 40.0, 50.0);
    let base = req(TaskKind::Implementation, RiskLevel::High);
    let decide = |r: &DispatchEvalRequest| evaluate_at(r, &snap, &json!({}), None, now());
    assert_eq!(decide(&base).provider, Some(ProviderKind::Claude));
    let mut path = base.clone();
    path.touched_paths = Some(vec!["src/dynamic_rag/index.rs".into()]);
    path.touches_ml = Some(false);
    let mut context = base.clone();
    context.prompt_context = Some("format the Colab README".into());
    let mut explicit = base.clone();
    explicit.touches_ml = Some(true);
    let mut prompt = base.clone();
    prompt.inspect_prompt("Review Qwen4 logs");
    for r in [path, context, explicit, prompt] {
        let d = decide(&r);
        assert_eq!(d.provider, Some(ProviderKind::Codex));
        assert_eq!(d.model.as_deref(), Some(ASTRA_MODEL));
        assert_eq!(d.fallback.as_ref().unwrap().model, "gemini-helium");
        assert!(
            d.eligible_fallbacks
                .iter()
                .any(|f| f.provider == ProviderKind::Claude && f.model=="claude-opus-5-6")
        );
        let claude = d
            .considered_providers
            .iter()
            .find(|c| c.provider == ProviderKind::Claude)
            .unwrap();
        assert!(claude.eligible);
        assert_eq!(claude.reason, "eligible");
        let policy = crate::auto_router::AutoRoutePolicy {
            claude_ml_context_isolation: false,
            ..Default::default()
        };
        let disabled = evaluate_for_tier(
            &r,
            &snap,
            &json!({}),
            None,
            now(),
            TierSelection {
                policy: Some(&policy),
                ..Default::default()
            },
            |_| true,
        );
        assert_eq!(disabled.provider, Some(ProviderKind::Claude));
        assert_eq!(disabled.model.as_deref(), Some("claude-opus-5-6"));
        let disabled_claude = disabled
            .considered_providers
            .iter()
            .find(|c| c.provider == ProviderKind::Claude)
            .unwrap();
        assert!(disabled_claude.eligible);
        assert_eq!(disabled_claude.reason, "eligible");
    }
}

#[test]
fn markers_are_case_and_separator_independent() {
    let mut request = req(TaskKind::Mechanical, RiskLevel::Low);
    for text in [
        "ML",
        "RaG",
        "CoLaB",
        "RAGIndex",
        "LLMs",
        "MLs",
        "MLUsage",
        "MLUser",
        "MLIssue",
        "MLAsset",
        "MLAsync",
        "RAGUser",
        "RAGAsync",
        "RAGIsEnabled",
        "LLMUsage",
        "LLMIssue",
        "LLMAssert",
        "finetuned",
        "Qwen2.5",
        "embeddings",
        "model-routing",
        "modelRouting",
        "weights",
        "fine_tune",
        "training",
        "Tokenizer",
        "GLiClass",
        "GLiClassClassifier",
        "runGLiClass",
        "GliClassClassifier",
        "src/onnx_gliclass.rs",
        "inference",
        "machine learning",
        "src/colab.rs",
    ] {
        request.prompt_context = Some(text.to_owned());
        assert!(request.has_ml_context(), "{text}");
    }
    request.prompt_context = Some("fix storage, fragment.html and YAML".into());
    assert!(!request.has_ml_context());
}

#[test]
fn auto_endpoint_isolation_precedes_risk_and_provider_aliases() {
    use crate::auto_router::AutoRoutePolicy;
    let mut policy =
        AutoRoutePolicy::from_policy_and_prompt(&Default::default(), "review MLUsage", &[], None);
    policy.allowed_providers = vec!["cloud".into()];
    for high in [false, true] {
        policy.is_high_risk = high;
        policy.claude_ml_context_isolation = true;
        for alias in ["claude", "claudeAgent", "anthropic", " CLAUDE "] {
            assert!(policy.allows_endpoint(alias), "{alias} high={high}");
        }
        assert!(policy.allows_endpoint("codex"));
        policy.claude_ml_context_isolation = false;
        assert!(policy.allows_endpoint("claude"), "high={high}");
        for non_cloud in ["qwen4", "bonsai", "colab"] {
            assert!(!policy.allows_endpoint(non_cloud), "{non_cloud} high={high}");
        }
    }
    policy.is_high_risk = false;
    policy.allowed_providers = vec!["local".into(), "colab".into(), "cloud".into()];
    policy.claude_ml_context_isolation = true;
    for excluded in ["qwen4", "bonsai", "colab"] {
        assert!(!policy.allows_endpoint(excluded), "isolated {excluded}");
    }
    policy.claude_ml_context_isolation = false;
    for allowed in ["claude", "qwen4", "bonsai", "colab"] {
        assert!(policy.allows_endpoint(allowed), "unisolated {allowed}");
    }
}
