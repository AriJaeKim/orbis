//! Which paths a generator can rebuild, and the single batch of commands that rebuilds them.
//! Both come from the compiled `tools/conflict_policy.json`.
#![forbid(unsafe_code)]

use crate::backlog::file_scope::{ConflictPolicy, PathClass, literal_glob_matches};
use serde::Serialize;
use std::collections::BTreeSet;

/// One generator to run once over the finished rollup tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegenerationStep {
    pub command: String,
    /// Generated paths this command rebuilds. The rollup tree holds stale text for them.
    pub paths: Vec<String>,
}

/// The generated pattern covering `path` and its command. `None` for hand-written files and
/// for generated files no command rebuilds, whose conflicts stay real.
fn rebuildable(path: &str) -> Option<(&'static str, &'static str)> {
    // Git's -z output is literal. Do not turn a different Unix filename into a
    // generated path by trimming it or translating a literal backslash.
    if path != path.trim() || path.contains('\\') {
        return None;
    }
    let policy = ConflictPolicy::trusted_policy();
    if policy.classify(path) != PathClass::GeneratedArtifact {
        return None;
    }
    let pattern =
        policy.generated_artifacts.iter().find(|pattern| literal_glob_matches(pattern, path))?;
    Some((pattern, policy.regenerators.get(pattern)?))
}

/// Whether a conflict in `path` can be settled by running its generator.
pub(super) fn is_generated(path: &str) -> bool {
    rebuildable(path).is_some()
}

/// Group conflicted generated paths into one pass, each command listed once in policy order.
pub(super) fn regeneration_steps(paths: &BTreeSet<String>) -> Vec<RegenerationStep> {
    let mut steps: Vec<RegenerationStep> = Vec::new();
    for artifact in &ConflictPolicy::trusted_policy().generated_artifacts {
        for path in paths {
            let Some((_, command)) = rebuildable(path).filter(|(pattern, _)| pattern == artifact)
            else {
                continue;
            };
            match steps.iter_mut().find(|step| step.command == command) {
                Some(step) => step.paths.push(path.clone()),
                None => steps.push(RegenerationStep {
                    command: command.to_owned(),
                    paths: vec![path.clone()],
                }),
            }
        }
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_rebuildable_policy_paths_count_as_generated() {
        for path in [
            "docs/ARCHITECTURE_MAP.md",
            "docs/FEATURE_CATALOG.md",
            "docs/openapi.v1.json",
            "web/assets/generated/v1-routes.js",
        ] {
            assert!(is_generated(path), "{path}");
        }
        for path in [
            "docs/README.md",
            "docs/architecture_map.md",
            "docs/feature_catalog.md",
            "Web/assets/generated/client.js",
            "docs/ARCHITECTURE_MAP.md.bak",
            "web/assets/generated2/x.js",
            "rust/Cargo.lock",
            "docs/ARCHITECTURE_MAP.md ",
            "docs\\ARCHITECTURE_MAP.md",
            "\"docs/ARCHITECTURE_MAP.md\"",
            "",
        ] {
            assert!(!is_generated(path), "{path}");
        }
        // Every shipped generated pattern has a command, so none silently stays a conflict.
        for pattern in &ConflictPolicy::trusted_policy().generated_artifacts {
            assert!(is_generated(&pattern.replace("/**", "/sample.ts")), "{pattern}");
        }
    }

    #[test]
    fn architecture_map_and_its_six_outputs_share_one_step() {
        let expected = [
            "docs/ARCHITECTURE_MAP.md",
            "docs/fragments/architecture_map/02-workspace.md",
            "docs/fragments/architecture_map/03-http-api.md",
            "docs/fragments/architecture_map/04-cli-mcp.md",
            "docs/fragments/architecture_map/05-web-ui.md",
            "docs/fragments/architecture_map/06-desktop-mobile.md",
            "docs/fragments/architecture_map/07-rag-storage.md",
        ];
        let mut conflicts = BTreeSet::from(expected.map(str::to_owned));
        for name in [
            "01-topology.md",
            "08-test-suites.md",
            "09-continuous-updates.md",
            "static/03-typed-v1-payloads.md",
            "static/07-rag-notes.md",
            "README.md",
            "02-workspace.md.bak",
        ] {
            let path = format!("docs/fragments/architecture_map/{name}");
            assert!(!is_generated(&path), "{path}");
            conflicts.insert(path);
        }
        let steps = regeneration_steps(&conflicts);
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].command, "python -I -B -X utf8 tools/generate_architecture_map.py");
        assert_eq!(steps[0].paths, expected);
    }

    #[test]
    fn regeneration_runs_each_command_once_in_policy_order() {
        let paths = [
            "web/assets/generated/v1-routes.js",
            "docs/openapi.v1.json",
            "desktop/src/generated/v1-client.ts",
            "docs/ARCHITECTURE_MAP.md",
            "src/not_generated.rs",
        ]
        .map(str::to_owned)
        .into();
        let steps = regeneration_steps(&paths);
        let listed: Vec<Vec<&str>> =
            steps.iter().map(|s| s.paths.iter().map(String::as_str).collect()).collect();
        assert_eq!(
            listed,
            vec![
                vec!["docs/ARCHITECTURE_MAP.md"],
                vec!["docs/openapi.v1.json"],
                vec!["desktop/src/generated/v1-client.ts", "web/assets/generated/v1-routes.js"],
            ]
        );
        assert!(steps[0].command.contains("generate_architecture_map.py"));
        assert!(steps[2].command.contains("generate_v1_clients.py"));
    }
}
