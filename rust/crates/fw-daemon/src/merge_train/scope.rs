//! Optional per-slice file_scope on plan candidates and build ordered_slices.
//! Keep the shared TrainSlice contract intact. A scoped batch must declare every
//! reservation, and the plan carries those reservations into the build request.
#![forbid(unsafe_code)]

use super::MAX_TRAIN_SLICES;
use crate::backlog::file_scope::{ConflictPolicy, PathClass, normalize};
use fw_http_proto::{Response, SCHEMA_VERSION, error, json_response, sanitize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct FileScopes(BTreeMap<u64, Vec<String>>);

struct Reservation<'a> {
    path: &'a str,
    prefix: Vec<String>,
    class: PathClass,
}

impl<'a> Reservation<'a> {
    fn blocking(path: &'a str) -> Option<Self> {
        let class = ConflictPolicy::trusted_policy().classify(path);
        if class == PathClass::GeneratedArtifact {
            return None;
        }
        // As in backlog admission, a wildcard reserves the whole subtree up
        // to its first wildcard component. "." reserves the repository.
        let prefix = path
            .split('/')
            .take_while(|part| !part.contains(['*', '?', '[', '{']))
            .filter(|part| *part != ".")
            .map(str::to_lowercase)
            .collect();
        Some(Self {
            path,
            prefix,
            class,
        })
    }
}

impl FileScopes {
    /// Strip only the optional field before strict deserialization of the original body.
    pub(super) fn take(slices: Option<&mut Value>) -> Result<Self, Response> {
        let Some(items) = slices.and_then(Value::as_array_mut) else {
            return Ok(Self::default());
        };
        if !items.iter().any(|item| item.get("file_scope").is_some()) {
            return Ok(Self::default());
        }
        let invalid = || error(400, "invalid_file_scope");
        if items.len() > MAX_TRAIN_SLICES {
            return Err(invalid());
        }
        let mut scopes = BTreeMap::new();
        for item in items {
            let pr = item["pr_number"].as_u64().ok_or_else(invalid)?;
            let raw = item
                .as_object_mut()
                .and_then(|o| o.remove("file_scope"))
                .ok_or_else(invalid)?;
            let paths: Vec<String> = serde_json::from_value(raw).map_err(|_| invalid())?;
            let paths = normalize(&paths).map_err(|_| invalid())?;
            if paths.is_empty() || scopes.insert(pr, paths).is_some() {
                return Err(invalid());
            }
        }
        Ok(Self(scopes))
    }

    pub(super) fn check(&self) -> Result<(), Response> {
        let mut prior: Vec<(u64, Vec<Reservation<'_>>)> = Vec::new();
        for (&pr_b, paths) in &self.0 {
            let current: Vec<_> = paths
                .iter()
                .filter_map(|path| Reservation::blocking(path))
                .collect();
            for &(pr_a, ref earlier) in &prior {
                let mut conflicts = BTreeMap::new();
                for a in earlier {
                    for b in &current {
                        let (short, long) = if a.prefix.len() <= b.prefix.len() {
                            (a, b)
                        } else {
                            (b, a)
                        };
                        if long.prefix.starts_with(&short.prefix) {
                            conflicts.insert(long.path, long.class);
                        }
                    }
                }
                if !conflicts.is_empty() {
                    let details: Vec<_> = conflicts
                        .iter()
                        .map(|(path, class)| json!({"path":path, "class":class}))
                        .collect();
                    return Err(json_response(
                        409,
                        &sanitize(&json!({
                            "schema_version": SCHEMA_VERSION, "error": {"code":"file_scope_conflict"},
                            "pr_a": pr_a, "pr_b": pr_b, "conflict_source": "file_scope",
                            "conflicting_paths": conflicts.keys().collect::<Vec<_>>(), "conflicts": details,
                        })),
                    ));
                }
            }
            prior.push((pr_b, current));
        }
        Ok(())
    }

    pub(super) fn attach(&self, report: &mut Value) {
        if let Some(ordered) = report
            .pointer_mut("/plan/ordered_slices")
            .and_then(Value::as_array_mut)
        {
            for slice in ordered {
                if let Some(paths) = slice["pr_number"].as_u64().and_then(|pr| self.0.get(&pr)) {
                    slice["file_scope"] = json!(paths);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_ownership_is_per_domain_and_the_compiled_view_is_shared() {
        let first = "docs/catalog/domains/platform-clients-ui.json";
        let other = "docs/catalog/domains/platform-workspace-delivery.json";
        let compiled = "docs/FEATURE_CATALOG.md";
        let batch = |second: &str| {
            FileScopes(BTreeMap::from([
                (1, vec![first.into(), compiled.into()]),
                (2, vec![second.into(), compiled.into()]),
            ]))
        };
        assert!(batch(other).check().is_ok());
        let blocked = batch(first).check().unwrap_err();
        let body: Value = serde_json::from_slice(&blocked.body).unwrap();
        assert_eq!(blocked.status, 409);
        assert_eq!(
            body["conflicts"],
            json!([{"path":first,"class":"implicit_hub_lock"}])
        );
    }
}
