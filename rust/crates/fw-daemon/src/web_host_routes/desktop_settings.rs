//! Authenticated Desktop settings. Never trust IPC validation on direct HTTP requests.
use super::{connectors_routes as connectors, desktop_hooks_routes as hooks, hooks_config, *};
use crate::http::{Head, parse_json_body_with_limit};
use std::collections::HashSet;

const SMALL_BODY: usize = 4 * 1024;
const SETTINGS_BODY: usize = 64 * 1024;
const RULES_BODY: usize = 256 * 1024;
pub(super) const MAX_ID_BYTES: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DesktopRoute<'a> {
    Connectors,
    Test(&'a str),
    Pretool,
    Safety,
    GuardPreview,
    GuardRules,
}

impl<'a> DesktopRoute<'a> {
    pub(crate) fn resolve(path: &'a str) -> Option<Self> {
        Some(match path {
            "/v1/connectors" => Self::Connectors,
            "/v1/hooks/pretool-rules" => Self::Pretool,
            "/v1/hooks/safety" => Self::Safety,
            "/v1/hooks/guard-preview" => Self::GuardPreview,
            "/v1/hooks/guard-rules" => Self::GuardRules,
            _ => {
                let id = path
                    .strip_prefix("/v1/connectors/")?
                    .strip_suffix("/test")?;
                if id.is_empty() || id.contains('/') {
                    return None;
                }
                Self::Test(id)
            }
        })
    }

    pub(crate) fn methods(self) -> &'static str {
        match self {
            Self::Connectors | Self::Pretool => "GET, HEAD, PUT",
            _ => "POST",
        }
    }

    pub(crate) fn body_limit(self) -> usize {
        match self {
            Self::Test(_) | Self::Safety => SMALL_BODY,
            Self::Pretool => RULES_BODY,
            _ => SETTINGS_BODY,
        }
    }

    pub(crate) fn respond(
        self,
        head: &Head<'_>,
        dir: Option<&Path>,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Response {
        if head.query.is_some_and(|q| !q.is_empty()) {
            return error(400, "unknown_query_parameter");
        }
        let write = matches!(head.method, "PUT" | "POST");
        let body = if !write || (matches!(self, Self::Test(_)) && head.body.is_empty()) {
            json!({})
        } else {
            match parse_json_body_with_limit::<Value>(head.body, self.body_limit()) {
                Ok(doc) if doc.is_object() => doc,
                Ok(_) => return bad_request(),
                Err(err) => return err,
            }
        };
        let dir = match (self, dir) {
            (Self::GuardPreview, _) => return hooks::preview(&body).unwrap_or_else(bad_request),
            (_, Some(dir)) => dir,
            (_, None) => return unavailable(),
        };
        if verify_dir_no_reparse(dir).is_err() {
            return unavailable();
        }
        let mut doc = match self {
            Self::Test(id) if body == json!({}) => return connectors::test(dir, id),
            Self::Test(_) => return bad_request(),
            Self::GuardRules => return hooks::save_draft(dir, &body),
            Self::Safety => {
                if !hooks::valid_safety(&body) {
                    return bad_request();
                }
                if save(&dir.join("hooks_safety.json"), &body).is_err() {
                    return unavailable();
                }
                body
            }
            Self::Connectors => {
                if write {
                    if let Err(resp) =
                        connectors::save_with_events(dir, &body, now.timestamp_millis())
                    {
                        return resp;
                    }
                    body
                } else {
                    match connectors::load_with_events(dir) {
                        Ok(doc) => doc,
                        Err(_) => return unavailable(),
                    }
                }
            }
            Self::Pretool => {
                let list = hooks::LIST;
                if write {
                    if !list.valid(&body) {
                        return bad_request();
                    }
                    if save(&dir.join(list.file), &body).is_err() {
                        return unavailable();
                    }
                    body
                } else {
                    match list.load(dir) {
                        Ok(doc) => doc,
                        Err(_) => return unavailable(),
                    }
                }
            }
            Self::GuardPreview => unreachable!(),
        };
        doc["schema_version"] = SCHEMA_VERSION.into();
        if write {
            doc["ok"] = true.into();
        }
        json_response(200, &doc)
    }
}

pub(super) fn bad_request() -> Response {
    error(400, "invalid_request")
}
pub(super) fn unavailable() -> Response {
    error(503, "settings_unavailable")
}

pub(super) fn text(value: &Value, max: usize, required: bool) -> bool {
    value.as_str().is_some_and(|s| {
        s.chars().count() <= max
            && !s.chars().any(char::is_control)
            && (!required || !s.trim().is_empty())
    })
}

pub(super) fn save_locked(path: &Path, doc: &Value) -> io::Result<()> {
    regular_exists_no_follow(path)?;
    crate::storage::atomic_private(path, &serde_json::to_vec(doc)?)
}

pub(super) fn save(path: &Path, doc: &Value) -> io::Result<()> {
    let _lock = hooks_config::lock_for_edit(path)?;
    save_locked(path, doc)
}

pub(super) struct SettingsList {
    pub file: &'static str,
    pub key: &'static str,
    pub max_count: usize,
    pub route: DesktopRoute<'static>,
    pub validate: fn(&Value) -> bool,
}

impl SettingsList {
    fn valid(&self, doc: &Value) -> bool {
        let Some(items) = doc[self.key].as_array() else {
            return false;
        };
        let mut ids = HashSet::new();
        doc.as_object().is_some_and(|o| o.len() == 1)
            && items.len() <= self.max_count
            && items.iter().all(|item| {
                (self.validate)(item) && item["id"].as_str().is_some_and(|id| ids.insert(id))
            })
    }

    pub(super) fn load(&self, dir: &Path) -> io::Result<Value> {
        let limits = Limits {
            max_bytes: self.route.body_limit(),
            ..Limits::default()
        };
        let doc = hooks_config::read_object(&dir.join(self.file), limits)?
            .unwrap_or_else(|| json!({(self.key): []}));
        if !self.valid(&doc) {
            return Err(invalid("invalid settings"));
        }
        Ok(doc)
    }
}
