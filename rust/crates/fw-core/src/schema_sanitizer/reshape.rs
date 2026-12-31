//! Keeps local `$ref`s and declared keys intact while nullable collapse and the root
//! keyword strip reshape a sanitized schema.

#![forbid(unsafe_code)]

use super::json_pointer::{decode_local_ref, local_ref_target, resolve_local_schema_ref};
use super::nullable::extend_unique;
use super::walk::walk_schemas_mut;
use super::{MAX_SCHEMA_DEPTH, MAX_SCHEMA_VISITS};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

/// Maximum `$ref` targets copied to `$defs` per schema; refs beyond it are dropped.
pub(super) const MAX_HOISTED_REF_TARGETS: usize = 256;
const HOISTED_PREFIX: &str = "fw_ref_";
/// Path segments whose contents collapse or the root strip can move or delete.
const FRAGILE_ANYWHERE: [&str; 3] = ["anyOf", "oneOf", "allOf"];
const FRAGILE_AT_ROOT: [&str; 2] = ["not", "enum"];

#[derive(Default)]
struct Hoist {
    names: HashMap<String, String>,
    pending: Vec<(String, Value)>,
    next: usize,
}

impl Hoist {
    /// Point every fragile `$ref` under `schema` at a stable `$defs` copy of its target.
    fn rewrite(&mut self, schema: &mut Value, source: &Value) {
        walk_schemas_mut(schema, 0, &mut |node, _| {
            let Some(pointer) = node
                .get("$ref")
                .and_then(Value::as_str)
                .and_then(decode_local_ref)
                .filter(|pointer| is_fragile(pointer))
            else {
                return;
            };
            let probe = json!({ "$ref": node.get("$ref") });
            let Some(target) = local_ref_target(&probe, source) else {
                return;
            };
            match self.name_for(pointer, target, source) {
                Some(name) => {
                    node.insert("$ref".to_owned(), Value::String(format!("#/$defs/{name}")));
                }
                None => {
                    node.remove("$ref");
                }
            }
        });
    }

    fn name_for(&mut self, pointer: String, target: &Value, source: &Value) -> Option<String> {
        if let Some(name) = self.names.get(&pointer) {
            return Some(name.clone());
        }
        if self.names.len() >= MAX_HOISTED_REF_TARGETS {
            return None;
        }
        let taken = source.get("$defs").and_then(Value::as_object);
        let name = loop {
            let candidate = format!("{HOISTED_PREFIX}{}", self.next);
            self.next += 1;
            if !taken.is_some_and(|defs| defs.contains_key(&candidate)) {
                break candidate;
            }
        };
        self.names.insert(pointer, name.clone());
        self.pending.push((name.clone(), target.clone()));
        Some(name)
    }
}

fn is_fragile(pointer: &str) -> bool {
    let mut tokens = pointer.split('/').skip(1);
    tokens
        .clone()
        .next()
        .is_some_and(|first| FRAGILE_AT_ROOT.contains(&first))
        || tokens.any(|token| FRAGILE_ANYWHERE.contains(&token))
}

pub(super) fn hoist_fragile_refs(top: &mut Map<String, Value>) {
    let source = Value::Object(top.clone());
    let mut hoist = Hoist::default();
    let mut out = source.clone();
    hoist.rewrite(&mut out, &source);
    let mut copies = Map::new();
    while let Some((name, mut copy)) = hoist.pending.pop() {
        hoist.rewrite(&mut copy, &source);
        copies.insert(name, copy);
    }
    if let Value::Object(map) = out {
        *top = map;
    }
    if copies.is_empty() {
        return;
    }
    let defs = top
        .entry("$defs".to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    if let Value::Object(defs) = defs {
        defs.extend(copies);
    }
}

/// Copy `properties` and `required` from root `allOf` clauses to the root before the
/// combinator is stripped; every clause applies, so both stay true.
pub(super) fn merge_root_all_of(top: &mut Map<String, Value>) {
    let Some(clauses) = top.get("allOf").and_then(Value::as_array).cloned() else {
        return;
    };
    let source = Value::Object(top.clone());
    let mut properties = Map::new();
    let mut required = Vec::new();
    let mut seen_refs = HashSet::new();
    let mut budget = MAX_SCHEMA_VISITS;
    let mut pending: Vec<(Value, usize)> = clauses.into_iter().rev().map(|c| (c, 0)).collect();
    while let Some((clause, depth)) = pending.pop() {
        if budget == 0 || depth >= MAX_SCHEMA_DEPTH {
            continue;
        }
        budget -= 1;
        if let Some(reference) = clause.get("$ref").and_then(Value::as_str)
            && !seen_refs.insert(reference.to_owned())
        {
            continue;
        }
        let Value::Object(mut clause) = resolve_local_schema_ref(&clause, &source) else {
            continue;
        };
        if let Some(Value::Object(declared)) = clause.remove("properties") {
            for (name, sub) in declared {
                properties.entry(name).or_insert(sub);
            }
        }
        if let Some(Value::Array(names)) = clause.remove("required") {
            extend_unique(&mut required, names);
        }
        if let Some(Value::Array(nested)) = clause.remove("allOf") {
            pending.extend(nested.into_iter().rev().map(|c| (c, depth + 1)));
        }
    }
    if let Some(Value::Object(into)) = top.get_mut("properties") {
        for (name, sub) in properties {
            into.entry(name).or_insert(sub);
        }
    }
    if let Some(Value::Array(into)) = top.get_mut("required") {
        extend_unique(into, required);
    }
}
