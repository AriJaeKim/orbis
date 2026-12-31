/// Descriptive only. Ordered by specificity so path order cannot change a tie.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptDomain {
    MlRag,
    GameEngine,
    Ui,
    Docs,
    InfraCore,
    #[default]
    None,
}

impl PromptDomain {
    fn detect(prompt: &str, paths: &[String]) -> Self {
        let mut best = Self::None;
        for text in std::iter::once(prompt).chain(paths.iter().map(String::as_str)) {
            let mut prev = "";
            for word in text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()) {
                let candidate = match word {
                    "ml" | "rag" | "onnx" | "gliclass" | "tokenizer" | "tokenizers"
                    | "embedding" | "embeddings" | "reranker" | "retrieval" | "llm" => Self::MlRag,
                    "bevy" | "unity" | "unreal" | "godot" | "shader" | "shaders" | "ecs" => {
                        Self::GameEngine
                    }
                    "engine" if prev == "game" => Self::GameEngine,
                    "ui" | "frontend" | "desktop" | "css" | "tsx" | "react" | "tauri" => Self::Ui,
                    "docs" | "documentation" | "readme" | "markdown" | "md" => Self::Docs,
                    "infra" | "infrastructure" | "core" | "daemon" | "ci" | "workflows" => {
                        Self::InfraCore
                    }
                    _ => Self::None,
                };
                if candidate < best {
                    best = candidate;
                }
                prev = word;
            }
        }
        best
    }
}

/// Default deterministic coder and non-coder high-risk rules.
#[must_use]
pub fn default_high_risk_rules() -> Vec<HighRiskRule> {
    vec![
        HighRiskRule {
            id: "coder_auth".into(),
            domain: RiskDomain::Coder,
            label: "Auth & Identity".into(),
            patterns: vec![
                "auth".into(),
                "oauth".into(),
                "jwt".into(),
                "session".into(),
                "login".into(),
                "rbac".into(),
                "acl".into(),
                "permission".into(),
                "sudo".into(),
                "iam".into(),
            ],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        },
        HighRiskRule {
            id: "coder_secrets".into(),
            domain: RiskDomain::Coder,
            label: "Secrets & Credentials".into(),
            patterns: vec![
                "secret".into(),
                "api_key".into(),
                "apikey".into(),
                "private_key".into(),
                "token".into(),
                "credential".into(),
                ".env".into(),
                "vault".into(),
                "kms".into(),
                "signing_key".into(),
            ],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        },
        HighRiskRule {
            id: "coder_hooks".into(),
            domain: RiskDomain::Coder,
            label: "Hooks & Guards".into(),
            patterns: vec![
                "hook".into(),
                "pre-commit".into(),
                "pre-push".into(),
                "guard".into(),
                "bypass".into(),
                "allowlist".into(),
                "sandbox".into(),
            ],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        },
        HighRiskRule {
            id: "coder_release".into(),
            domain: RiskDomain::Coder,
            label: "Install, Update, Release & Rollback".into(),
            patterns: vec![
                "install".into(),
                "update".into(),
                "release".into(),
                "rollback".into(),
                "installer".into(),
                "msi".into(),
                "apk".into(),
                "upgrade".into(),
                "downgrade".into(),
            ],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        },
        HighRiskRule {
            id: "coder_pruning".into(),
            domain: RiskDomain::Coder,
            label: "Destructive Pruning & Cleanup".into(),
            patterns: vec![
                "rm -rf".into(),
                "rmdir".into(),
                "prune".into(),
                "purge".into(),
                "force-push".into(),
                "push --force".into(),
                "reset --hard".into(),
                "clean -fd".into(),
            ],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        },
        HighRiskRule {
            id: "coder_migrations".into(),
            domain: RiskDomain::Coder,
            label: "Database & Schema Migrations".into(),
            patterns: vec![
                "migration".into(),
                "migrations".into(),
                "migrate".into(),
                "alter table".into(),
                "drop table".into(),
                "drop column".into(),
                "truncate".into(),
                "schema.sql".into(),
            ],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        },
        HighRiskRule {
            id: "coder_gate_lock".into(),
            domain: RiskDomain::Coder,
            label: "Gate & Lock Safety".into(),
            patterns: vec![
                "gate_queue".into(),
                "lockfile".into(),
                "flock".into(),
                "merge_gate".into(),
                "neon_merge".into(),
                "branch_protection".into(),
            ],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        },
        HighRiskRule {
            id: "coder_prod_deploy".into(),
            domain: RiskDomain::Coder,
            label: "Production Deployments".into(),
            patterns: vec![
                "deploy prod".into(),
                "deploy to prod".into(),
                "deploy to production".into(),
                "production deploy".into(),
                "prod database".into(),
                "drop database".into(),
                "delete database".into(),
                "force push".into(),
                "git push -f".into(),
                "password".into(),
                "wrangler deploy".into(),
                "kubectl apply".into(),
                "terraform apply".into(),
                "helm upgrade".into(),
                "fly deploy".into(),
            ],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        },
        HighRiskRule {
            id: "non_coder_financial".into(),
            domain: RiskDomain::NonCoder,
            label: "Financial, Payments, Taxes & Contracts".into(),
            patterns: vec![
                "payment".into(),
                "payments".into(),
                "invoice".into(),
                "wire transfer".into(),
                "bank account".into(),
                "credit card".into(),
                "tax".into(),
                "taxes".into(),
                "irs".into(),
                "payroll".into(),
                "contract".into(),
                "billing".into(),
                "refund".into(),
                "stripe".into(),
                "ach".into(),
            ],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        },
        HighRiskRule {
            id: "non_coder_legal_medical_hr".into(),
            domain: RiskDomain::NonCoder,
            label: "Legal, Medical & HR Advice".into(),
            patterns: vec![
                "legal advice".into(),
                "lawsuit".into(),
                "subpoena".into(),
                "nda".into(),
                "hipaa".into(),
                "medical diagnosis".into(),
                "prescription".into(),
                "patient".into(),
                "termination".into(),
                "hr complaint".into(),
                "disciplinary".into(),
                "workers comp".into(),
            ],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        },
        HighRiskRule {
            id: "non_coder_pii_accounts".into(),
            domain: RiskDomain::NonCoder,
            label: "PII & Account / Password Changes".into(),
            patterns: vec![
                "ssn".into(),
                "social security".into(),
                "passport".into(),
                "driver license".into(),
                "pii".into(),
                "password change".into(),
                "reset password".into(),
                "change email".into(),
                "2fa".into(),
                "mfa".into(),
                "recovery code".into(),
            ],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        },
        HighRiskRule {
            id: "non_coder_external_comms".into(),
            domain: RiskDomain::NonCoder,
            label: "External Publishing & Communications".into(),
            patterns: vec![
                "send email".into(),
                "post to slack".into(),
                "slack message".into(),
                "discord".into(),
                "tweet".into(),
                "publish blog".into(),
                "press release".into(),
                "shared drive".into(),
                "google drive".into(),
                "share externally".into(),
            ],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        },
        HighRiskRule {
            id: "non_coder_irreversible_delete".into(),
            domain: RiskDomain::NonCoder,
            label: "Irreversible File & Data Deletions".into(),
            patterns: vec![
                "permanently delete".into(),
                "delete all files".into(),
                "wipe disk".into(),
                "format drive".into(),
                "erase account".into(),
                "shred".into(),
                "empty trash".into(),
                "irreversible delete".into(),
            ],
            enabled: true,
            action: RiskAction::EscalateAndConfirm,
        },
    ]
}

/// Outcome phrases for the prediction model. High-risk work has none: only the
/// deterministic rules may select it.
#[cfg(any(test, feature = "onnx-decision"))]
fn default_classifier_label(category_id: &str) -> Option<&'static str> {
    Some(match category_id {
        CATEGORY_GENERAL_CHAT => "Answer a casual question or explain a concept",
        CATEGORY_WRITING_COMMS => "Write, rewrite, summarize or edit prose",
        CATEGORY_RESEARCH_ANALYSIS => "Investigate evidence, compare options or design a solution",
        CATEGORY_CODING_REFACTORING => "Create or modify source code to implement a change",
        CATEGORY_REVIEW_QA => "Inspect existing work for defects and report findings",
        CATEGORY_TESTING_VERIFICATION => "Run checks, reproduce failures or verify regressions",
        _ => return None,
    })
}

/// Default 7-category Auto Mode routing matrix.
#[must_use]
pub fn default_task_categories() -> Vec<TaskCategory> {
    vec![
        TaskCategory {
            id: CATEGORY_GENERAL_CHAT.into(),
            label: "General / Chat".into(),
            classifier_label: None,
            allowed_providers: vec!["local".into(), "colab".into(), "cloud".into()],
            custom: false,
        },
        TaskCategory {
            id: CATEGORY_WRITING_COMMS.into(),
            label: "Writing & Comms".into(),
            classifier_label: None,
            allowed_providers: vec!["local".into(), "colab".into(), "cloud".into()],
            custom: false,
        },
        TaskCategory {
            id: CATEGORY_RESEARCH_ANALYSIS.into(),
            label: "Research & Analysis".into(),
            classifier_label: None,
            allowed_providers: vec!["colab".into(), "cloud".into()],
            custom: false,
        },
        TaskCategory {
            id: CATEGORY_CODING_REFACTORING.into(),
            label: "Coding & Refactoring".into(),
            classifier_label: None,
            allowed_providers: vec!["local".into(), "colab".into(), "cloud".into()],
            custom: false,
        },
        TaskCategory {
            id: CATEGORY_REVIEW_QA.into(),
            label: "Review & QA".into(),
            classifier_label: None,
            allowed_providers: vec!["cloud".into(), "colab".into()],
            custom: false,
        },
        TaskCategory {
            id: CATEGORY_TESTING_VERIFICATION.into(),
            label: "Testing & Verification".into(),
            classifier_label: None,
            allowed_providers: vec!["local".into(), "colab".into(), "cloud".into()],
            custom: false,
        },
        TaskCategory {
            id: CATEGORY_HIGH_RISK_SENSITIVE.into(),
            label: "High-Risk / Sensitive".into(),
            classifier_label: None,
            allowed_providers: vec!["cloud".into()],
            custom: false,
        },
    ]
}

fn validate_slug_id(id: &str) -> bool {
    (1..=MAX_ID_LEN).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

/// Validate a fleet peer identifier (`[a-zA-Z0-9._-]{1,64}`, no control chars, `..`, or leading/trailing `.`).
#[must_use]
pub fn validate_peer_id(id: &str) -> bool {
    (1..=MAX_PEER_ID_LEN).contains(&id.len())
        && !id.contains("..")
        && !id.starts_with('.')
        && !id.ends_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn validate_label(label: &str) -> bool {
    let trimmed = label.trim();
    !trimmed.is_empty()
        && label.len() <= MAX_LABEL_LEN
        && !label.bytes().any(|b| b.is_ascii_control())
}

fn is_word_char(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

fn is_test_path(path_lower: &str) -> bool {
    let normalized = path_lower.replace('\\', "/");
    normalized.starts_with("tests/")
        || normalized.contains("/tests/")
        || normalized.contains("/__tests__/")
        || normalized.starts_with("__tests__/")
        || normalized.rsplit('/').next().is_some_and(|file| {
            file.starts_with("test_")
                || file.contains("_test.")
                || file.contains(".test.")
                || file.contains(".spec.")
        })
}

/// Whether `word` is `want`, allowing a plural `s`.
fn same_word(word: &str, want: &str) -> bool {
    word == want || word.strip_suffix('s') == Some(want)
}

/// `contract` in the sense of a legal agreement. An engineering contract is named by the word
/// next to it, unless a legal term is close by ("sign the data contract").
fn mentions_agreement(words: &[&str]) -> bool {
    const BEFORE: [&str; 7] =
        ["api", "type", "interface", "data", "design", "module", "schema"];
    const AFTER: [&str; 2] = ["test", "testing"];
    const LEGAL: [&str; 14] = [
        "sign", "signed", "signing", "signature", "legal", "lease", "vendor", "employment",
        "negotiate", "terminate", "renew", "renewal", "cancel", "approve",
    ];
    const LEGAL_WINDOW_WORDS: usize = 3;
    let listed = |word: &str, list: &[&str]| list.iter().any(|want| same_word(word, want));
    words.iter().enumerate().any(|(i, word)| {
        if !same_word(word, "contract") {
            return false;
        }
        let engineering = i.checked_sub(1).is_some_and(|prev| listed(words[prev], &BEFORE))
            || words.get(i + 1).is_some_and(|next| listed(next, &AFTER));
        let near = i.saturating_sub(LEGAL_WINDOW_WORDS)
            ..words.len().min(i + LEGAL_WINDOW_WORDS + 1);
        !engineering || words[near].iter().any(|w| listed(w, &LEGAL))
    })
}

/// Split identifiers before folding case, including the acronym in `APITokenStore`.
fn identifier_has_token(raw: &str) -> bool {
    let mut split = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    let mut prev = ' ';
    while let Some(c) = chars.next() {
        if c.is_uppercase()
            && (prev.is_lowercase()
                || (prev.is_uppercase() && chars.peek().is_some_and(|next| next.is_lowercase())))
        {
            split.push(' ');
        }
        split.push(c.to_ascii_lowercase());
        prev = c;
    }
    split.split(|c: char| !c.is_alphanumeric()).any(|word| same_word(word, "token"))
}

/// Match one pattern of a high-risk rule. Saved policies contain the bare words `ach`,
/// `token`, `patient` and `contract`, so the built-in rules that ship them narrow them here. Every
/// other pattern, and the same words in any other rule, use [`pattern_matches_text`].
fn rule_pattern_matches(rule: &HighRiskRule, pattern: &str, (raw, haystack): (&str, &str)) -> bool {
    let words = || -> Vec<&str> {
        haystack
            .split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .collect()
    };
    match (rule.domain, rule.id.as_str(), pattern) {
        (RiskDomain::Coder, "coder_secrets", "token") => {
            words().iter().any(|word| same_word(word, pattern)) || identifier_has_token(raw)
        }
        (RiskDomain::NonCoder, "non_coder_financial", "ach")
        | (RiskDomain::NonCoder, "non_coder_legal_medical_hr", "patient") => {
            words().iter().any(|word| same_word(word, pattern))
        }
        (RiskDomain::NonCoder, "non_coder_financial", "contract") => mentions_agreement(&words()),
        _ => pattern_matches_text(pattern, haystack),
    }
}

/// Match `pattern` (already trimmed & lowercase) against `haystack` (already lowercase).
/// Purely alphanumeric patterns require a left word boundary (prefix match) so e.g.
/// `"tax"` does not match `"syntax"`, while `"auth"` catches `"authentication"` and
/// `"token"` catches `"tokens"` (preferring safe recall over silent high-risk misses).
fn pattern_matches_text(pattern: &str, haystack: &str) -> bool {
    if pattern.is_empty() || haystack.is_empty() {
        return false;
    }
    let require_left_boundary = pattern.bytes().all(is_word_char);
    if !require_left_boundary {
        return haystack.contains(pattern);
    }
    let bytes = haystack.as_bytes();
    let mut offset = 0;
    while let Some(pos) = haystack[offset..].find(pattern) {
        let start = offset + pos;
        let left_ok = start == 0 || !is_word_char(bytes[start - 1]);
        if left_ok {
            return true;
        }
        offset = start + 1;
    }
    false
}

fn contains_any_word(haystack: &str, patterns: &[&str]) -> bool {
    patterns
        .iter()
        .any(|pat| pattern_matches_text(pat, haystack))
}

fn map_error(err: AutoPolicyError) -> Response {
    match err {
        AutoPolicyError::StoreUnavailable => error(503, "store_unavailable"),
        AutoPolicyError::InvalidInput(code) => error(400, code),
    }
}

fn parse_json_object<T: serde::de::DeserializeOwned>(
    body: &[u8],
    max_bytes: usize,
) -> Result<T, Response> {
    if body.is_empty() {
        return Err(error(400, "empty_body"));
    }
    if body.len() > max_bytes {
        return Err(error(413, "payload_too_large"));
    }
    let limits = Limits {
        max_bytes,
        ..Limits::default()
    };
    let value = parse_strict(body, limits).map_err(|_| error(400, "invalid_json"))?;
    if !value.is_object() {
        return Err(error(400, "invalid_request"));
    }
    serde_json::from_value(value).map_err(|_| error(400, "invalid_request"))
}

/// Handle `GET` / `HEAD` / `PUT /v1/auto/policy` after auth preflight.
pub(crate) fn respond_auto_policy(
    head: &Head<'_>,
    store: Option<&AutoPolicyStore>,
    now: DateTime<Utc>,
) -> Response {
    if !matches!(head.method, "GET" | "HEAD" | "PUT") {
        return error_with_allow(405, "method_not_allowed", Some("GET, HEAD, PUT"));
    }
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Some(store) = store else {
        return error(503, "endpoint_unavailable");
    };
    if matches!(head.method, "GET" | "HEAD") {
        return match store.load() {
            Ok(policy) => json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "policy": policy,
                    "updated_at_ms": policy.updated_at_ms,
                }),
            ),
            Err(err) => map_error(err),
        };
    }

    let update: AutoPolicyUpdate = match parse_json_object(head.body, MAX_AUTO_POLICY_BODY_BYTES) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    match store.replace(update, now.timestamp_millis()) {
        Ok(policy) => json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "ok": true,
                "policy": policy,
                "updated_at_ms": policy.updated_at_ms,
            }),
        ),
        Err(err) => map_error(err),
    }
}

/// Handle `POST /v1/auto/classify` after auth preflight.
pub(crate) fn respond_auto_classify(head: &Head<'_>, store: Option<&AutoPolicyStore>) -> Response {
    if head.method != "POST" {
        return error_with_allow(405, "method_not_allowed", Some("POST"));
    }
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Some(store) = store else {
        return error(503, "endpoint_unavailable");
    };
    let req: ClassifyPromptRequest =
        match parse_json_object(head.body, MAX_AUTO_CLASSIFY_BODY_BYTES) {
            Ok(r) => r,
            Err(resp) => return resp,
        };
    match store.classify_with_backend(&req) {
        Ok(classified) => json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "domain": classified.response.domain,
                "risk_level": classified.response.risk_level,
                "matched_rules": classified.response.matched_rules,
                "requires_action_confirmation": classified.response.requires_action_confirmation,
                "suggested_category": classified.response.suggested_category,
                "backend": classified.backend,
                "confidence": classified.confidence,
                "fallback_reason": classified.fallback_reason,
            }),
        ),
        Err(err) => map_error(err),
    }
}
