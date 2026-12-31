//! Team roster, invite and approval-role store plus HTTP helpers backing the desktop
//! `TeamCloudCollaborationPanel`. Wire shapes mirror `cloudHudState.ts`
//! (`TeammateRecord`, `HostInviteResult`, `HostRoleChangeResult`, `HostAuthReceipt`).
//! State is the registered `team_collab.json` CanonicalJson store, written owner-only
//! through [`crate::storage::atomic_private`] because it holds teammate emails.
#![forbid(unsafe_code)]

use crate::storage::{atomic_private, ensure_dir_no_reparse, nonce, read};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use fw_http_proto::{
    Head, Response, SCHEMA_VERSION, error, error_with_allow, json_response,
    parse_json_body_with_limit,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io,
    path::{Path, PathBuf},
    sync::Mutex,
};

/// Store file name under the daemon state directory (see `store_registry`).
pub const TEAM_COLLAB_FILE_NAME: &str = "team_collab.json";
pub const TEAM_STATE_VERSION: u32 = 1;
pub const MAX_STORE_BYTES: usize = 1024 * 1024;
pub const MAX_BODY_BYTES: usize = 4 * 1024;
/// Maximum retained entries (members plus invites of any status).
pub const MAX_ENTRIES: usize = 512;
/// Name and handle bounds (the panel requires at least two name characters).
pub const MIN_NAME_CHARS: usize = 2;
pub const MAX_NAME_CHARS: usize = 80;
pub const MAX_HANDLE_CHARS: usize = 254;
/// Tailscale handles use this prefix; anything else must be an email.
pub const TAILSCALE_HANDLE_PREFIX: &str = "ts:";
pub const DEFAULT_INVITE_TTL_HOURS: i64 = 7 * 24;
pub const MIN_INVITE_TTL_HOURS: i64 = 1;
pub const MAX_INVITE_TTL_HOURS: i64 = 30 * 24;
/// Actor named in host receipts: the bearer-authenticated local daemon.
pub const HOST_ACTOR_ID: &str = "fw-daemon";
/// Honest presence: the daemon never probes teammates.
pub const PRESENCE_UNKNOWN: &str = "unknown";
pub const SYNC_HOST_EFFECTIVE: &str = "host_effective";
pub const LABEL_MEMBER: &str = "Presence not reported";
pub const LABEL_INVITE_PENDING: &str = "Invite pending";
pub const ROSTER_ALLOW: &str = "GET, HEAD";
pub const INVITE_ALLOW: &str = "POST, DELETE";
pub const ROLE_ALLOW: &str = "PUT, PATCH, POST";

/// Approval roles; wire labels match the panel's `TEAM_ROLES`. Lowercase also parses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TeamRole {
    Owner,
    Maintainer,
    Reviewer,
    Viewer,
}

/// `operator` is the brief's name for the panel's `Reviewer` approval tier.
const REVIEWER_NAMES: &[&str] = &["Reviewer", "reviewer", "Operator", "operator"];
const ROLE_NAMES: &[(TeamRole, &[&str])] = &[
    (TeamRole::Owner, &["Owner", "owner"]),
    (TeamRole::Maintainer, &["Maintainer", "maintainer"]),
    (TeamRole::Reviewer, REVIEWER_NAMES),
    (TeamRole::Viewer, &["Viewer", "viewer"]),
];

impl TeamRole {
    pub fn parse(raw: &str) -> Option<Self> {
        ROLE_NAMES
            .iter()
            .find(|(_, names)| names.contains(&raw))
            .map(|(role, _)| *role)
    }
}

/// Persisted entry status; `expired` is derived from `expires_at_ms` at read time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryStatus {
    Member,
    Pending,
    Revoked,
    Expired,
}

/// One roster seat: an invite until accepted, then a member keeping the same id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamEntry {
    pub id: String,
    pub name: String,
    pub handle: String,
    pub role: TeamRole,
    pub created_at_ms: i64,
    pub expires_at_ms: Option<i64>,
    pub status: EntryStatus,
}

impl TeamEntry {
    pub fn status_at(&self, now_ms: i64) -> EntryStatus {
        match (self.status, self.expires_at_ms) {
            (EntryStatus::Pending, Some(expiry)) if now_ms >= expiry => EntryStatus::Expired,
            (status, _) => status,
        }
    }

    fn active(&self, now_ms: i64) -> bool {
        let status = self.status_at(now_ms);
        status == EntryStatus::Member || status == EntryStatus::Pending
    }

    /// The panel's `TeammateRecord` wire shape.
    pub fn teammate(&self) -> Value {
        let member = self.status == EntryStatus::Member;
        let label = [LABEL_INVITE_PENDING, LABEL_MEMBER][usize::from(member)];
        json!({
            "id": self.id, "name": self.name, "handle": self.handle, "role": self.role,
            "presence": PRESENCE_UNKNOWN, "lastSeenLabel": label, "syncStatus": SYNC_HOST_EFFECTIVE,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamState {
    pub version: u32,
    pub entries: Vec<TeamEntry>,
}

/// HTTP status and stable error code for a rejected team operation.
pub type TeamError = (u16, &'static str);
pub type TeamResult<T> = Result<T, TeamError>;
pub const INVALID_NAME: TeamError = (400, "invalid_name");
pub const INVALID_HANDLE: TeamError = (400, "invalid_handle");
pub const INVALID_ROLE: TeamError = (400, "invalid_role");
pub const INVALID_TTL: TeamError = (400, "invalid_ttl");
pub const DUPLICATE_HANDLE: TeamError = (409, "duplicate_handle");
pub const UNKNOWN_MEMBER: TeamError = (404, "unknown_member");
pub const UNKNOWN_INVITE: TeamError = (404, "unknown_invite");
pub const INVITE_NOT_PENDING: TeamError = (409, "invite_not_pending");
pub const LAST_OWNER: TeamError = (409, "last_owner");
pub const TEAM_FULL: TeamError = (409, "team_full");
pub const STORE_UNAVAILABLE: TeamError = (503, "team_store_unavailable");

fn storage_err<E>(_: E) -> TeamError {
    STORE_UNAVAILABLE
}

fn validate_name(raw: &str) -> TeamResult<String> {
    let name = raw.trim();
    let chars = name.chars().count();
    if !(MIN_NAME_CHARS..=MAX_NAME_CHARS).contains(&chars) || name.chars().any(char::is_control) {
        return Err(INVALID_NAME);
    }
    Ok(name.to_string())
}

fn validate_handle(raw: &str) -> TeamResult<String> {
    let handle = raw.trim().to_lowercase();
    let valid_part = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
    };
    let shaped = match handle.strip_prefix(TAILSCALE_HANDLE_PREFIX) {
        Some(rest) => valid_part(rest),
        None => handle.split_once('@').is_some_and(|(u, d)| {
            !d.contains('@')
                && valid_part(u)
                && valid_part(d)
                && d.contains('.')
                && !d.starts_with('.')
                && !d.ends_with('.')
        }),
    };
    if !shaped || handle.chars().count() > MAX_HANDLE_CHARS {
        return Err(INVALID_HANDLE);
    }
    Ok(handle)
}

/// Thread-safe store; every mutation persists before it becomes visible.
#[derive(Debug)]
pub struct TeamCollabStore {
    path: PathBuf,
    state: Mutex<TeamState>,
}

impl TeamCollabStore {
    pub fn load(state_dir: &Path) -> io::Result<Self> {
        let path = state_dir.join(TEAM_COLLAB_FILE_NAME);
        let state = match read(&path, MAX_STORE_BYTES) {
            Ok(bytes) => serde_json::from_slice::<TeamState>(&bytes).map_err(io::Error::other)?,
            Err(err) if err.kind() == io::ErrorKind::NotFound => TeamState {
                version: TEAM_STATE_VERSION,
                entries: Vec::new(),
            },
            Err(err) => return Err(err),
        };
        if state.version != TEAM_STATE_VERSION {
            return Err(io::Error::other("unsupported team_collab version"));
        }
        let state = Mutex::new(state);
        Ok(Self { path, state })
    }

    pub fn snapshot(&self) -> TeamState {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// All entries with their status as of `now` (pending invites past expiry read `expired`).
    pub fn entries(&self, now: DateTime<Utc>) -> Vec<TeamEntry> {
        let mut entries = self.snapshot().entries;
        for entry in &mut entries {
            entry.status = entry.status_at(now.timestamp_millis());
        }
        entries
    }

    /// Members and still-pending invitees, in invite order, as panel teammates.
    pub fn roster(&self, now: DateTime<Utc>) -> Vec<Value> {
        let entries = self.entries(now).into_iter();
        entries
            .filter(|e| e.active(now.timestamp_millis()))
            .map(|e| e.teammate())
            .collect()
    }

    fn mutate<T>(&self, f: impl FnOnce(&mut TeamState) -> TeamResult<T>) -> TeamResult<T> {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let mut next = guard.clone();
        let out = f(&mut next)?;
        let bytes = serde_json::to_vec_pretty(&next).map_err(storage_err)?;
        if let Some(dir) = self.path.parent() {
            ensure_dir_no_reparse(dir).map_err(storage_err)?;
        }
        atomic_private(&self.path, &bytes).map_err(storage_err)?;
        *guard = next;
        Ok(out)
    }

    fn with_entry<T>(
        &self,
        id: &str,
        missing: TeamError,
        f: impl FnOnce(&mut TeamEntry, usize) -> TeamResult<T>,
    ) -> TeamResult<T> {
        self.mutate(|s| {
            let owners = s.entries.iter().filter(|e| e.status == EntryStatus::Member);
            let owners = owners.filter(|e| e.role == TeamRole::Owner).count();
            let entry = s.entries.iter_mut().find(|e| e.id == id).ok_or(missing)?;
            f(entry, owners)
        })
    }

    pub fn invite(
        &self,
        name: &str,
        handle: &str,
        role: &str,
        ttl_hours: Option<i64>,
        now: DateTime<Utc>,
    ) -> TeamResult<TeamEntry> {
        let name = validate_name(name)?;
        let handle = validate_handle(handle)?;
        let role = TeamRole::parse(role).ok_or(INVALID_ROLE)?;
        let ttl = ttl_hours.unwrap_or(DEFAULT_INVITE_TTL_HOURS);
        if !(MIN_INVITE_TTL_HOURS..=MAX_INVITE_TTL_HOURS).contains(&ttl) {
            return Err(INVALID_TTL);
        }
        let id = format!("inv-{}", nonce().map_err(storage_err)?);
        let now_ms = now.timestamp_millis();
        self.mutate(|s| {
            let taken = s
                .entries
                .iter()
                .any(|e| e.active(now_ms) && e.handle == handle);
            if taken {
                return Err(DUPLICATE_HANDLE);
            }
            if s.entries.len() >= MAX_ENTRIES {
                return Err(TEAM_FULL);
            }
            let expires_at_ms = Some((now + Duration::hours(ttl)).timestamp_millis());
            let status = EntryStatus::Pending;
            let entry = TeamEntry {
                id,
                name,
                handle,
                role,
                created_at_ms: now_ms,
                expires_at_ms,
                status,
            };
            s.entries.push(entry.clone());
            Ok(entry)
        })
    }

    pub fn revoke(&self, invite_id: &str, now: DateTime<Utc>) -> TeamResult<TeamEntry> {
        self.transition(invite_id, now, EntryStatus::Revoked)
    }

    /// Turns a pending invite into a roster member that keeps the invite's id.
    pub fn accept(&self, invite_id: &str, now: DateTime<Utc>) -> TeamResult<TeamEntry> {
        self.transition(invite_id, now, EntryStatus::Member)
    }

    fn transition(&self, id: &str, now: DateTime<Utc>, to: EntryStatus) -> TeamResult<TeamEntry> {
        self.with_entry(id, UNKNOWN_INVITE, |entry, _| {
            if entry.status_at(now.timestamp_millis()) != EntryStatus::Pending {
                return Err(INVITE_NOT_PENDING);
            }
            entry.status = to;
            entry.expires_at_ms = entry.expires_at_ms.filter(|_| to != EntryStatus::Member);
            Ok(entry.clone())
        })
    }

    /// Changes a member's (or pending invitee's) role; the last owner cannot be demoted.
    pub fn set_role(&self, id: &str, role: &str, now: DateTime<Utc>) -> TeamResult<TeamRole> {
        let role = TeamRole::parse(role).ok_or(INVALID_ROLE)?;
        self.with_entry(id, UNKNOWN_MEMBER, |entry, owners| {
            if !entry.active(now.timestamp_millis()) {
                return Err(UNKNOWN_MEMBER);
            }
            let demotes_owner =
                entry.status == EntryStatus::Member && entry.role == TeamRole::Owner;
            if demotes_owner && role != TeamRole::Owner && owners == 1 {
                return Err(LAST_OWNER);
            }
            entry.role = role;
            Ok(role)
        })
    }
}

fn receipt(now: DateTime<Utc>) -> serde_json::Value {
    json!({
        "authenticated": true,
        "actorId": HOST_ACTOR_ID,
        "confirmedAtIso": now.to_rfc3339_opts(SecondsFormat::Millis, true),
        "requestId": nonce().unwrap_or_default(),
    })
}

fn guard<'a>(
    head: &Head<'_>,
    allowed: &[&str],
    allow: &'static str,
    store: Option<&'a TeamCollabStore>,
) -> Result<&'a TeamCollabStore, Response> {
    if !allowed.contains(&head.method) {
        return Err(not_allowed(allow));
    }
    if head.query.is_some_and(|q| !q.is_empty()) {
        return Err(error(400, "unknown_query_parameter"));
    }
    store.ok_or_else(|| error(503, "team_collab_unavailable"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InviteBody {
    name: String,
    handle: String,
    role: String,
    ttl_hours: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RoleBody {
    id: Option<String>,
    role: String,
}

fn not_allowed(allow: &'static str) -> Response {
    error_with_allow(405, "method_not_allowed", Some(allow))
}

fn reject((status, code): TeamError) -> Response {
    error(status, code)
}

/// `GET`/`HEAD` `/v1/team/roster`: panel roster (members, then pending invites).
pub(crate) fn respond_team_roster(
    head: &Head<'_>,
    store: Option<&TeamCollabStore>,
    now: DateTime<Utc>,
) -> Response {
    let run = || -> Result<Response, Response> {
        let store = guard(head, &["GET", "HEAD"], ROSTER_ALLOW, store)?;
        let entries = store.entries(now).into_iter();
        let invites: Vec<_> = entries
            .filter(|e| e.status != EntryStatus::Member)
            .collect();
        let roster = store.roster(now);
        let body = json!({ "schema_version": SCHEMA_VERSION, "roster": roster, "invites": invites, "receipt": receipt(now) });
        Ok(json_response(200, &body))
    };
    run().unwrap_or_else(|resp| resp)
}

/// `POST` `/v1/team/invites` creates; `DELETE` `/v1/team/invites/{id}` revokes.
/// Success bodies are the panel's `HostInviteResult`.
pub(crate) fn respond_team_invite(
    head: &Head<'_>,
    invite_id: Option<&str>,
    store: Option<&TeamCollabStore>,
    now: DateTime<Utc>,
) -> Response {
    let run = || -> Result<Response, Response> {
        let store = guard(head, &["POST", "DELETE"], INVITE_ALLOW, store)?;
        let invite = match (head.method, invite_id) {
            ("POST", None) => {
                if !head.body.trim_ascii_start().starts_with(b"{") {
                    return Err(error(400, "invalid_json"));
                }
                let b: InviteBody = parse_json_body_with_limit(head.body, MAX_BODY_BYTES)?;
                store.invite(&b.name, &b.handle, &b.role, b.ttl_hours, now)
            }
            ("DELETE", Some(id)) => store.revoke(id, now),
            _ => return Err(not_allowed(INVITE_ALLOW)),
        }
        .map_err(reject)?;
        let body = json!({
            "schema_version": SCHEMA_VERSION,
            "ok": true,
            "receipt": receipt(now),
            "teammate": invite.teammate(),
            "invite": invite,
        });
        Ok(json_response(200, &body))
    };
    run().unwrap_or_else(|resp| resp)
}

/// `PUT`/`PATCH`/`POST` `/v1/team/members/{id}/role`: the panel's `HostRoleChangeResult`.
pub(crate) fn respond_team_role_update(
    head: &Head<'_>,
    member_id: &str,
    store: Option<&TeamCollabStore>,
    now: DateTime<Utc>,
) -> Response {
    let run = || -> Result<Response, Response> {
        let store = guard(head, &["PUT", "PATCH", "POST"], ROLE_ALLOW, store)?;
        if !head.body.trim_ascii_start().starts_with(b"{") {
            return Err(error(400, "invalid_json"));
        }
        let body: RoleBody = parse_json_body_with_limit(head.body, MAX_BODY_BYTES)?;
        let id = match (member_id, body.id.as_deref()) {
            ("", Some(id)) if !id.is_empty() => id,
            ("", _) | (_, Some(_)) => return Err(error(400, "invalid_member_id")),
            (id, None) => id,
        };
        let role = store.set_role(id, &body.role, now).map_err(reject)?;
        let receipt = receipt(now);
        let body = json!({ "schema_version": SCHEMA_VERSION, "ok": true, "receipt": receipt, "role": role });
        Ok(json_response(200, &body))
    };
    run().unwrap_or_else(|resp| resp)
}

#[cfg(test)]
#[path = "team_collab_tests.rs"]
mod tests;
