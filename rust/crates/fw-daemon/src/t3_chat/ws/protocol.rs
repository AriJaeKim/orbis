//! Typed frames for T3's Effect RPC over WebSocket. Each text frame is one JSON object.
use super::Failure;
use crate::{native_harness::SecretValue, t3_chat::valid};
use chrono::{DateTime, Utc};
use fw_core::json::{Limits, parse_strict};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{collections::BTreeMap, fmt};

/// Largest frame accepted in either direction. A receipt is far smaller.
pub(crate) const MAX_FRAME: usize = 64 * 1024;
pub(super) const MAX_TICKET: usize = 4 * 1024;
const MAX_REQUEST_ID: usize = 2048;
/// Each socket carries one request, so its ID is fixed.
const RPC_ID: &str = "1";
const DISPATCH: &str = "orchestration.dispatchCommand";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Decision {
    Accept,
    /// Also allows later matching requests in this session.
    AcceptForSession,
    /// Also allows later matching requests in the project.
    AcceptAlways,
    Decline,
    Cancel,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum Answer {
    One(String),
    Many(Vec<String>),
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Kind {
    #[serde(rename = "runtime-request.respond")]
    Respond,
}

/// There is no agent variant, so a command labelled as an agent's cannot be decoded.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum CreatedBy {
    User,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Source {
    Web,
}

/// One `runtime-request.respond` command, holding either a decision or answers.
#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Respond {
    #[serde(rename = "type")]
    kind: Kind,
    /// T3 replays the first result when it sees the same command ID again.
    command_id: String,
    thread_id: String,
    request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    decision: Option<Decision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    feedback: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    answers: Option<BTreeMap<String, Answer>>,
    created_by: CreatedBy,
    creation_source: Source,
}

/// Feedback and answers are a person's words, so they stay out of logs.
impl fmt::Debug for Respond {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Respond")
            .field("thread_id", &self.thread_id)
            .field("request_id", &self.request_id)
            .field("decision", &self.decision)
            .finish_non_exhaustive()
    }
}

impl Respond {
    pub(crate) fn approval(
        command: &str, thread: &str, request: &str, decision: Decision, feedback: Option<String>,
    ) -> Result<Self, Failure> {
        Self { decision: Some(decision), feedback, ..Self::new(command, thread, request) }.checked()
    }

    /// `answers` maps each question ID to the chosen or typed text.
    pub(crate) fn answers(
        command: &str, thread: &str, request: &str, answers: BTreeMap<String, Answer>,
    ) -> Result<Self, Failure> {
        Self { answers: Some(answers), ..Self::new(command, thread, request) }.checked()
    }

    /// Decode a command under the same rules the constructors apply.
    #[cfg(test)]
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self, Failure> {
        strict::<Self>(bytes, MAX_FRAME).ok_or(Failure::Invalid)?.checked()
    }

    fn new(command: &str, thread: &str, request: &str) -> Self {
        Self {
            kind: Kind::Respond,
            command_id: command.into(),
            thread_id: thread.into(),
            request_id: request.into(),
            decision: None,
            feedback: None,
            answers: None,
            created_by: CreatedBy::User,
            creation_source: Source::Web,
        }
    }

    fn checked(self) -> Result<Self, Failure> {
        let request = !self.request_id.is_empty()
            && self.request_id.len() <= MAX_REQUEST_ID
            && self.request_id.bytes().all(|b| b.is_ascii_graphic());
        let reply = match (&self.decision, &self.answers) {
            (Some(_), None) => true,
            (None, Some(answers)) => {
                self.feedback.is_none()
                    && !answers.is_empty()
                    && answers.keys().all(|id| !id.trim().is_empty())
            }
            _ => false,
        };
        (request && reply && valid(&self.command_id) && valid(&self.thread_id))
            .then_some(self)
            .ok_or(Failure::Invalid)
    }

    /// Whether the command fits in one frame. Check this before reserving anything.
    pub(crate) fn fits(&self) -> bool {
        self.frame().is_ok()
    }

    /// The RPC request frame for this command.
    pub(super) fn frame(&self) -> Result<Vec<u8>, Failure> {
        let request = Request { tag: "Request", id: RPC_ID, method: DISPATCH, payload: self, headers: [] };
        let bytes = serde_json::to_vec(&request).map_err(|_| Failure::Invalid)?;
        if bytes.len() > MAX_FRAME { Err(Failure::Invalid) } else { Ok(bytes) }
    }
}

#[derive(Serialize)]
struct Request<'a> {
    #[serde(rename = "_tag")]
    tag: &'static str,
    id: &'static str,
    #[serde(rename = "tag")]
    method: &'static str,
    payload: &'a Respond,
    headers: [(&'static str, &'static str); 0],
}

/// Where T3 recorded the command.
#[derive(Debug, PartialEq, Eq, Deserialize)]
pub(crate) struct Receipt {
    pub(crate) sequence: u64,
}

#[derive(Deserialize)]
#[serde(tag = "_tag")]
enum ServerFrame {
    /// T3 also sends this unprompted as a heartbeat.
    Pong,
    Exit {
        #[serde(rename = "requestId")]
        request_id: String,
        exit: Exit,
    },
}

#[derive(Deserialize)]
#[serde(tag = "_tag")]
enum Exit {
    Success { value: Receipt },
    Failure { cause: Vec<Value> },
}

/// Read one server frame. `Ok(None)` is a heartbeat. Anything that is not a clear result
/// for our request is [`Failure::Unconfirmed`], because the command was already sent.
pub(super) fn receipt(text: &str) -> Result<Option<Receipt>, Failure> {
    match strict(text.as_bytes(), MAX_FRAME).ok_or(Failure::Unconfirmed)? {
        ServerFrame::Pong => Ok(None),
        ServerFrame::Exit { request_id, .. } if request_id != RPC_ID => Err(Failure::Unconfirmed),
        ServerFrame::Exit { exit: Exit::Success { value }, .. } => Ok(Some(value)),
        // T3 checks the scope before it dispatches. Its other errors can follow a commit.
        ServerFrame::Exit { exit: Exit::Failure { cause }, .. } => Err(match cause.as_slice() {
            [only] if only["_tag"] == "Fail"
                && only["error"]["_tag"] == "EnvironmentAuthorizationError" => Failure::Refused,
            _ => Failure::Unconfirmed,
        }),
    }
}

#[derive(Deserialize)]
struct Ticket {
    ticket: String,
    #[serde(rename = "expiresAt")]
    expires_at: DateTime<Utc>,
}

/// Read a ticket response. The ticket goes into a URL, so only T3's base64url alphabet and
/// its `.` separator are accepted.
pub(super) fn ticket(bytes: &[u8], now: DateTime<Utc>) -> Option<SecretValue> {
    let Ticket { ticket, expires_at } = strict(bytes, MAX_TICKET)?;
    let safe = ticket.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
    (safe && expires_at > now).then(|| SecretValue::new(ticket).ok()).flatten()
}

/// Refuses duplicate keys as well as oversized or malformed JSON.
fn strict<T: DeserializeOwned>(bytes: &[u8], max_bytes: usize) -> Option<T> {
    let value = parse_strict(bytes, Limits { max_bytes, ..Limits::default() }).ok()?;
    serde_json::from_value(value).ok()
}
