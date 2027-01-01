//! Who else holds a file scope or git ref that a claim would collide with.
use super::*;

pub(super) fn file_scope_conflict_reply(
    holder: &Holder, conflicts: &[file_scope::ConflictEntry], source: &str,
) -> Result<Reply> {
    let conflicting_paths: Vec<&str> = conflicts.iter().map(|c| c.path.as_str()).collect();
    Ok((409, json!({
        "error": "file_scope_conflict", "id": holder.id, "claimed_by_host": holder.host,
        "worker_id": holder.worker, "expires_at": holder.expires.map(timestamp).transpose()?,
        "holder": {"id": holder.id, "claimed_by_host": holder.host, "worker_id": holder.worker},
        "conflicting_paths": conflicting_paths, "conflicts": conflicts, "conflict_source": source,
    })))
}
/// Unfinished work with a file scope or git ref in one repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Holder {
    pub(super) id: String, pub(super) host: Option<String>, pub(super) worker: Option<String>, pub(super) expires: Option<i64>,
    pub(super) fence_epoch: i64, pub(super) scope: Vec<String>, pub(super) git: GitLoc,
}

/// Optional explicit git refs for pre-dispatch `git merge-tree --write-tree` conflict evaluation.
pub(super) struct GitProbeContext<'a> {
    pub(super) repo_path: &'a Path,
    pub(super) base_ref: &'a str,
    pub(super) candidate_ref: &'a str,
}

pub(super) fn resolve_repo_path<'a>(a: Option<&'a str>, b: Option<&'a str>) -> Option<&'a Path> {
    a.map(Path::new).filter(|p| file_scope::is_git_checkout(p))
        .or_else(|| b.map(Path::new).filter(|p| file_scope::is_git_checkout(p)))
}

pub(super) fn holders_conn(conn: &Connection, repo: &str, now: DateTime<Utc>) -> Result<Vec<Holder>> {
    let mut stmt = conn.prepare(
        "SELECT id,claim_owner_host,claim_worker_id,claim_expires_at,file_scope,worktree,head_sha,branch,claim_fence_epoch
         FROM backlog_items
         WHERE repo=? AND terminal_receipt_json IS NULL
         AND (status='in_progress' OR claim_lease_id IS NOT NULL)
         AND (claim_expires_at IS NULL OR claim_expires_at>?)
         AND (file_scope IS NOT NULL OR head_sha IS NOT NULL OR branch IS NOT NULL)
         ORDER BY seq",
    )?;
    let mut rows = stmt.query(params![repo, now.timestamp_millis()])?;
    let mut found = Vec::new();
    while let Some(r) = rows.next()? {
        found.push(Holder {
            id: r.get(0)?, host: r.get(1)?, worker: r.get(2)?, expires: r.get(3)?,
            fence_epoch: r.get(8)?,
            scope: file_scope::parse(r.get(4)?)?,
            git: GitLoc { worktree: r.get(5)?, head_sha: r.get(6)?, branch: r.get(7)? },
        });
    }
    Ok(found)
}

pub(super) type HolderSig = Vec<(String, i64, Vec<String>, GitLoc)>;

pub(super) fn holder_signature(active: &[Holder]) -> HolderSig {
    active.iter().map(|h| (h.id.clone(), h.fence_epoch, h.scope.clone(), h.git.clone())).collect()
}

pub(super) fn find_static_conflict<'a>(
    active: &'a [Holder], candidate_id: &str, candidate_scope: &[String],
) -> Option<(&'a Holder, Vec<file_scope::ConflictEntry>)> {
    let policy = file_scope::ConflictPolicy::trusted_policy();
    active.iter().filter(|h| h.id != candidate_id).find_map(|holder| {
        let conflicts = file_scope::find_conflicts_with_policy(&holder.scope, candidate_scope, policy);
        (!conflicts.is_empty()).then_some((holder, conflicts))
    })
}

pub(super) type GitProbeHit<'a> = (&'a Holder, Vec<file_scope::ConflictEntry>);

pub(super) fn probe_git_conflict<'a>(
    active: &'a [Holder],
    candidate_id: &str,
    candidate_git: &GitLoc,
    explicit_probe: Option<&GitProbeContext<'_>>,
    deadline: Instant,
) -> Result<Option<GitProbeHit<'a>>> {
    use file_scope::{MergeProbeError as Mpe, MergeTreeProbe as Mtp};
    let policy = file_scope::ConflictPolicy::trusted_policy();
    for holder in active.iter().filter(|h| h.id != candidate_id) {
        let Some(holder_ref) = holder.git.git_ref() else { continue };
        let (repo_dir, explicit_base, cand_ref) = match explicit_probe {
            Some(ctx) => (ctx.repo_path, Some(ctx.base_ref), ctx.candidate_ref),
            None => {
                let Some(cand_ref) = candidate_git.git_ref() else { continue };
                let Some(repo_dir) = resolve_repo_path(
                    candidate_git.worktree.as_deref(), holder.git.worktree.as_deref(),
                ) else {
                    if candidate_git.worktree.is_some() || holder.git.worktree.is_some() {
                        eprintln!(
                            "fw-daemon: skipping merge-tree probe for {candidate_id} vs {}: local git checkout unavailable",
                            holder.id
                        );
                    }
                    continue;
                };
                (repo_dir, None, cand_ref)
            }
        };
        // This claim's own refs fail closed. A holder's stored bad ref must not block every other claim.
        if [Some(cand_ref), explicit_base].into_iter().flatten().any(|r| file_scope::validate_git_ref(r).is_err()) {
            eprintln!("fw-daemon: invalid git ref for the merge-tree probe of {candidate_id}");
            return Err(Error::Unavailable);
        }
        if file_scope::validate_git_ref(holder_ref).is_err() {
            eprintln!("fw-daemon: skipping merge-tree probe for {candidate_id} vs {}: invalid holder git ref", holder.id);
            continue;
        }
        let base_ref = match explicit_base {
            Some(base) => base.to_owned(),
            None => match file_scope::resolve_merge_base_by(repo_dir, holder_ref, cand_ref, deadline) {
                Ok(base) => base,
                Err(err) => {
                    eprintln!("fw-daemon: merge-base probe failed for {candidate_id} vs {}: {err:?}", holder.id);
                    // Another host's unpushed commit is normal. Any other failure hides a conflict.
                    if err == Mpe::RefNotFound {
                        continue;
                    }
                    return Err(Error::Unavailable);
                }
            },
        };
        match file_scope::probe_merge_tree_conflicts_by(repo_dir, &base_ref, holder_ref, cand_ref, policy, deadline) {
            Ok(Mtp::Conflict { blocking, .. }) if !blocking.is_empty() => return Ok(Some((holder, blocking))),
            Ok(Mtp::Clean { .. } | Mtp::GeneratedOnly { .. }) => {}
            Ok(Mtp::Conflict { .. }) => return Err(Error::Unavailable),
            Err(err) => {
                eprintln!("fw-daemon: merge-tree probe failed for {candidate_id} vs {}: {err:?}", holder.id);
                if explicit_probe.is_some() || err != Mpe::RefNotFound {
                    return Err(Error::Unavailable);
                }
            }
        }
    }
    Ok(None)
}
