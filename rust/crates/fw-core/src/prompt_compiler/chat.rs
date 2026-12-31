//! Lossless chat compilation. Callers supply already-budgeted, role-bearing
//! messages. Never render them as a single string or truncate a tool schema.
use super::PromptCompiler;
use serde::Serialize;
use serde_json::Value;

pub struct ChatBands<'a, T> {
    pub system: &'a [T],
    pub tools: Vec<Value>,
    pub project: &'a [T],
    pub session: &'a [T],
    pub turn: &'a [T],
}

pub struct CompiledChat {
    pub messages: Vec<Value>,
    pub tools: Vec<Value>,
    /// Number of leading messages in Bands 0 and 2. Band 1 is a separate API field.
    pub prefix_messages: usize,
}

impl PromptCompiler {
    pub fn compile_chat<T: Serialize>(
        mut input: ChatBands<'_, T>,
    ) -> serde_json::Result<CompiledChat> {
        canonical_tools(&mut input.tools);
        let prefix_messages = input.system.len() + input.project.len();
        let messages = input
            .system
            .iter()
            .chain(input.project)
            .chain(input.session)
            .chain(input.turn)
            .map(serde_json::to_value)
            .collect::<serde_json::Result<_>>()?;
        Ok(CompiledChat {
            messages,
            tools: input.tools,
            prefix_messages,
        })
    }
}

fn name(tool: &Value) -> &str {
    tool["function"]["name"]
        .as_str()
        .or_else(|| tool["name"].as_str())
        .unwrap_or_default()
}

pub(super) fn canonical_tools(tools: &mut [Value]) {
    for tool in tools.iter_mut() {
        tool.sort_all_objects();
    }
    tools.sort_unstable_by(|a, b| {
        name(a)
            .cmp(name(b))
            .then_with(|| a.to_string().cmp(&b.to_string()))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompt_compiler::{
        BandKind, CompilerProfile, PromptCompilerInput, packing::PackItem,
    };
    use serde_json::json;
    use sha2::{Digest, Sha256};

    #[test]
    fn hundred_consecutive_builds_keep_the_exact_first_three_bands() {
        let compiler = PromptCompiler::for_profile(CompilerProfile::Delegate);
        let mut input = PromptCompilerInput {
            system_core: "Identity and static rules".into(),
            tool_schemas: vec![
                json!({"name":"z"}),
                json!({"name":"a","v":2}),
                json!({"name":"a","v":1}),
            ],
            frozen_repo: Some("workspace".into()),
            frozen_rules: "Project rules".into(),
            semi_stable_items: vec![PackItem::new("summary", "session memory", 1.0)],
            user_prompt: "latest turn".into(),
            ..Default::default()
        };
        let mut baseline = None;
        for i in 0..100 {
            input.tool_schemas.reverse();
            input
                .volatile_metadata
                .insert("timestamp".into(), format!("time-{i}"));
            input
                .volatile_metadata
                .insert("meter".into(), format!("usage-{i}"));
            let out = compiler.compile(&input);
            let [system, tools, project, session, turn] = &out.bands;
            assert_eq!(system.text, input.system_core);
            assert_eq!(tools.band, BandKind::Tools);
            assert!(tools.text.find("\"v\":1").unwrap() < tools.text.find("\"v\":2").unwrap());
            assert!(project.text.contains("Project rules"));
            assert!(session.text.contains("session memory"));
            assert!(turn.text.contains(&format!("\"timestamp\":\"time-{i}\"")));
            assert!(turn.text.contains(&format!("\"meter\":\"usage-{i}\"")));
            assert!(out.rendered.ends_with(&turn.text));
            let prefix = [
                system.text.as_str(),
                tools.text.as_str(),
                project.text.as_str(),
            ]
            .join("\n\n");
            assert!(out.rendered.starts_with(&prefix));
            let digest = Sha256::digest(prefix.as_bytes());
            assert_eq!(
                baseline.get_or_insert_with(|| (prefix.clone(), digest)),
                &(prefix, digest)
            );
        }
    }
}
