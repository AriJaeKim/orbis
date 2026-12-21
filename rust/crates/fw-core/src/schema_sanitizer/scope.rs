//! Schema-guided unrenaming: what the schema says about each instance node, merged across
//! `$ref` (with its siblings), combinators, conditionals and dependent schemas.
//!
//! `patternProperties` apply to undeclared keys that match; `dependentSchemas` apply when
//! their trigger key is present. `if`/`then`/`else` are not evaluated: all three count,
//! so a key named only in an untaken arm is still restored or coerced.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT), `tools/schema_sanitizer.py`.
//! Copyright (c) 2025 Nous Research. See NOTICE.

#![forbid(unsafe_code)]

use super::json_pointer::local_ref_target;
use super::key_rename::{KeyPlan, KeyRenameMap};
use super::{MAX_SCHEMA_DEPTH, MAX_SCHEMA_VISITS};
use regex::{Regex, RegexBuilder};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;

/// Compiled size cap for one `patternProperties` regex; a larger pattern matches nothing.
const MAX_PATTERN_REGEX_BYTES: usize = 256 * 1024;

/// Identity of a schema node for memoization and cycle detection.
pub(crate) fn schema_id(schema: &Value) -> usize {
    std::ptr::from_ref(schema) as usize
}

/// Everything the schemas that apply to one instance node say about its children.
#[derive(Default)]
pub(crate) struct SchemaScope<'a> {
    names: BTreeSet<&'a str>,
    properties: BTreeMap<&'a str, Vec<&'a Value>>,
    dynamic: Vec<&'a Value>,
    patterns: Vec<(&'a str, &'a Value)>,
    /// `(trigger key, schema)` pairs that apply only to instances carrying the trigger.
    dependents: Vec<(&'a str, &'a Value)>,
    items: Vec<&'a Value>,
    prefix: Vec<Vec<&'a Value>>,
    ref_targets: Vec<usize>,
}

impl<'a> SchemaScope<'a> {
    /// Schemas declared for the property `name`.
    pub(crate) fn property(&self, name: &str) -> &[&'a Value] {
        self.properties.get(name).map_or(&[], Vec::as_slice)
    }

    /// Schemas for the array element at `index`.
    pub(crate) fn element(&self, index: usize) -> &[&'a Value] {
        self.prefix.get(index).unwrap_or(&self.items)
    }

    fn add_positional(&mut self, schemas: &'a [Value]) {
        if self.prefix.len() < schemas.len() {
            self.prefix.resize_with(schemas.len(), Vec::new);
        }
        for (slot, schema) in self.prefix.iter_mut().zip(schemas) {
            slot.push(schema);
        }
    }
}

/// Per-call state: one alias plan and one [`MAX_SCHEMA_VISITS`] budget for every schema
/// node inspected, however many argument objects and array elements share it.
pub(crate) struct ScopeCache<'a> {
    root: &'a Value,
    plan: KeyPlan,
    visits: usize,
    scopes: HashMap<Vec<usize>, Rc<SchemaScope<'a>>>,
    regexes: HashMap<&'a str, Option<Regex>>,
}

impl<'a> ScopeCache<'a> {
    pub(crate) fn new(root: &'a Value) -> Self {
        Self {
            root,
            plan: KeyPlan::from_document(root),
            visits: 0,
            scopes: HashMap::new(),
            regexes: HashMap::new(),
        }
    }

    pub(crate) fn root(&self) -> &'a Value {
        self.root
    }

    /// Spend one unit of the visit budget; `false` once it is exhausted.
    pub(crate) fn charge(&mut self) -> bool {
        if self.visits >= MAX_SCHEMA_VISITS {
            return false;
        }
        self.visits += 1;
        true
    }

    /// `true` once a schema walk may have been cut short.
    pub(crate) fn exhausted(&self) -> bool {
        self.visits >= MAX_SCHEMA_VISITS
    }

    pub(crate) fn scope(&mut self, schemas: &[&'a Value]) -> Rc<SchemaScope<'a>> {
        let key: Vec<usize> = schemas.iter().map(|schema| schema_id(schema)).collect();
        if let Some(scope) = self.scopes.get(&key) {
            return Rc::clone(scope);
        }
        let mut scope = SchemaScope::default();
        let mut seen_refs = HashSet::new();
        for schema in schemas {
            self.collect(schema, 0, &mut seen_refs, &mut scope);
        }
        let scope = Rc::new(scope);
        self.scopes.insert(key, Rc::clone(&scope));
        scope
    }

    /// [`Self::scope`] plus the dependent schemas that `instance` triggers.
    pub(crate) fn scope_for(
        &mut self,
        schemas: &[&'a Value],
        instance: &Map<String, Value>,
    ) -> Rc<SchemaScope<'a>> {
        let mut active = schemas.to_vec();
        let mut scope = self.scope(&active);
        // A triggered schema can declare further triggers.
        for _ in 0..MAX_SCHEMA_DEPTH {
            let before = active.len();
            for &(trigger, schema) in &scope.dependents {
                let present = instance.contains_key(trigger)
                    || instance.contains_key(self.plan.alias(trigger));
                if present && !active.iter().any(|known| std::ptr::eq(*known, schema)) {
                    active.push(schema);
                }
            }
            if active.len() == before {
                break;
            }
            scope = self.scope(&active);
        }
        scope
    }

    fn pattern_matches(&mut self, pattern: &'a str, key: &str) -> bool {
        if !self.regexes.contains_key(pattern) {
            let compiled = if self.charge() {
                RegexBuilder::new(pattern)
                    .size_limit(MAX_PATTERN_REGEX_BYTES)
                    .build()
                    .ok()
            } else {
                None
            };
            self.regexes.insert(pattern, compiled);
        }
        self.regexes
            .get(pattern)
            .and_then(Option::as_ref)
            .is_some_and(|regex| regex.is_match(key))
    }

    fn collect(
        &mut self,
        schema: &'a Value,
        depth: usize,
        seen_refs: &mut HashSet<usize>,
        out: &mut SchemaScope<'a>,
    ) {
        let Some(obj) = schema.as_object() else {
            return;
        };
        if depth >= MAX_SCHEMA_DEPTH || !self.charge() {
            return;
        }
        if let Some(target) = local_ref_target(schema, self.root)
            && seen_refs.insert(schema_id(target))
        {
            out.ref_targets.push(schema_id(target));
            self.collect(target, depth + 1, seen_refs, out);
        }
        for (key, value) in obj {
            match (key.as_str(), value) {
                ("properties", Value::Object(entries)) => {
                    for (name, sub) in entries {
                        out.names.insert(name);
                        out.properties.entry(name).or_default().push(sub);
                    }
                }
                ("required", Value::Array(list)) => {
                    out.names.extend(list.iter().filter_map(Value::as_str));
                }
                (
                    "dependentRequired" | "dependentSchemas" | "dependencies",
                    Value::Object(entries),
                ) => {
                    for (name, entry) in entries {
                        out.names.insert(name);
                        if let Value::Array(list) = entry {
                            out.names.extend(list.iter().filter_map(Value::as_str));
                        } else {
                            out.dependents.push((name, entry));
                        }
                    }
                }
                ("patternProperties", Value::Object(entries)) => {
                    out.patterns
                        .extend(entries.iter().map(|(pattern, sub)| (pattern.as_str(), sub)));
                }
                ("additionalProperties" | "unevaluatedProperties", Value::Object(_)) => {
                    out.dynamic.push(value);
                }
                ("allOf" | "anyOf" | "oneOf", Value::Array(branches)) => {
                    for branch in branches {
                        self.collect(branch, depth + 1, seen_refs, out);
                    }
                }
                ("if" | "then" | "else", _) => self.collect(value, depth + 1, seen_refs, out),
                ("items" | "prefixItems", Value::Array(schemas)) => out.add_positional(schemas),
                ("items" | "additionalItems" | "unevaluatedItems", Value::Object(_)) => {
                    out.items.push(value);
                }
                _ => {}
            }
        }
    }

    pub(crate) fn unrename(
        &mut self,
        schemas: &[&'a Value],
        value: &Value,
        depth: usize,
    ) -> Value {
        if depth >= MAX_SCHEMA_DEPTH || self.plan.is_empty() {
            return value.clone();
        }
        match value {
            Value::Object(map) => Value::Object(self.unrename_object(schemas, map, depth)),
            Value::Array(items) => {
                let scope = self.scope(schemas);
                Value::Array(
                    items
                        .iter()
                        .enumerate()
                        .map(|(index, item)| {
                            self.unrename(scope.element(index), item, depth + 1)
                        })
                        .collect(),
                )
            }
            _ => value.clone(),
        }
    }

    pub(crate) fn unrename_object(
        &mut self,
        schemas: &[&'a Value],
        args: &Map<String, Value>,
        depth: usize,
    ) -> Map<String, Value> {
        if depth >= MAX_SCHEMA_DEPTH || self.plan.is_empty() {
            return args.clone();
        }
        let scope = self.scope_for(schemas, args);
        let mut out = Map::with_capacity(args.len());
        for (key, value) in args {
            let original = self
                .plan
                .original(key)
                .filter(|original| scope.names.contains(original));
            let name = match original {
                // Never let a sanitized alias clobber an explicit literal original key.
                Some(original) if args.contains_key(original) => continue,
                Some(original) => original.to_owned(),
                None => key.clone(),
            };
            let mapped = match scope.properties.get(name.as_str()) {
                Some(declared) => self.unrename(declared, value, depth + 1),
                None => {
                    let mut nested: Vec<&'a Value> = scope
                        .patterns
                        .iter()
                        .filter(|(pattern, _)| self.pattern_matches(pattern, &name))
                        .map(|(_, sub)| *sub)
                        .collect();
                    nested.extend_from_slice(&scope.dynamic);
                    self.unrename(&nested, value, depth + 1)
                }
            };
            out.insert(name, mapped);
        }
        out
    }

}

/// The root-scope renames of `schema` together with everything needed to restore nested ones.
pub(super) fn build_key_rename_map(schema: &Value) -> KeyRenameMap {
    let mut cache = ScopeCache::new(schema);
    let scope = cache.scope(&[schema]);
    let root_renames = scope
        .names
        .iter()
        .filter_map(|name| {
            let alias = cache.plan.alias(name);
            (alias != *name).then(|| (alias.to_owned(), (*name).to_owned()))
        })
        .collect();
    KeyRenameMap::new(root_renames, cache.plan.len(), schema.clone())
}

/// Map sanitized keys in model-emitted tool arguments back to original schema wire names.
/// `original_params_schema` is the unsanitized schema; local `$ref`s are followed safely.
pub fn unrename_tool_args(original_params_schema: &Value, args: &Value) -> Value {
    ScopeCache::new(original_params_schema).unrename(&[original_params_schema], args, 0)
}

/// Map-typed wrapper around [`unrename_tool_args`] for MCP/JSON-RPC object arguments.
pub fn unrename_tool_args_map(
    original_params_schema: &Value,
    args: &Map<String, Value>,
) -> Map<String, Value> {
    ScopeCache::new(original_params_schema).unrename_object(&[original_params_schema], args, 0)
}
