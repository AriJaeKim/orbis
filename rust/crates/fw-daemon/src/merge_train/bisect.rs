//! Finds which slice breaks a rollup: speculative prefix bisection, then Zeller's `ddmin`
//! when the slice only fails together with earlier ones.
#![forbid(unsafe_code)]

use super::{
    GitMergeTreeOps, MergeTrainError,
    build::{CheckFailure, Step, extend_chain},
    probe::{MAX_PARALLEL_PROBES, par_map},
};
use fw_contract::merge_train::TrainSlice;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

/// Rollup checks `ddmin` may spend per build. Past it the reported group is a superset.
const MAX_DDMIN_CHECKS: u32 = 32;

type Verdict = Result<(), String>;

/// Runs rollup checks in parallel and remembers verdicts by commit, so no combination of
/// slices is checked twice.
pub(super) struct Checker<'a, F> {
    repo_path: &'a Path,
    base_sha: &'a str,
    git: &'a dyn GitMergeTreeOps,
    check: &'a F,
    verdicts: BTreeMap<String, Verdict>,
    pub(super) checks_run: u32,
    ddmin_checks_left: u32,
}

/// The slice to drop and why.
pub(super) struct Culprit {
    pub(super) index: usize,
    pub(super) detail: String,
}

impl<'a, F> Checker<'a, F>
where
    F: Fn(&str, &[TrainSlice]) -> Result<(), CheckFailure> + Sync,
{
    pub(super) fn new(
        repo_path: &'a Path,
        base_sha: &'a str,
        git: &'a dyn GitMergeTreeOps,
        check: &'a F,
    ) -> Self {
        Self {
            repo_path,
            base_sha,
            git,
            check,
            verdicts: BTreeMap::new(),
            checks_run: 0,
            ddmin_checks_left: MAX_DDMIN_CHECKS,
        }
    }

    /// Verdict for one chain. An empty chain checks the train base itself.
    pub(super) fn run_one(&mut self, chain: &[Step]) -> Result<Verdict, MergeTrainError> {
        Ok(self.run(&[chain])?.pop().unwrap_or(Ok(())))
    }

    /// Verdict for each chain, in order.
    fn run(&mut self, chains: &[&[Step]]) -> Result<Vec<Verdict>, MergeTrainError> {
        let base_sha = self.base_sha;
        let commit_of =
            |chain: &[Step]| chain.last().map_or(base_sha, |step| &step.commit_sha).to_owned();
        let mut queued = BTreeSet::new();
        let mut fresh: Vec<(String, Vec<TrainSlice>)> = Vec::new();
        for chain in chains {
            let commit = commit_of(chain);
            if !self.verdicts.contains_key(&commit) && queued.insert(commit.clone()) {
                fresh.push((commit, chain.iter().map(|step| step.slice.clone()).collect()));
            }
        }
        let check = self.check;
        let results = par_map(&fresh, |(commit, slices)| match check(commit, slices) {
            Ok(()) => Ok(Ok(())),
            Err(CheckFailure::Failed(detail)) => Ok(Err(detail)),
            Err(CheckFailure::Infrastructure(err)) => Err(err),
        })?;
        self.checks_run = self.checks_run.saturating_add(count(fresh.len()));
        self.verdicts
            .extend(fresh.into_iter().map(|(commit, _)| commit).zip(results));
        Ok(chains
            .iter()
            .map(|chain| self.verdicts[&commit_of(chain)].clone())
            .collect())
    }

    /// Isolate the first slice whose addition makes the failing `chain` fail. The base must
    /// already have passed.
    pub(super) fn find_culprit(
        &mut self,
        chain: &[Step],
        failure: String,
    ) -> Result<Culprit, MergeTrainError> {
        // `chain[..low]` passes and `chain[..high]` fails. Several cuts are checked at once,
        // so each step shrinks the range up to five-fold instead of two-fold.
        let (mut low, mut high, mut detail) = (0, chain.len(), failure);
        while high - low > 1 {
            let cuts = cut_points(low, high);
            let prefixes: Vec<&[Step]> = cuts.iter().map(|cut| &chain[..*cut]).collect();
            for (cut, verdict) in cuts.into_iter().zip(self.run(&prefixes)?) {
                match verdict {
                    Ok(()) => low = cut,
                    Err(err) => {
                        high = cut;
                        detail = err;
                        break;
                    }
                }
            }
        }
        if low > 0
            && let Some(partners) = self.interference(&chain[..low], &chain[low].slice)?
        {
            detail = format!("{partners}: {detail}");
        }
        Ok(Culprit { index: low, detail })
    }

    /// Which `earlier` slices `suspect` clashes with. `None` unless `suspect` is known to merge
    /// and pass alone, which includes having no checks left to find out.
    fn interference(
        &mut self,
        earlier: &[Step],
        suspect: &TrainSlice,
    ) -> Result<Option<String>, MergeTrainError> {
        if self.ddmin_checks_left == 0 {
            return Ok(None);
        }
        self.ddmin_checks_left -= 1;
        let mut dropped = Vec::new();
        let alone = extend_chain(
            self.repo_path,
            self.base_sha,
            Vec::new(),
            std::slice::from_ref(suspect),
            self.git,
            &mut dropped,
            &mut BTreeSet::new(),
        )?;
        if !dropped.is_empty() || self.run_one(&alone)?.is_err() {
            return Ok(None);
        }
        let all: Vec<TrainSlice> = earlier.iter().map(|step| step.slice.clone()).collect();
        let partners = ddmin(all, |subsets| self.first_failing(subsets, suspect))?;
        let names: Vec<String> = partners
            .iter()
            .map(|slice| format!("#{}", slice.pr_number))
            .collect();
        let some_of = if self.ddmin_checks_left == 0 {
            "some of "
        } else {
            ""
        };
        Ok(Some(format!(
            "passes alone, fails together with {some_of}{}",
            names.join(", ")
        )))
    }

    /// Index of the first subset that fails once `suspect` is added. Subsets that do not merge
    /// cleanly, or that no longer fit the check budget, count as not failing.
    fn first_failing(
        &mut self,
        subsets: &[Vec<TrainSlice>],
        suspect: &TrainSlice,
    ) -> Result<Option<usize>, MergeTrainError> {
        let affordable = subsets.len().min(self.ddmin_checks_left as usize);
        self.ddmin_checks_left -= count(affordable);
        let (repo_path, base_sha, git) = (self.repo_path, self.base_sha, self.git);
        let chains = par_map(&subsets[..affordable], |subset| {
            let slices: Vec<TrainSlice> = subset.iter().chain([suspect]).cloned().collect();
            let mut dropped = Vec::new();
            let steps = extend_chain(
                repo_path, base_sha, Vec::new(), &slices, git, &mut dropped, &mut BTreeSet::new(),
            )?;
            Ok(dropped.is_empty().then_some(steps))
        })?;
        let merged: Vec<(usize, &[Step])> = chains
            .iter()
            .enumerate()
            .filter_map(|(index, chain)| Some((index, chain.as_deref()?)))
            .collect();
        let verdicts = self.run(&merged.iter().map(|(_, chain)| *chain).collect::<Vec<_>>())?;
        Ok(merged
            .iter()
            .zip(verdicts)
            .find_map(|((index, _), verdict)| verdict.is_err().then_some(*index)))
    }
}

fn count(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX)
}

/// Up to [`MAX_PARALLEL_PROBES`] evenly spaced cuts strictly between `low` and `high`.
fn cut_points(low: usize, high: usize) -> Vec<usize> {
    let span = high - low;
    let cuts = MAX_PARALLEL_PROBES.min(span - 1);
    (1..=cuts).map(|i| low + span * i / (cuts + 1)).collect()
}

/// Zeller's delta debugging: shrink `failing` to a group from which no single item can be
/// removed. `first_failing` receives candidate groups and returns the first that still fails.
fn ddmin<T: Clone, E>(
    mut failing: Vec<T>,
    mut first_failing: impl FnMut(&[Vec<T>]) -> Result<Option<usize>, E>,
) -> Result<Vec<T>, E> {
    let mut granularity = 2;
    while failing.len() >= 2 {
        let chunk_len = failing.len().div_ceil(granularity);
        let chunks: Vec<Vec<T>> = failing.chunks(chunk_len).map(<[T]>::to_vec).collect();
        if let Some(index) = first_failing(&chunks)? {
            failing = chunks[index].clone();
            granularity = 2;
            continue;
        }
        // With two chunks every complement is the other chunk, which just passed.
        if chunks.len() > 2 {
            let complements: Vec<Vec<T>> = (0..chunks.len())
                .map(|skip| {
                    let kept = chunks.iter().enumerate().filter(|(i, _)| *i != skip);
                    kept.flat_map(|(_, chunk)| chunk.clone()).collect()
                })
                .collect();
            if let Some(index) = first_failing(&complements)? {
                failing = complements[index].clone();
                granularity = (chunks.len() - 1).max(2);
                continue;
            }
        }
        if chunk_len == 1 {
            break;
        }
        granularity = (granularity * 2).min(failing.len());
    }
    Ok(failing)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::merge_train::{MergeTreeOutcome, TouchedPath};
    use std::{
        convert::Infallible,
        sync::atomic::{AtomicU32, Ordering},
    };

    const BASE: &str = "0000000000000000000000000000000000000000";

    /// Merges everything, except that nothing merges onto the base when `base_conflicts`.
    #[derive(Default)]
    struct FakeGit {
        base_conflicts: bool,
        commits: AtomicU32,
    }

    impl GitMergeTreeOps for FakeGit {
        fn merge_tree(
            &self,
            _: &Path,
            left: &str,
            right: &str,
            _: Option<&str>,
        ) -> Result<MergeTreeOutcome, MergeTrainError> {
            Ok(if self.base_conflicts && left == BASE {
                MergeTreeOutcome::Conflict { detail: "clash".into(), paths: BTreeSet::new() }
            } else {
                MergeTreeOutcome::Clean { tree_oid: right.to_owned() }
            })
        }

        fn commit_tree(
            &self,
            _: &Path,
            _: &str,
            _: &[&str],
            _: &str,
        ) -> Result<String, MergeTrainError> {
            Ok(format!("{:040x}", self.commits.fetch_add(1, Ordering::Relaxed) + 1))
        }

        fn touched_paths(
            &self,
            _: &Path,
            _: &str,
            _: &str,
        ) -> Result<Option<Vec<TouchedPath>>, MergeTrainError> {
            Ok(None)
        }
    }

    /// The interference report for PR 3 after PRs 1 and 2, and the checks it ran. The check
    /// fails when PRs 1 and 3 are together.
    fn interference_of_pr_3(git: &FakeGit, checks_left: u32) -> (Option<String>, u32) {
        let slice = |pr_number: u64| TrainSlice {
            pr_number,
            pr_url: format!("https://github.com/example/orbis/pull/{pr_number}"),
            head_sha: format!("{pr_number:040x}"),
            title: String::new(),
            priority: 0,
        };
        let (repo, first) = (Path::new("."), "f".repeat(40));
        let earlier = extend_chain(
            repo, &first, Vec::new(), &[slice(1), slice(2)], git,
            &mut Vec::new(), &mut BTreeSet::new(),
        ).unwrap();
        let check = |_: &str, slices: &[TrainSlice]| {
            let has = |pr| slices.iter().any(|slice| slice.pr_number == pr);
            if has(1) && has(3) { Err(CheckFailure::Failed("clash".into())) } else { Ok(()) }
        };
        let mut checker = Checker::new(repo, BASE, git, &check);
        checker.ddmin_checks_left = checks_left;
        let report = checker.interference(&earlier, &slice(3)).unwrap();
        (report, checker.checks_run)
    }

    #[test]
    fn interference_is_reported_only_when_the_suspect_is_known_to_pass_alone() {
        let git = FakeGit::default();
        let (report, _) = interference_of_pr_3(&git, MAX_DDMIN_CHECKS);
        assert_eq!(report.as_deref(), Some("passes alone, fails together with #1"));
        assert_eq!(interference_of_pr_3(&git, 0), (None, 0), "no checks left");
        let conflicting = FakeGit { base_conflicts: true, ..FakeGit::default() };
        assert_eq!(
            interference_of_pr_3(&conflicting, MAX_DDMIN_CHECKS),
            (None, 0),
            "the suspect does not merge alone"
        );
    }

    #[test]
    fn cut_points_stay_strictly_inside_and_cover_small_ranges() {
        assert_eq!(cut_points(0, 2), vec![1]);
        assert_eq!(cut_points(0, 5), vec![1, 2, 3, 4]);
        assert_eq!(cut_points(3, 6), vec![4, 5]);
        for high in 2..=30 {
            let cuts = cut_points(0, high);
            assert!(cuts.windows(2).all(|w| w[0] < w[1]), "{high}: {cuts:?}");
            assert!(cuts[0] > 0 && cuts[cuts.len() - 1] < high, "{high}: {cuts:?}");
        }
    }

    #[test]
    fn ddmin_returns_a_minimal_failing_group() {
        let cases: [&[u32]; 5] = [&[3], &[1, 8], &[2, 5, 9], &[1, 2, 3], &[10]];
        for needed in cases {
            let found = ddmin((1..=10).collect(), |groups: &[Vec<u32>]| {
                let fails = |group: &Vec<u32>| needed.iter().all(|item| group.contains(item));
                Ok::<_, Infallible>(groups.iter().position(fails))
            })
            .unwrap();
            assert_eq!(found, needed);
        }
    }

    #[test]
    fn ddmin_keeps_everything_when_nothing_smaller_fails() {
        let found = ddmin(vec![1, 2, 3, 4, 5], |_| Ok::<_, Infallible>(None)).unwrap();
        assert_eq!(found, vec![1, 2, 3, 4, 5]);
    }
}
