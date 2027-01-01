//! Route project, memory and workspace requests with a common file policy.

use super::*;

mod memory;
pub(super) use memory::MEMORY_BODY_BYTES;

#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate optional store or request field"
)]
pub(super) fn respond(
    res: Resource<'_>,
    head: &Head,
    design_docs: Option<&DesignDocStore>,
    sessions: Option<&SessionService>,
    workspace_roots: Option<&crate::workspace_routes::WorkspaceRoots>,
    policy_dir: Option<&std::path::Path>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
    live: Option<&crate::live_routes::LiveServices>,
) -> Option<Response> {
    let memory_store = || {
        design_docs
            .and_then(|d| d.root().parent())
            .or(policy_dir)
            .map(MemoryFileStore::new)
    };
    Some(match res {
        Resource::Projects | Resource::Project(_) | Resource::ProjectRules(_) => projects::respond(
            res,
            head,
            design_docs,
            sessions,
            workspace_roots,
            policy_dir,
            now,
            live,
        ),
        Resource::ProjectMemories(project) | Resource::ProjectMemory(project, _) => {
            let id = if let Resource::ProjectMemory(_, id) = res {
                Some(id)
            } else {
                None
            };
            let state_dir = design_docs.and_then(|docs| docs.root().parent());
            memory::respond(
                head,
                project,
                id,
                sessions,
                state_dir,
                now.timestamp_millis(),
            )
            .unwrap_or_else(|response| response)
        }
        Resource::ProjectDesignDoc(project_id) => {
            respond_design_doc(head, project_id, design_docs, now)
        }
        Resource::MemoryFiles => respond_memory_list(head, memory_store().as_ref()),
        Resource::MemoryFile(slot_key) => {
            respond_memory_slot(head, slot_key, memory_store().as_ref(), now)
        }
        Resource::FileSession => match token {
            Some(t) => json_response(200, &json!({"bearer":file_session(t)})),
            None => error(401, "unauthorized"),
        },
        Resource::FilePolicy | Resource::FileCheck => {
            crate::file_policy::respond(head, policy_dir, res == Resource::FileCheck)
        }
        Resource::WorkspaceTree => {
            crate::workspace_routes::respond_tree(head, workspace_roots, policy_dir)
        }
        Resource::WorkspaceFile => {
            crate::workspace_routes::respond_file(head, workspace_roots, policy_dir)
        }
        Resource::WorkspaceGit => {
            crate::workspace_routes::respond_git(head, workspace_roots, policy_dir)
        }
        _ => return None,
    })
}
