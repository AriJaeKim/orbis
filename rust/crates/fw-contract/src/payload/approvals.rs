//! T3 approval cards, replies and secret prompts for the owner's approval screen.
//!
//! These are read-only projections and are separate from native `apr-` approvals. Types that can
//! hold operator text, answers or secrets do not implement `Debug`, so they cannot reach a log.
use super::PendingApproval;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Native approvals. `t3` is present only for a signed-in owner.
#[derive(Serialize, Deserialize, JsonSchema)]
pub struct ApprovalsResponse {
    pub schema_version: u8,
    pub ok: bool,
    pub count: usize,
    pub pending: Vec<PendingApproval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t3: Option<ApprovalSection>,
}

/// Whether T3 requests could be read. Anything but `ok` is unknown, never "none".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalAvailability {
    Ok,
    Offline,
    Unsupported,
    Unavailable,
    NeedsEnrollment,
}

/// T3 requests waiting for the owner.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApprovalSection {
    pub status: ApprovalAvailability,
    pub truncated: bool,
    pub items: Vec<ApprovalCard>,
}

/// What Orbis knows about one card. `recorded` means T3 stored the reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalCardState {
    Pending,
    Sending,
    Recorded,
    Unconfirmed,
    Unavailable,
}

/// One T3 request, pinned by `revision` and `action_sha256`.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApprovalCard {
    pub id: String,
    pub revision: String,
    pub action_sha256: String,
    pub thread_id: String,
    pub run_id: String,
    pub project_id: String,
    pub requested_by: String,
    pub requested_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    pub state: ApprovalCardState,
    pub body: ApprovalBody,
}

/// Answers for a single action. There is no session-wide or permanent choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalChoice {
    Accept,
    Decline,
    Cancel,
}

/// What the owner is asked. A secret can only be entered in T3.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ApprovalBody {
    Approval {
        title: String,
        action: String,
        target: String,
        scope: String,
        effect: String,
        allowed: Vec<ApprovalChoice>,
    },
    Question {
        questions: Vec<ApprovalQuestion>,
    },
    Secret {
        label: String,
        hint: String,
        delivery: ApprovalExternalDelivery,
    },
}

/// Where a T3 secret must be entered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalExternalDelivery {
    #[serde(rename = "t3_only")]
    T3Only,
}

/// How a question is answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalInputMode {
    Single,
    Multiple,
    Text,
}

/// One choice in a question.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApprovalOption {
    pub id: String,
    pub label: String,
    pub description: String,
}

/// One question, in T3 order.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApprovalQuestion {
    pub id: String,
    pub text: String,
    pub mode: ApprovalInputMode,
    pub options: Vec<ApprovalOption>,
    pub allow_text: bool,
    pub required: bool,
}

/// One reply to the exact card the owner reviewed.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApprovalRespondInput {
    pub revision: String,
    pub action_sha256: String,
    #[serde(rename = "attemptId")]
    pub attempt_id: String,
    pub reply: ApprovalReply,
}

/// A decision, or an answer to every required question.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ApprovalReply {
    Approval {
        decision: ApprovalChoice,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        feedback: Option<String>,
    },
    Question {
        answers: Vec<ApprovalAnswer>,
    },
}

/// One typed answer. Options are named by ID, never by label.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ApprovalAnswer {
    Single { question_id: String, option_id: String },
    Multiple { question_id: String, option_ids: Vec<String> },
    Text { question_id: String, text: String },
}

/// Look up one earlier attempt. This never sends the reply again.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApprovalCheckInput {
    pub revision: String,
    pub action_sha256: String,
    #[serde(rename = "attemptId")]
    pub attempt_id: String,
}

/// What is known about an attempt. Only `recorded` means T3 stored it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalOutcome {
    Recorded,
    Sending,
    Unconfirmed,
    ResolvedElsewhere,
    Unknown,
}

/// Result of a reply or a check. `sequence` is a decimal string.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApprovalReceipt {
    pub schema_version: u8,
    pub ok: bool,
    pub id: String,
    pub revision: String,
    pub action_sha256: String,
    #[serde(rename = "attemptId")]
    pub attempt_id: String,
    pub status: ApprovalOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequence: Option<String>,
}

/// How a native secret reaches the requester.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDelivery {
    File,
    Token,
}

/// A pending native secret prompt. It never holds the value.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApprovalSecretMetadata {
    pub request_id: String,
    pub label: String,
    pub hint: String,
    pub delivery: ApprovalDelivery,
    pub created_at: String,
    pub expires_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
}

/// Pending native secret prompts.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApprovalSecretsResponse {
    pub schema_version: u8,
    pub ok: bool,
    pub count: usize,
    pub pending: Vec<ApprovalSecretMetadata>,
}

/// The secret the owner typed.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApprovalSecretSubmit {
    #[schemars(extend("writeOnly" = true))]
    pub value: String,
}

/// Cancelling takes no fields.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApprovalSecretCancel {}

/// Result of a secret prompt action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalSecretStatus {
    Submitted,
    Cancelled,
}

/// Receipt without the value or its file path.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApprovalSecretReceipt {
    pub schema_version: u8,
    pub ok: bool,
    pub request_id: String,
    pub status: ApprovalSecretStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<ApprovalDelivery>,
}
