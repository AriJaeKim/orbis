//! Cheap `git diff-tree` screening so only pairs that could conflict get a merge probe,
//! plus the bounded worker pool those probes run on.
#![forbid(unsafe_code)]

use super::{MergeTrainError, generated::is_generated};
use std::{
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    thread,
};

/// Most `git` probes or rollup checks one request runs at the same time.
pub(super) const MAX_PARALLEL_PROBES: usize = 4;

/// How a commit changes one path relative to the train base (renames show as delete + add).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchKind {
    Added,
    Deleted,
    Changed,
}

/// One path a slice touches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TouchedPath {
    pub path: String,
    pub kind: TouchKind,
}

/// Parse `git diff-tree --name-status --no-renames -z` output. `None` when it is malformed.
pub(super) fn parse_name_status(raw: &str) -> Option<Vec<TouchedPath>> {
    let mut fields = raw.split_terminator('\0');
    let mut out = Vec::new();
    while let Some(status) = fields.next() {
        let path = fields.next().filter(|path| !path.is_empty())?;
        let kind = match status {
            "A" => TouchKind::Added,
            "D" => TouchKind::Deleted,
            "M" | "T" => TouchKind::Changed,
            _ => return None,
        };
        out.push(TouchedPath { path: path.to_owned(), kind });
    }
    Some(out)
}

fn is_ancestor(dir: &str, path: &str) -> bool {
    path.strip_prefix(dir).is_some_and(|rest| rest.starts_with('/'))
}

/// Whether two slices could conflict on hand-written files and so need a real merge probe.
///
/// `None` means the path list is unknown, which always needs a probe. Paths only a generator
/// writes are skipped here: the cumulative merge resolves them and reports the regeneration.
/// A deleted one is kept on both sides, because a delete against an edit is a real conflict.
/// A delete on one side with an add on the other is probed because `git` may read the
/// deletes as a directory rename and move the added file.
pub(super) fn needs_probe(a: Option<&[TouchedPath]>, b: Option<&[TouchedPath]>) -> bool {
    let (Some(a), Some(b)) = (a, b) else {
        return true;
    };
    fn relevant<'a>(side: &'a [TouchedPath], other: &[TouchedPath]) -> Vec<&'a TouchedPath> {
        let deleted = |t: &TouchedPath| {
            t.kind == TouchKind::Deleted
                || other.iter().any(|o| o.kind == TouchKind::Deleted && o.path == t.path)
        };
        side.iter().filter(|t| !is_generated(&t.path) || deleted(t)).collect()
    }
    let (a, b) = (relevant(a, b), relevant(b, a));
    let has = |side: &[&TouchedPath], kind| side.iter().any(|t| t.kind == kind);
    if (has(&a, TouchKind::Deleted) && has(&b, TouchKind::Added))
        || (has(&b, TouchKind::Deleted) && has(&a, TouchKind::Added))
    {
        return true;
    }
    a.iter().any(|x| {
        b.iter().any(|y| {
            x.path == y.path || is_ancestor(&x.path, &y.path) || is_ancestor(&y.path, &x.path)
        })
    })
}

/// Run `f` over `items` on at most [`MAX_PARALLEL_PROBES`] scoped threads, keeping input
/// order. On failure returns the error of the lowest failing index, so results do not depend
/// on thread timing.
pub(super) fn par_map<T, R, F>(items: &[T], f: F) -> Result<Vec<R>, MergeTrainError>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> Result<R, MergeTrainError> + Sync,
{
    let workers = thread::available_parallelism()
        .map_or(1, usize::from)
        .min(MAX_PARALLEL_PROBES)
        .min(items.len());
    if workers <= 1 {
        return items.iter().map(f).collect();
    }
    // Indexes are claimed in ascending order, so everything below a failure still finishes.
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let work = || {
        let mut done = Vec::new();
        while !failed.load(Ordering::Acquire) {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(item) = items.get(index) else {
                break;
            };
            let result = f(item);
            if result.is_err() {
                failed.store(true, Ordering::Release);
            }
            done.push((index, result));
        }
        done
    };
    let mut results = thread::scope(|scope| {
        let handles: Vec<_> = (0..workers).map(|_| scope.spawn(work)).collect();
        let mut all = Vec::with_capacity(items.len());
        for handle in handles {
            match handle.join() {
                Ok(done) => all.extend(done),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        all
    });
    results.sort_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, result)| result).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touched(rows: &[(&str, TouchKind)]) -> Vec<TouchedPath> {
        rows.iter().map(|(path, kind)| TouchedPath { path: (*path).into(), kind: *kind }).collect()
    }

    #[test]
    fn name_status_parses_and_rejects_malformed_output() {
        let parsed = parse_name_status("A\0a b.txt\0D\0x/y.rs\0M\0z\0").unwrap();
        assert_eq!(
            parsed,
            touched(&[
                ("a b.txt", TouchKind::Added),
                ("x/y.rs", TouchKind::Deleted),
                ("z", TouchKind::Changed),
            ])
        );
        assert_eq!(parse_name_status(""), Some(vec![]));
        assert_eq!(parse_name_status("M\0"), None);
        assert_eq!(parse_name_status("R100\0a\0b\0"), None);
    }

    #[test]
    fn only_pairs_that_could_conflict_need_a_probe() {
        use TouchKind::{Added, Changed, Deleted};
        let cases = [
            (vec![("a.rs", Changed)], vec![("b.rs", Changed)], false),
            (vec![("a.rs", Changed)], vec![("a.rs", Changed)], true),
            // Prefix of the name but not a parent directory.
            (vec![("src/a", Added)], vec![("src/ab", Added)], false),
            (vec![("src/a", Added)], vec![("src/a/b.rs", Added)], true),
            // `old/` may have been renamed to `new/` while the other side adds to `old/`.
            (vec![("old/x", Deleted), ("new/x", Added)], vec![("old/y", Added)], true),
            (vec![("docs/ARCHITECTURE_MAP.md", Changed)], vec![("docs/ARCHITECTURE_MAP.md", Changed)], false),
            (vec![("docs/ARCHITECTURE_MAP.md", Deleted)], vec![("docs/ARCHITECTURE_MAP.md", Changed)], true),
            (vec![("docs/ARCHITECTURE_MAP.md", Deleted)], vec![("a.rs", Changed)], false),
            (
                vec![("docs/ARCHITECTURE_MAP.md", Changed), ("a.rs", Changed)],
                vec![("docs/ARCHITECTURE_MAP.md", Changed), ("a.rs", Changed)],
                true,
            ),
        ];
        for (a, b, expected) in cases {
            let (x, y) = (touched(&a), touched(&b));
            assert_eq!(needs_probe(Some(&x), Some(&y)), expected, "{a:?} vs {b:?}");
            assert_eq!(needs_probe(Some(&y), Some(&x)), expected, "{b:?} vs {a:?}");
        }
        assert!(needs_probe(None, Some(&[])), "an unknown path list must be probed");
    }

    #[test]
    fn par_map_keeps_order_and_reports_the_lowest_failure() {
        let items: Vec<usize> = (0..50).collect();
        assert_eq!(par_map(&items, |i| Ok(i * 2)).unwrap(), (0..50).map(|i| i * 2).collect::<Vec<_>>());
        for _ in 0..20 {
            let err = par_map(&items, |i| {
                if *i >= 7 { Err(MergeTrainError::GitFailed(i.to_string())) } else { Ok(*i) }
            })
            .unwrap_err();
            assert_eq!(err, MergeTrainError::GitFailed("7".into()));
        }
        assert!(par_map(&[] as &[usize], |i| Ok(*i)).unwrap().is_empty());
    }
}
