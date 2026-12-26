//! Packs that must not be used: a list shipped with the daemon and a local one.
use super::{LOCK, MAX_BODY_BYTES, Pack, provenance, text, valid_id};
use crate::{
    provider_ingest::CustomProviderStore,
    storage::{atomic, ensure_dir_no_reparse, read, regular_exists_no_follow},
};
use fw_http_proto::{Response, error, json_response, parse_json_body_with_limit};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::Path, sync::LazyLock};

const FILE: &str = "pack-removals.json";
const SCHEMA_VERSION: u32 = 1;
const MAX_ENTRIES: usize = 256;
const MAX_REASON_BYTES: usize = 512;
/// Every entry at its limits, with each reason byte escaped as `\u00xx`.
const MAX_FILE_BYTES: usize = MAX_ENTRIES * (MAX_REASON_BYTES * 6 + 1024) + 256;

static BUILT_IN: LazyLock<Vec<Removal>> = LazyLock::new(|| {
    let list: RemovalFile = serde_json::from_str(include_str!("removed.json")).unwrap();
    list.checked().expect("valid built-in removal list")
});

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Match {
    /// The pack ID, or any pack that names the same repository.
    IdOrRepo,
    IdOnly,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Removal {
    /// Pack ID. It also names the entry.
    id: String,
    #[serde(rename = "match")]
    kind: Match,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    repo: Option<String>,
    pub(super) reason: String,
}

impl Removal {
    fn valid(&self) -> bool {
        let repo_ok = match (self.kind, &self.repo) {
            (Match::IdOnly, repo) => repo.is_none(),
            (Match::IdOrRepo, Some(repo)) => provenance::repo_key(repo).is_some(),
            (Match::IdOrRepo, None) => false,
        };
        valid_id(&self.id) && repo_ok && text(&self.reason, MAX_REASON_BYTES)
    }

    fn matches(&self, pack: &Pack) -> bool {
        let key = |repo: Option<&String>| repo.and_then(|r| provenance::repo_key(r));
        self.id == pack.id
            || self.kind == Match::IdOrRepo
                && key(self.repo.as_ref())
                    .is_some_and(|k| key(pack.source.as_ref().map(|s| &s.repo)) == Some(k))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RemovalFile {
    schema_version: u32,
    entries: Vec<Removal>,
}

impl RemovalFile {
    fn checked(self) -> Option<Vec<Removal>> {
        let list = self.entries;
        (self.schema_version == SCHEMA_VERSION
            && list.len() <= MAX_ENTRIES
            && list.iter().enumerate().all(|(i, entry)| {
                entry.valid() && !list[..i].iter().any(|other| other.id == entry.id)
            }))
        .then_some(list)
    }
}

/// Both lists. `local` is `None` when the local file exists but cannot be used.
pub(super) struct Removals {
    built_in: &'static [Removal],
    local: Option<Vec<Removal>>,
}

impl Removals {
    /// Read the local list. The caller holds the pack lock.
    pub(super) fn load(dir: &Path) -> Self {
        let path = dir.join(FILE);
        let local = match regular_exists_no_follow(&path) {
            Ok(false) => Some(vec![]),
            Ok(true) => read(&path, MAX_FILE_BYTES)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<RemovalFile>(&bytes).ok())
                .and_then(RemovalFile::checked),
            Err(_) => None,
        };
        Self {
            built_in: &BUILT_IN,
            local,
        }
    }

    pub(super) fn available(&self) -> bool {
        self.local.is_some()
    }

    pub(super) fn find(&self, pack: &Pack) -> Option<&Removal> {
        self.built_in
            .iter()
            .chain(self.local.iter().flatten())
            .find(|r| r.matches(pack))
    }

    pub(super) fn matches(&self, pack: &Pack) -> bool {
        self.find(pack).is_some()
    }
}

pub(super) fn unavailable() -> Response {
    error(503, "pack_removals_unavailable")
}

/// `GET`/`POST /v1/pack-removals` and `DELETE /v1/pack-removals/{id}`.
pub(crate) fn respond(
    store: Option<&CustomProviderStore>,
    method: &str,
    id: Option<&str>,
    body: &[u8],
) -> Response {
    edit(store, method, id, body).unwrap_or_else(|e| e)
}

fn edit(
    store: Option<&CustomProviderStore>,
    method: &str,
    id: Option<&str>,
    body: &[u8],
) -> Result<Response, Response> {
    let dir = store.ok_or_else(unavailable)?.state_dir();
    let _guard = LOCK.lock().map_err(|_| unavailable())?;
    ensure_dir_no_reparse(dir).map_err(|_| unavailable())?;
    let Removals { built_in, local } = Removals::load(dir);
    let mut entries = local.ok_or_else(unavailable)?;
    let shipped = |id: &str| built_in.iter().any(|r| r.id == id);
    match (method, id) {
        ("GET", None) => {}
        ("POST", None) => {
            let entry: Removal = parse_json_body_with_limit(body, MAX_BODY_BYTES)?;
            if !entry.valid() {
                return Err(error(400, "invalid_removal"));
            }
            if shipped(&entry.id) {
                return Err(error(409, "built_in_entry"));
            }
            if entries.iter().any(|r| r.id == entry.id) {
                return Err(error(409, "removal_exists"));
            }
            if entries.len() >= MAX_ENTRIES {
                return Err(error(409, "removal_limit"));
            }
            entries.push(entry);
        }
        ("DELETE", Some(key)) => {
            if shipped(key) {
                return Err(error(409, "built_in_entry"));
            }
            let before = entries.len();
            entries.retain(|r| r.id != key);
            if entries.len() == before {
                return Err(error(404, "removal_not_found"));
            }
        }
        _ => return Err(error(405, "method_not_allowed")),
    }
    let file = RemovalFile {
        schema_version: SCHEMA_VERSION,
        entries,
    };
    if method != "GET" {
        let bytes = serde_json::to_vec(&file).map_err(|_| unavailable())?;
        atomic(&dir.join(FILE), &bytes, None).map_err(|_| unavailable())?;
    }
    let listed = |entries: &[Removal], built_in: bool| {
        entries
            .iter()
            .map(|r| {
                let mut value = json!(r);
                value["built_in"] = json!(built_in);
                value
            })
            .collect::<Vec<Value>>()
    };
    let mut removals = listed(built_in, true);
    removals.extend(listed(&file.entries, false));
    Ok(json_response(
        200,
        &json!({"removals": removals, "max_local": MAX_ENTRIES}),
    ))
}

#[cfg(test)]
pub(super) fn with_built_in(entries: Value) -> Removals {
    let list: RemovalFile =
        serde_json::from_value(json!({"schema_version": SCHEMA_VERSION, "entries": entries}))
            .unwrap();
    Removals {
        built_in: list.checked().unwrap().leak(),
        local: Some(vec![]),
    }
}
