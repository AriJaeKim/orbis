//! Turn one T3 row into a card, without guessing.
//!
//! The shapes below are the ones seen at [`super::projection::PROVEN_MIGRATION`]. An unknown field
//! or value means the request cannot be fully understood, so it is never shown as answerable.
use super::{
    Binding, QuestionSpec, Snapshot, Source,
    projection::{Item, Row},
};
use crate::{harness_api::redact_secrets_only, t3_chat::valid};
use fw_contract::payload::{
    ApprovalBody, ApprovalCard, ApprovalCardState, ApprovalChoice, ApprovalExternalDelivery, ApprovalInputMode,
    ApprovalOption, ApprovalQuestion,
};
use fw_core::{
    json::{Limits, parse_strict},
    repo_integrity::is_hidden_obfuscation_char,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};

/// Change this when a card's text or option order changes meaning, so older reviews go stale.
const PRESENTATION_VERSION: &[u8] = b"1";
const MAX_UPSTREAM_ID_BYTES: usize = 2048;
const MAX_QUESTIONS: usize = 16;
const MAX_OPTIONS: usize = 32;
const MAX_JSON_DEPTH: usize = 16;
const MAX_PAYLOAD_BYTES: usize = 64 * 1024;
/// Hex digits in a question or option ID.
const PUBLIC_ID_HEX: usize = 16;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NativeRef {
    driver: String,
    native_id: String,
    strength: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    created_at: String,
    id: String,
    kind: String,
    native_request_ref: NativeRef,
    node_id: String,
    provider_turn_id: String,
    resolved_at: Option<String>,
    response_capability: Capability,
    status: String,
    /// Present only once closed, and never used.
    #[serde(default, rename = "decision")]
    _decision: Option<Value>,
    #[serde(default, rename = "answers")]
    _answers: Option<Value>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
enum Capability {
    #[serde(rename_all = "camelCase")]
    Live {
        #[serde(rename = "providerSessionId")]
        _session: String,
        #[serde(default)]
        supports_feedback: bool,
    },
    /// Answered by the next chat message. How T3 matches that message is unproven.
    Message {},
}

/// Links that every turn item carries.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Links {
    id: String,
    thread_id: String,
    run_id: String,
    node_id: String,
    #[serde(rename = "type")]
    kind: String,
    request_id: String,
}

/// The fields of [`Links`] and the other shared fields. None of them holds anything to review.
const SHARED_KEYS: [&str; 16] = [
    "id", "threadId", "runId", "nodeId", "type", "requestId", "providerThreadId", "providerTurnId", "nativeItemRef",
    "parentItemId", "ordinal", "status", "title", "startedAt", "completedAt", "updatedAt",
];

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct QuestionItem {
    questions: Vec<UpstreamQuestion>,
    #[serde(default)]
    response_mode: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpstreamQuestion {
    id: String,
    header: String,
    question: String,
    options: Vec<UpstreamOption>,
    #[serde(default)]
    multi_select: bool,
    #[serde(default = "yes")]
    required: bool,
    /// Absent means T3 did not say, so free text is not offered beside options.
    #[serde(default)]
    allow_custom_answer: bool,
}
fn yes() -> bool {
    true
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct UpstreamOption {
    label: String,
    description: String,
    #[serde(default)]
    value: Option<String>,
}
impl UpstreamOption {
    /// T3 stores the value when there is one and the label otherwise.
    fn answer(&self) -> &str {
        self.value.as_deref().unwrap_or(&self.label)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ApprovalItem {
    prompt: String,
    #[serde(default)]
    reason: Option<String>,
    request_kind: String,
    #[serde(default)]
    full_access_override: Option<String>,
    #[serde(default)]
    options: Option<Vec<ApprovalItemOption>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ApprovalItemOption {
    decision: String,
    label: String,
}

/// `None` means the row cannot be shown as a card at all.
pub(super) fn snapshot(source: &Source, row: &Row, proven: bool) -> Option<Snapshot> {
    let request: Request = strict(row.payload.as_deref()?)?;
    let item = row.item.as_ref()?;
    let binding = bind(&source.instance, row, &request, item)?;
    if request.status != "pending" || request.resolved_at.is_some() || item.status != "waiting" {
        return None;
    }
    let id = card_id(&binding);
    let (live, feedback) = match request.response_capability {
        Capability::Live { supports_feedback, .. } => (true, supports_feedback),
        Capability::Message {} => (false, false),
    };
    let content = content(item)?;
    let mut review = match (row.kind.as_str(), item.kind.as_str()) {
        ("command", "approval_request") => approval(serde_json::from_value(content).ok()?, row)?,
        ("user_input", "user_input_request") => questions(&serde_json::from_value(content).ok()?, &id)?,
        _ => return None,
    };
    // Digest the text before redaction, so a hidden change still makes the review stale.
    let action_sha256 = hex_digest(&[
        b"orbis t3 action 1",
        id.as_bytes(),
        &review.upstream,
        &serde_json::to_vec(&review.body).ok()?,
        &[u8::from(live), u8::from(feedback)],
    ]);
    let revision = hex_digest(&[
        b"orbis t3 revision 1",
        action_sha256.as_bytes(),
        binding.incarnation.as_bytes(),
        source.runtime.as_bytes(),
        PRESENTATION_VERSION,
        // T3 records no expiry for these requests.
        b"no expiry",
    ]);
    redact(&mut review.body);
    let card = ApprovalCard {
        id,
        revision,
        action_sha256,
        thread_id: binding.thread_id.clone(),
        run_id: binding.run_id.clone(),
        project_id: binding.project_id.clone(),
        requested_by: request.native_request_ref.driver,
        requested_at: row.created_at.clone(),
        expires_at: None,
        state: if proven && live && review.answerable {
            ApprovalCardState::Pending
        } else {
            ApprovalCardState::Unavailable
        },
        body: review.body,
    };
    Some(Snapshot { binding, runtime: source.runtime, card, question_map: review.questions, feedback })
}

/// The card ID of a request that T3 has closed, if the row still identifies it.
pub(super) fn closed_id(instance: &str, row: &Row) -> Option<String> {
    let request: Request = strict(row.payload.as_deref()?)?;
    bind(instance, row, &request, row.item.as_ref()?).map(|binding| card_id(&binding))
}

/// Every link must agree. T3's node column does not name the request, so it is not used.
fn bind(instance: &str, row: &Row, request: &Request, item: &Item) -> Option<Binding> {
    let links: Links = strict(&item.payload)?;
    let opaque =
        |id: &String| !id.is_empty() && id.len() <= MAX_UPSTREAM_ID_BYTES && id.bytes().all(|b| b.is_ascii_graphic());
    let native = &request.native_request_ref;
    let linked = request.id == row.request_id
        && request.kind == row.kind
        && request.node_id == row.node_id
        && request.created_at == row.created_at
        && links.id == item.id
        && links.kind == item.kind
        && links.request_id == row.request_id
        && links.thread_id == row.thread_id
        && links.run_id == row.run_id
        && links.node_id == row.node_id;
    let safe = valid(&row.thread_id)
        && [&row.request_id, &row.run_id, &row.node_id, &row.project_id, &item.id].into_iter().all(opaque)
        && !native.driver.is_empty()
        && clean(&native.driver)
        && chrono::DateTime::parse_from_rfc3339(&row.created_at).is_ok();
    (linked && safe).then(|| Binding {
        instance_id: instance.to_owned(),
        project_id: row.project_id.clone(),
        thread_id: row.thread_id.clone(),
        run_id: row.run_id.clone(),
        node_id: row.node_id.clone(),
        runtime_request_id: row.request_id.clone(),
        incarnation: hex_digest(&[
            row.created_at.as_bytes(),
            item.id.as_bytes(),
            request.provider_turn_id.as_bytes(),
            native.driver.as_bytes(),
            native.native_id.as_bytes(),
            native.strength.as_bytes(),
        ]),
    })
}

fn card_id(binding: &Binding) -> String {
    let digest = hex_digest(&[
        b"orbis t3 request 1",
        binding.instance_id.as_bytes(),
        binding.project_id.as_bytes(),
        binding.thread_id.as_bytes(),
        binding.run_id.as_bytes(),
        binding.node_id.as_bytes(),
        binding.runtime_request_id.as_bytes(),
        binding.incarnation.as_bytes(),
    ]);
    format!("{}{}", super::ID_PREFIX, &digest[..super::ID_HEX])
}

/// SHA-256 over length-prefixed parts, so no two lists of parts share an input.
pub(super) fn hex_digest(parts: &[&[u8]]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    hex::encode(hash.finalize())
}

fn strict<T: DeserializeOwned>(text: &str) -> Option<T> {
    let limits = Limits { max_bytes: MAX_PAYLOAD_BYTES, max_depth: MAX_JSON_DEPTH };
    serde_json::from_value(parse_strict(text.as_bytes(), limits).ok()?).ok()
}

/// The item without the shared fields. What is left must match its type exactly.
fn content(item: &Item) -> Option<Value> {
    let mut value: Value = strict(&item.payload)?;
    value.as_object_mut()?.retain(|key, _| !SHARED_KEYS.contains(&key.as_str()));
    Some(value)
}

/// What the owner sees, and whether all of it can be trusted.
struct Review {
    body: ApprovalBody,
    questions: BTreeMap<String, QuestionSpec>,
    /// T3's own content, including parts the card does not show.
    upstream: Vec<u8>,
    answerable: bool,
}

fn approval(item: ApprovalItem, row: &Row) -> Option<Review> {
    if item.request_kind != "command" {
        return None;
    }
    let upstream = serde_json::to_vec(&item).ok()?;
    let options = item.options.unwrap_or_default();
    // Without a list from T3 the supported choices are unknown, so none is offered.
    let allowed: Vec<_> = [
        ("accept", ApprovalChoice::Accept),
        ("decline", ApprovalChoice::Decline),
        ("cancel", ApprovalChoice::Cancel),
    ]
    .into_iter()
    .filter(|(name, _)| options.iter().any(|option| option.decision == *name))
    .map(|(_, choice)| choice)
    .collect();
    let distinct = options.iter().map(|option| &option.decision).collect::<HashSet<_>>().len() == options.len();
    let effect = item.reason.unwrap_or_else(|| "T3 gave no reason.".into());
    let target = format!("{} / {}", row.project_title, row.thread_title);
    let answerable = distinct
        && !allowed.is_empty()
        && !item.prompt.trim().is_empty()
        && item.full_access_override.as_deref().is_none_or(|v| matches!(v, "ask_rule" | "provider_check"))
        && [&item.prompt, &effect, &target].into_iter().all(|text| clean(text))
        && options.iter().all(|option| clean(&option.label));
    Some(Review {
        body: ApprovalBody::Approval {
            title: "Run a command".into(),
            action: item.prompt,
            target,
            scope: "This request only".into(),
            effect,
            allowed,
        },
        questions: BTreeMap::new(),
        upstream,
        answerable,
    })
}

fn questions(item: &QuestionItem, card: &str) -> Option<Review> {
    let upstream = serde_json::to_vec(item).ok()?;
    if !(1..=MAX_QUESTIONS).contains(&item.questions.len())
        || item.questions.iter().any(|question| question.options.len() > MAX_OPTIONS)
    {
        return None;
    }
    if let Some(secret) = item.questions.iter().find(|question| asks_for_secret(question)) {
        return Some(Review {
            body: ApprovalBody::Secret {
                label: "This question asks for a secret".into(),
                hint: question_text(secret),
                delivery: ApprovalExternalDelivery::T3Only,
            },
            questions: BTreeMap::new(),
            upstream,
            answerable: false,
        });
    }
    let distinct = item.questions.iter().map(|question| &question.id).collect::<HashSet<_>>().len();
    // `responseMode` was only seen on requests that the next chat message answers.
    let answerable =
        item.response_mode.is_none() && distinct == item.questions.len() && item.questions.iter().all(sound);
    let mut specs = BTreeMap::new();
    let mut shown = Vec::new();
    for (index, question) in item.questions.iter().enumerate() {
        let id = public_id("q", &[card, &index.to_string(), &question.id]);
        let mode = match (question.options.is_empty(), question.multi_select) {
            (true, _) => ApprovalInputMode::Text,
            (false, true) => ApprovalInputMode::Multiple,
            (false, false) => ApprovalInputMode::Single,
        };
        // How T3 stores typed text beside several choices is unproven.
        let allow_text = mode == ApprovalInputMode::Text
            || (mode == ApprovalInputMode::Single && question.allow_custom_answer);
        let (choices, options) = question
            .options
            .iter()
            .enumerate()
            .map(|(position, option)| {
                let option_id = public_id("o", &[&id, &position.to_string(), option.answer()]);
                let choice = (option_id.clone(), option.answer().to_owned());
                let (label, description) = (option.label.clone(), option.description.clone());
                (choice, ApprovalOption { id: option_id, label, description })
            })
            .unzip();
        let required = question.required;
        specs.insert(id.clone(), QuestionSpec { upstream_id: question.id.clone(), mode, allow_text, required, choices });
        shown.push(ApprovalQuestion { id, text: question_text(question), mode, options, allow_text, required });
    }
    Some(Review { body: ApprovalBody::Question { questions: shown }, questions: specs, upstream, answerable })
}

/// Whether the owner can see exactly what is asked and each choice maps to one answer.
fn sound(question: &UpstreamQuestion) -> bool {
    let distinct = |text: fn(&UpstreamOption) -> &str| {
        question.options.iter().map(text).collect::<HashSet<_>>().len() == question.options.len()
    };
    !question.id.trim().is_empty()
        && !question.question.trim().is_empty()
        && !(question.multi_select && question.options.is_empty())
        && clean(&question.header)
        && clean(&question.question)
        && distinct(UpstreamOption::answer)
        && distinct(|option| &option.label)
        && question.options.iter().all(|option| {
            !option.label.trim().is_empty()
                && !option.answer().trim().is_empty()
                && [&option.label, &option.description, option.answer()].into_iter().all(clean)
        })
}

fn public_id(kind: &str, parts: &[&str]) -> String {
    let parts: Vec<_> = parts.iter().map(|part| part.as_bytes()).collect();
    format!("{kind}-{}", &hex_digest(&parts)[..PUBLIC_ID_HEX])
}

fn question_text(question: &UpstreamQuestion) -> String {
    match question.header.trim() {
        header if question.question.contains(header) => question.question.clone(),
        header => format!("{header}\n{}", question.question),
    }
}

/// T3 stores answers in the thread, so a typed secret must never be collected here. A choice
/// between options that only mention a secret is fine.
fn asks_for_secret(question: &UpstreamQuestion) -> bool {
    const WORDS: [&str; 14] = [
        "password", "passwords", "passcode", "passphrase", "pin", "otp", "2fa", "mfa", "secret", "token", "credential",
        "credentials", "apikey", "cvv",
    ];
    const PHRASES: [&str; 6] =
        [" api key ", " private key ", " access key ", " recovery code ", " verification code ", " one time code "];
    if !question.options.is_empty() && !question.allow_custom_answer {
        return false;
    }
    let text = format!("{} {} {}", question.id, question.header, question.question).to_lowercase();
    let words: Vec<_> = text.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty()).collect();
    let joined = format!(" {} ", words.join(" "));
    words.iter().any(|word| WORDS.contains(word)) || PHRASES.iter().any(|phrase| joined.contains(phrase))
}

/// Text that is safe to show as is: nothing invisible, and nothing the redactor would hide.
pub(super) fn clean(text: &str) -> bool {
    text.chars().all(visible) && redact_secrets_only(text) == text
}

fn visible(c: char) -> bool {
    (!c.is_control() || matches!(c, '\n' | '\t')) && !is_hidden_obfuscation_char(c)
}

/// A card with text that is not [`clean`] is still listed. Hide its secrets and mark invisible
/// characters.
fn redact(body: &mut ApprovalBody) {
    let fix = |text: &mut String| {
        if !clean(text) {
            *text = redact_secrets_only(text)
                .chars()
                .map(|c| if visible(c) { c } else { char::REPLACEMENT_CHARACTER })
                .collect();
        }
    };
    match body {
        ApprovalBody::Approval { action, target, effect, .. } => [action, target, effect].into_iter().for_each(fix),
        ApprovalBody::Secret { label, hint, .. } => [label, hint].into_iter().for_each(fix),
        ApprovalBody::Question { questions } => {
            for question in questions {
                fix(&mut question.text);
                for option in &mut question.options {
                    fix(&mut option.label);
                    fix(&mut option.description);
                }
            }
        }
    }
}
