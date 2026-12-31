//! Compare the reviewed state with this computer. Nothing here writes.

use super::{
    Context, desired,
    facts::{self, Facts, digest},
    policy::{self, Policy, PolicyProject, PolicySender, Stored},
    repo,
};
use crate::toggles::FleetCapability;
use fw_contract::onboarding::{
    ONBOARDING_SCHEMA_VERSION, OnboardingChange, OnboardingChangeAction as Action,
    OnboardingDesired, OnboardingNotice, OnboardingPlan, OnboardingProjectAction as ProjectAction,
    OnboardingResolvedProject, OnboardingState,
};
use fw_http_proto::Response;
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// A plan plus what `apply` needs to carry it out.
pub(super) struct Reviewed {
    pub plan: OnboardingPlan,
    pub stored: Stored,
    pub projects: Vec<PolicyProject>,
    pub senders: Vec<PolicySender>,
    pub tags: Merge,
    pub shared: Merge,
}

/// Values onboarding adds to, or takes back out of, a list the owner also edits.
#[derive(Default)]
pub(super) struct Merge {
    pub add: Vec<String>,
    pub remove: Vec<String>,
    /// What onboarding owns afterwards.
    pub managed: Vec<String>,
}

impl Merge {
    fn new(wanted: BTreeSet<String>, current: &[String], managed: &[String]) -> Self {
        let add: Vec<_> = wanted.iter().filter(|v| !current.contains(v)).cloned().collect();
        Self {
            remove: managed
                .iter()
                .filter(|v| !wanted.contains(*v) && current.contains(v))
                .cloned()
                .collect(),
            managed: wanted
                .into_iter()
                .filter(|v| managed.contains(v) || add.contains(v))
                .collect(),
            add,
        }
    }
}

#[derive(Default)]
struct Notes {
    confirmations: Vec<OnboardingNotice>,
    blockers: Vec<OnboardingNotice>,
    changes: Vec<OnboardingChange>,
}

fn notice(code: &str, subject: Option<&str>) -> OnboardingNotice {
    OnboardingNotice { code: code.into(), subject: subject.map(str::to_owned) }
}

impl Notes {
    fn confirm(&mut self, code: &str, subject: &str) {
        self.confirmations.push(notice(code, Some(subject)));
    }
    fn block(&mut self, code: &str, subject: &str) {
        self.blockers.push(notice(code, Some(subject)));
    }
    fn change(&mut self, section: &str, action: Action, value: impl Into<String>) {
        self.changes.push(OnboardingChange { section: section.into(), action, value: value.into() });
    }
    /// Record what separates two sets.
    fn diff(&mut self, section: &str, before: &BTreeSet<String>, after: &BTreeSet<String>) {
        for value in after.difference(before) {
            self.change(section, Action::Add, value);
        }
        for value in before.difference(after) {
            self.change(section, Action::Remove, value);
        }
    }
}

fn runner_keys(runners: &[fw_contract::onboarding::OnboardingRunner]) -> BTreeSet<String> {
    runners
        .iter()
        .flat_map(|r| {
            let models = r.models.iter().map(move |m| format!("{}/{m}", r.provider));
            models.chain(r.models.is_empty().then(|| r.provider.clone()))
        })
        .collect()
}

fn incoming_keys(incoming: &fw_contract::onboarding::OnboardingIncoming) -> BTreeSet<String> {
    if !incoming.allow {
        return BTreeSet::new();
    }
    let roots = incoming.roots.iter().map(|r| format!("root:{r}"));
    let providers = incoming.providers.iter().map(|p| format!("provider:{p}"));
    roots
        .chain(providers)
        .chain(["allow".to_owned()])
        .chain(incoming.portable.then(|| "portable".to_owned()))
        .chain(incoming.schedules.then(|| "schedules".to_owned()))
        .collect()
}

pub(super) fn build(
    ctx: &Context<'_>,
    desired: &OnboardingDesired,
) -> Result<Reviewed, Response> {
    let facts = Facts::read(ctx)?;
    let revision = facts.revision(ctx)?;
    let empty = Policy::new();
    let previous = facts.stored.policy().unwrap_or(&empty);
    let mut notes = Notes::default();
    let allow = desired.incoming.allow;

    if facts.stored.policy().is_none() || previous.role != desired.role {
        let role = serde_json::to_value(desired.role).unwrap_or_default();
        notes.change("role", Action::Set, role.as_str().unwrap_or_default());
    }
    notes.diff("runner", &runner_keys(&previous.runners), &runner_keys(&desired.runners));
    let (resolved, projects) = resolve_projects(ctx, &facts, previous, desired, &mut notes);
    let senders = senders(ctx, &facts, previous, desired, &mut notes);
    runners(ctx, previous, desired, &mut notes);

    let wanted_tags = desired
        .incoming
        .providers
        .iter()
        .filter(|_| allow)
        .map(|p| format!("provider:{p}"))
        .collect();
    let tags = Merge::new(wanted_tags, &facts.tags, &previous.managed_tags);
    let wanted_projects = resolved
        .iter()
        .filter(|p| allow && desired.incoming.roots.contains(&p.root))
        .map(|p| p.id.clone())
        .collect();
    let shared = Merge::new(
        wanted_projects,
        &facts.sharing.shared_project_ids,
        &previous.managed_shared,
    );
    for (section, merge) in [("capability", &tags), ("shared_project", &shared)] {
        for value in &merge.add {
            notes.change(section, Action::Add, value);
        }
        for value in &merge.remove {
            notes.change(section, Action::Remove, value);
        }
    }
    let explicit = facts.tags.iter().any(|tag| tag.starts_with("provider:"));
    if !tags.add.is_empty() && !explicit {
        // The first provider tag also limits what this computer runs for itself.
        notes.confirmations.push(notice("implicit_local_narrowed", None));
    }
    notes.diff("incoming", &incoming_keys(&previous.incoming), &incoming_keys(&desired.incoming));

    let state = facts.stored.state();
    let unchanged = state == OnboardingState::Active
        && notes.changes.is_empty()
        && previous.projects == projects
        && previous.senders == senders
        && previous.incoming == desired.incoming;
    let audience: Vec<String> = senders
        .iter()
        .chain(&previous.senders)
        .map(|s| s.node_id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if unchanged {
        notes.confirmations.clear();
    } else {
        global_confirmations(state, &facts, desired, &mut notes);
    }
    notes.confirmations.sort_by(|a, b| (&a.code, &a.subject).cmp(&(&b.code, &b.subject)));
    let plan_hash = digest(&json!({
        "version": ONBOARDING_SCHEMA_VERSION,
        "host": crate::host::name(),
        "revision": revision,
        "desired": desired,
        "projects": projects,
        "actions": resolved,
        "senders": senders,
        "confirmations": notes.confirmations,
    }));
    Ok(Reviewed {
        plan: OnboardingPlan {
            schema_version: ONBOARDING_SCHEMA_VERSION,
            host: crate::host::name().into(),
            revision,
            plan_hash,
            unchanged,
            desired: desired.clone(),
            projects: resolved,
            changes: notes.changes,
            audience,
            confirmations: notes.confirmations,
            blockers: notes.blockers,
        },
        stored: facts.stored.clone(),
        projects,
        senders,
        tags,
        shared,
    })
}

fn global_confirmations(
    state: OnboardingState,
    facts: &Facts,
    desired: &OnboardingDesired,
    notes: &mut Notes,
) {
    let mut add = |code: &str| notes.confirmations.push(notice(code, None));
    if desired.incoming.allow {
        add("incoming_read_only_work");
        // Linked computers send their prompts here, and results go back to them.
        add("incoming_prompt_disclosure");
        if desired.incoming.portable {
            add("incoming_portable");
        }
        if desired.incoming.schedules {
            add("incoming_schedules");
        }
    }
    if state == OnboardingState::Corrupt {
        add("policy_replaced");
    }
    if state == OnboardingState::Unconfigured
        && (!facts.sharing.shared_project_ids.is_empty()
            || facts.tags.iter().any(|tag| tag.starts_with("provider:")))
    {
        add("legacy_audience_review");
    }
}

fn resolve_projects(
    ctx: &Context<'_>,
    facts: &Facts,
    previous: &Policy,
    desired: &OnboardingDesired,
    notes: &mut Notes,
) -> (Vec<OnboardingResolvedProject>, Vec<PolicyProject>) {
    let mut resolved = Vec::new();
    let mut projects = Vec::new();
    // Closing access must work even when a folder is gone.
    let required = |root: &str| {
        !previous.projects.iter().any(|p| p.root == root)
            || (desired.incoming.allow && desired.incoming.roots.iter().any(|r| r == root))
    };
    for project in &desired.projects {
        let old = previous.projects.iter().find(|p| p.root == project.root);
        let mut problems = Notes::default();
        let found = inspect_root(ctx, project, &mut problems);
        let row = registered(facts, ctx, project, &mut problems);
        if required(&project.root) {
            notes.blockers.append(&mut problems.blockers);
        }
        let Some((id, action)) = row else {
            // Keep the reviewed identity of a project that can't be checked now.
            projects.extend(old.cloned());
            continue;
        };
        let Some(identity) = found else {
            projects.extend(old.cloned());
            continue;
        };
        if id != project.preferred_id && old.is_none_or(|p| p.id != id) {
            notes.confirm("project_id_differs", &project.root);
        }
        notes.confirmations.append(&mut problems.confirmations);
        let entry = PolicyProject {
            id: id.clone(),
            root: project.root.clone(),
            repo: project.repo.clone(),
            identity: identity.fingerprint,
        };
        if old.is_some_and(|p| p.identity != entry.identity || p.repo != entry.repo) {
            notes.confirm("project_identity_changed", &project.root);
        }
        let value = format!("{}:{id}", project.root);
        match (old, action) {
            (_, ProjectAction::Create) => notes.change("project", Action::Add, value),
            (None, _) => notes.change("project", Action::Add, value),
            (Some(old), action) if *old != entry || action == ProjectAction::Tag => {
                notes.change("project", Action::Set, value);
            }
            _ => {}
        }
        resolved.push(OnboardingResolvedProject {
            root: project.root.clone(),
            repo: project.repo.clone(),
            id,
            action,
        });
        projects.push(entry);
    }
    for old in &previous.projects {
        if !desired.projects.iter().any(|p| p.root == old.root) {
            // Only the permission goes away. The project itself stays registered.
            notes.change("project", Action::Remove, format!("{}:{}", old.root, old.id));
        }
    }
    (resolved, projects)
}

fn inspect_root(
    ctx: &Context<'_>,
    project: &fw_contract::onboarding::OnboardingProject,
    notes: &mut Notes,
) -> Option<repo::Identity> {
    let root = project.root.as_str();
    let Some(path) = ctx.roots.and_then(|roots| roots.roots.get(root)) else {
        notes.block("root_unavailable", root);
        return None;
    };
    let permitted = crate::file_policy::load(ctx.policy_dir)
        .is_ok_and(|policy| ctx.roots.is_some_and(|r| r.permits_project(root, &policy)));
    if !path.is_dir() {
        notes.block("root_unavailable", root);
        return None;
    }
    if !permitted || crate::storage::verify_dir_no_reparse(path).is_err() {
        notes.block("root_protected", root);
        return None;
    }
    let Some(identity) = repo::inspect(path) else {
        notes.block("repository_unavailable", root);
        return None;
    };
    match &identity.origin {
        Some(origin) if *origin == project.repo => {}
        Some(_) => notes.block("project_identity_mismatch", root),
        None if identity.origin_present => notes.block("project_remote_untrusted", root),
        None => notes.confirm("project_origin_missing", root),
    }
    for (found, code) in [
        (identity.conflicting, "project_remote_conflict"),
        (identity.linked_worktree, "project_linked_worktree"),
        (identity.multiple_checkouts, "project_multiple_checkouts"),
    ] {
        if found {
            notes.confirm(code, root);
        }
    }
    Some(identity)
}

/// The registered project for a root, or the ID to create.
fn registered(
    facts: &Facts,
    ctx: &Context<'_>,
    project: &fw_contract::onboarding::OnboardingProject,
    notes: &mut Notes,
) -> Option<(String, ProjectAction)> {
    let root = project.root.as_str();
    let rows: Vec<&Value> = facts
        .rows
        .iter()
        .filter(|row| {
            ctx.roots.is_some_and(|roots| policy::root_name(row, roots) == Some(root))
        })
        .collect();
    let active: Vec<&&Value> = rows.iter().filter(|row| row["archived"] != true).collect();
    let row = match active.as_slice() {
        [row] => row,
        [] if !rows.is_empty() => {
            notes.block("project_archived", root);
            return None;
        }
        [] => {
            if facts.rows.iter().any(|row| {
                row["id"].as_str().is_some_and(|id| id.eq_ignore_ascii_case(&project.preferred_id))
            }) {
                notes.block("project_id_conflict", root);
                return None;
            }
            return Some((project.preferred_id.clone(), ProjectAction::Create));
        }
        _ => {
            notes.block("project_ambiguous_workspace", root);
            return None;
        }
    };
    let id = row["id"].as_str().filter(|id| {
        crate::threads::validate_project_id(id).is_ok()
            && crate::design_docs::validate_project_id(id).is_ok()
    });
    let Some(id) = id else {
        notes.block("project_id_unsupported", root);
        return None;
    };
    let tag = row["repoTag"].as_str().unwrap_or_default().trim();
    let action = if tag.is_empty() {
        ProjectAction::Tag
    } else {
        if repo::canonical(tag).is_some_and(|tagged| tagged != project.repo) {
            notes.block("project_tag_conflict", root);
            return None;
        }
        ProjectAction::Reuse
    };
    Some((id.into(), action))
}

fn senders(
    ctx: &Context<'_>,
    facts: &Facts,
    previous: &Policy,
    desired: &OnboardingDesired,
    notes: &mut Notes,
) -> Vec<PolicySender> {
    let mut senders = Vec::new();
    if desired.incoming.allow {
        for name in &desired.incoming.senders {
            let old = previous.senders.iter().find(|s| s.node_id == *name);
            let endpoint = facts.links.as_ref().and_then(|links| links.get(name));
            match (&facts.links, endpoint) {
                (None, _) => notes.block("peer_links_unavailable", name),
                (_, None) => notes.block("sender_not_linked", name),
                (_, Some(endpoint)) => {
                    let keys = [name.as_str(), endpoint.ip.as_str()];
                    if !facts.sharing.effective(&keys, FleetCapability::Services) {
                        notes.block("service_sharing_disabled", name);
                    }
                    if desired.incoming.schedules
                        && !facts.sharing.effective(&keys, FleetCapability::Schedules)
                    {
                        notes.block("schedule_sharing_disabled", name);
                    }
                }
            }
            let Some(pinned_at_secs) = policy::pinned_at(ctx.dir, name) else {
                notes.block("sender_not_pinned", name);
                continue;
            };
            if old.is_some_and(|s| s.pinned_at_secs != pinned_at_secs) {
                notes.confirm("sender_relinked", name);
                notes.change("sender", Action::Set, name);
            }
            senders.push(PolicySender { node_id: name.clone(), pinned_at_secs });
        }
    }
    let names = |list: &[PolicySender]| list.iter().map(|s| s.node_id.clone()).collect();
    notes.diff("sender", &names(&previous.senders), &names(&senders));
    senders
}

fn runners(
    ctx: &Context<'_>,
    previous: &Policy,
    desired: &OnboardingDesired,
    notes: &mut Notes,
) {
    let local = std::cell::OnceCell::new();
    for runner in &desired.runners {
        let incoming = desired.incoming.allow && desired.incoming.providers.contains(&runner.provider);
        // A selection that was reviewed before never stops an owner from closing access.
        if !incoming && previous.runners.contains(runner) {
            continue;
        }
        let Some(provider) = desired::remote_provider(&runner.provider) else {
            let known = local.get_or_init(|| facts::local_runners(ctx));
            if !known.iter().any(|(id, ..)| *id == runner.provider) {
                notes.block("runner_unavailable", &runner.provider);
            }
            continue;
        };
        let found = facts::provider(ctx, provider);
        if !found.policy_allowed {
            notes.block("managed_provider_denied", provider);
        }
        if incoming {
            match found.authenticated {
                Some(true) => {}
                Some(false) => notes.block("provider_not_authenticated", provider),
                None => notes.block("provider_auth_unknown", provider),
            }
            if !found.transport_ready {
                notes.block("provider_transport_unavailable", provider);
            }
            if found.models.is_empty() {
                notes.block("catalog_missing", provider);
                continue;
            }
        }
        for model in &runner.models {
            if found.models.iter().any(|m| m.id == *model && !m.retired) {
                continue;
            }
            let subject = format!("{provider}/{model}");
            if incoming {
                notes.block("model_not_advertised", &subject);
            } else {
                notes.confirm("model_not_verified", &subject);
            }
        }
    }
}
