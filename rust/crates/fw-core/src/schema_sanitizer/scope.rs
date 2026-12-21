//! Schema-guided unrenaming: what the schema says about each instance node, merged across
//! `$ref` (with its siblings), combinators, conditionals and dependent schemas.
//!
//! Portions derived from `NousResearch/hermes-agent` (MIT), `tools/schema_sanitizer.py`.
//! Copyright (c) 2025 Nous Research. See NOTICE.

#![forbid(unsafe_code)]

use super::json_pointer::local_ref_target;
use super::key_rename::{KeyPlan, KeyRenameMap};
use super::{MAX_SCHEMA_DEPTH, MAX_SCHEMA_VISITS};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;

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
}

impl<'a> ScopeCache<'a> {
    pub(crate) fn new(root: &'a Value) -> Self {
        Self {
            root,
            plan: KeyPlan::from_document(root),
            visits: 0,
            scopes: HashMap::new(),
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
                            self.collect(entry, depth + 1, seen_refs, out);
                        }
                    }
                }
                ("patternProperties", Value::Object(entries)) => {
                    out.dynamic.extend(entries.values());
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
        let scope = self.scope(schemas);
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
            let nested = match scope.properties.get(name.as_str()) {
                Some(declared) => declared.as_slice(),
                None => scope.dynamic.as_slice(),
            };
            let mapped = self.unrename(nested, value, depth + 1);
            out.insert(name, mapped);
        }
        out
    }

    fn rename_map(
        &mut self,
        schemas: &[&'a Value],
        depth: usize,
        active_refs: &mut HashSet<usize>,
    ) -> KeyRenameMap {
        let mut map = KeyRenameMap::default();
        if depth >= MAX_SCHEMA_DEPTH || schemas.is_empty() || !self.charge() {
            return map;
        }
        let scope = self.scope(schemas);
        // A recursive `$ref` is mapped once; stateless unrenaming follows it further.
        if scope.ref_targets.iter().any(|id| active_refs.contains(id)) {
            return map;
        }
        active_refs.extend(scope.ref_targets.iter().copied());
        for name in &scope.names {
            let alias = self.plan.alias(name);
            if alias != *name {
                map.sanitized_to_original
                    .insert(alias.to_owned(), (*name).to_owned());
            }
        }
        for (name, declared) in &scope.properties {
            map.declared.insert((*name).to_owned());
            let child = self.rename_map(declared, depth + 1, active_refs);
            if !child.is_empty() {
                map.children.insert((*name).to_owned(), child);
            }
        }
        let dynamic = self.rename_map(&scope.dynamic, depth + 1, active_refs);
        if !dynamic.is_empty() {
            map.additional_properties = Some(Box::new(dynamic));
        }
        let items = self.rename_map(&scope.items, depth + 1, active_refs);
        if !items.is_empty() {
            map.items = Some(Box::new(items));
        }
        for schemas in &scope.prefix {
            let positional = self.rename_map(schemas, depth + 1, active_refs);
            map.prefix_items.push(positional);
        }
        for id in &scope.ref_targets {
            active_refs.remove(id);
        }
        map
    }
}

pub(super) fn build_key_rename_map(schema: &Value) -> KeyRenameMap {
    ScopeCache::new(schema).rename_map(&[schema], 0, &mut HashSet::new())
}

/// Map sanitized keys in model-emitted tool arguments back to original schema wire names.
/// `original_params_schema` is the unsanitized schema; local `$ref`s are followed safely.
pub fn unrename_tool_args(original_params_schema: &Value, args: &Value) -> Value {
    ScopeCache::new(original_params_schema).unrename(&[original_params_schema], args, 0)
}

/// Same as [`unrename_tool_args`] when `sub_schema` is nested inside `root_schema`
/// (so local `#/...` `$ref`s resolve against `root_schema`).
pub fn unrename_tool_args_with_root(
    sub_schema: &Value,
    root_schema: &Value,
    args: &Value,
) -> Value {
    ScopeCache::new(root_schema).unrename(&[sub_schema], args, 0)
}

/// Map-typed wrapper around [`unrename_tool_args`] for MCP/JSON-RPC object arguments.
pub fn unrename_tool_args_map(
    original_params_schema: &Value,
    args: &Map<String, Value>,
) -> Map<String, Value> {
    ScopeCache::new(original_params_schema).unrename_object(&[original_params_schema], args, 0)
}
