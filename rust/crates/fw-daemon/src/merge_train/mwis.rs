//! Exact Maximum Weight Independent Set (MWIS) solver for merge-train conflict graphs.
//!
//! Decomposes the graph into connected components and solves each component of size
//! `<= MAX_EXACT_COMPONENT` (32) with zero-allocation `u32` bitmask branch-and-bound
//! using a greedy clique-cover upper bound and isolated-vertex reduction. Components
//! exceeding 32 nodes fall back to a deterministic greedy maximal independent set.
//!
//! Tie-breaking is fully deterministic:
//! 1. Higher total weight wins.
//! 2. On equal total weight, prefer the subset whose elements sorted by
//!    `(Reverse(weight), key)` win lexicographically (higher weight first, then lower key).
#![forbid(unsafe_code)]

use std::{cmp::Reverse, collections::VecDeque};

/// Maximum connected-component size solved exactly via `u32` bitmask branch-and-bound.
pub(super) const MAX_EXACT_COMPONENT: usize = 32;
/// Base weight (`2^40`, 256x `u32::MAX`) so any `(k + 1)`-slice set strictly outweighs any
/// `k`-slice set across the entire `MAX_TRAIN_SLICES` (30) capacity without `u64` overflow.
const SLICE_BASE_WEIGHT: u64 = 1_u64 << 40;

const _: () = {
    let max_single = SLICE_BASE_WEIGHT + (u32::MAX as u64);
    let max_slices = super::MAX_TRAIN_SLICES as u64;
    assert!(max_slices.checked_mul(max_single).is_some());
    assert!(max_slices * max_single < (max_slices + 1) * SLICE_BASE_WEIGHT);
};

/// One candidate vertex in the conflict graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct MwisNode {
    /// Deterministic tie-break key (PR number). Lower wins ties.
    pub(super) key: u64,
    /// Non-negative vertex weight. Higher is better; zero-weight nodes are skipped.
    pub(super) weight: u64,
}

/// Optimal (or greedy-fallback for huge components) independent set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MwisSolution {
    /// Selected original node indices, sorted ascending.
    pub(super) selected: Vec<usize>,
    #[cfg(test)]
    pub(super) total_weight: u128,
    #[cfg(test)]
    pub(super) components_solved: usize,
    #[cfg(test)]
    pub(super) used_greedy_fallback: bool,
}

/// Convert `TrainSlice.priority` (lower is higher priority) to a strictly positive MWIS weight.
/// Maximizes merged slice count first, then highest-priority sum among equal-sized sets.
pub(super) fn slice_weight(priority: u32) -> u64 {
    SLICE_BASE_WEIGHT + u64::from(u32::MAX - priority)
}

/// Solve MWIS over `nodes` and undirected conflict `edges` (pairs of indices into `nodes`).
pub(super) fn solve(nodes: &[MwisNode], edges: &[(usize, usize)]) -> MwisSolution {
    let n = nodes.len();
    let mut adj = vec![Vec::<usize>::new(); n];
    for &(u, v) in edges {
        if u >= n || v >= n || u == v {
            continue;
        }
        adj[u].push(v);
        adj[v].push(u);
    }
    for neighbors in &mut adj {
        neighbors.sort_unstable();
        neighbors.dedup();
    }

    let mut visited = vec![false; n];
    let mut selected = Vec::new();
    #[cfg(test)]
    let mut components_solved = 0_usize;
    #[cfg(test)]
    let mut used_greedy_fallback = false;
    let mut queue = VecDeque::new();

    for start in 0..n {
        if visited[start] {
            continue;
        }
        visited[start] = true;
        if nodes[start].weight == 0 {
            continue;
        }
        queue.push_back(start);
        let mut comp = Vec::new();
        while let Some(u) = queue.pop_front() {
            comp.push(u);
            for &v in &adj[u] {
                if !visited[v] && nodes[v].weight > 0 {
                    visited[v] = true;
                    queue.push_back(v);
                }
            }
        }
        #[cfg(test)]
        {
            components_solved += 1;
        }

        if comp.len() == 1 {
            selected.push(comp[0]);
            continue;
        }
        // Sort component vertices best-first: higher weight, then lower deterministic key.
        comp.sort_by_key(|&idx| (Reverse(nodes[idx].weight), nodes[idx].key));

        let chosen_local = if comp.len() <= MAX_EXACT_COMPONENT {
            solve_exact_component(&comp, nodes, &adj)
        } else {
            #[cfg(test)]
            {
                used_greedy_fallback = true;
            }
            solve_greedy_component(&comp, nodes, &adj)
        };
        for local_idx in chosen_local {
            selected.push(comp[local_idx]);
        }
    }

    selected.sort_unstable();
    MwisSolution {
        #[cfg(test)]
        total_weight: selected.iter().map(|&idx| u128::from(nodes[idx].weight)).sum(),
        selected,
        #[cfg(test)]
        components_solved,
        #[cfg(test)]
        used_greedy_fallback,
    }
}

struct ExactState {
    weights: [u64; MAX_EXACT_COMPONENT],
    adj: [u32; MAX_EXACT_COMPONENT],
    k: usize,
    best_mask: u32,
    best_weight: u128,
}

impl ExactState {
    /// Admissible upper bound via greedy clique cover on `remaining`.
    /// Because local indices `0..k` are sorted by descending weight, the first vertex
    /// added to each clique carries that clique's maximum possible contribution.
    fn clique_upper_bound(&self, mut remaining: u32) -> u128 {
        let mut cliques = [0_u32; MAX_EXACT_COMPONENT];
        let mut num_cliques = 0_usize;
        let mut bound = 0_u128;
        while remaining != 0 {
            let v = remaining.trailing_zeros() as usize;
            let bit = 1_u32 << v;
            remaining &= !bit;
            let v_adj = self.adj[v];
            let mut placed = false;
            for clique in &mut cliques[..num_cliques] {
                if (*clique & v_adj) == *clique {
                    *clique |= bit;
                    placed = true;
                    break;
                }
            }
            if !placed {
                cliques[num_cliques] = bit;
                num_cliques += 1;
                bound += u128::from(self.weights[v]);
            }
        }
        bound
    }

    fn is_better(&self, cand_weight: u128, cand_mask: u32) -> bool {
        if cand_weight != self.best_weight {
            return cand_weight > self.best_weight;
        }
        let diff = cand_mask ^ self.best_mask;
        if diff == 0 {
            return false;
        }
        // Vertices are ordered by (Reverse(weight), key); the first differing index wins
        // for whichever subset includes it.
        let first = diff.trailing_zeros();
        (cand_mask & (1_u32 << first)) != 0
    }

    fn search(&mut self, mut remaining: u32, mut chosen: u32, mut weight: u128) {
        // Force-include all vertices isolated inside the induced remaining subgraph.
        let mut scan = remaining;
        while scan != 0 {
            let v = scan.trailing_zeros() as usize;
            let bit = 1_u32 << v;
            scan &= !bit;
            if (self.adj[v] & remaining) == 0 {
                remaining &= !bit;
                chosen |= bit;
                weight += u128::from(self.weights[v]);
            }
        }

        if remaining == 0 {
            if self.is_better(weight, chosen) {
                self.best_weight = weight;
                self.best_mask = chosen;
            }
            return;
        }

        // Strict `<` (never `<=`) keeps exact tie-breaking candidates alive.
        if weight + self.clique_upper_bound(remaining) < self.best_weight {
            return;
        }

        // Branch on highest induced degree (tie-break: lowest index = highest weight, lowest key).
        let mut branch = 0_usize;
        let mut best_deg = 0_u32;
        let mut iter = remaining;
        while iter != 0 {
            let v = iter.trailing_zeros() as usize;
            iter &= !(1_u32 << v);
            let deg = (self.adj[v] & remaining).count_ones();
            if deg > best_deg {
                best_deg = deg;
                branch = v;
            }
        }

        let bit = 1_u32 << branch;
        let include_rem = remaining & !(bit | self.adj[branch]);
        self.search(include_rem, chosen | bit, weight + u128::from(self.weights[branch]));

        let exclude_rem = remaining & !bit;
        self.search(exclude_rem, chosen, weight);
    }

    fn run(&mut self) -> Vec<usize> {
        let all = if self.k == 32 { u32::MAX } else { (1_u32 << self.k) - 1 };
        self.search(all, 0, 0);
        let mut out = Vec::new();
        let mut mask = self.best_mask;
        while mask != 0 {
            let v = mask.trailing_zeros() as usize;
            mask &= !(1_u32 << v);
            out.push(v);
        }
        out
    }
}

fn solve_exact_component(comp: &[usize], nodes: &[MwisNode], adj: &[Vec<usize>]) -> Vec<usize> {
    let k = comp.len();
    let mut local_of = vec![usize::MAX; nodes.len()];
    let mut weights = [0_u64; MAX_EXACT_COMPONENT];
    for (local, &orig) in comp.iter().enumerate() {
        local_of[orig] = local;
        weights[local] = nodes[orig].weight;
    }
    let mut bit_adj = [0_u32; MAX_EXACT_COMPONENT];
    for (local, &orig) in comp.iter().enumerate() {
        let mut mask = 0_u32;
        for &nbr in &adj[orig] {
            let nbr_local = local_of[nbr];
            if nbr_local != usize::MAX {
                mask |= 1_u32 << nbr_local;
            }
        }
        bit_adj[local] = mask;
    }
    let mut state = ExactState { weights, adj: bit_adj, k, best_mask: 0, best_weight: 0 };
    state.run()
}

/// Deterministic fallback used only when a single connected component exceeds 32 vertices.
/// Selects lowest induced degree first, then highest weight, then lowest key.
fn solve_greedy_component(comp: &[usize], nodes: &[MwisNode], adj: &[Vec<usize>]) -> Vec<usize> {
    let k = comp.len();
    let mut local_of = vec![usize::MAX; nodes.len()];
    for (local, &orig) in comp.iter().enumerate() {
        local_of[orig] = local;
    }
    let mut alive = vec![true; k];
    let mut chosen = Vec::new();
    loop {
        let pick = (0..k)
            .filter(|&local| alive[local])
            .min_by_key(|&local| {
                let orig = comp[local];
                let deg = adj[orig]
                    .iter()
                    .filter(|&&nbr| {
                        let nl = local_of[nbr];
                        nl != usize::MAX && alive[nl]
                    })
                    .count();
                (deg, Reverse(nodes[orig].weight), nodes[orig].key)
            });
        let Some(local) = pick else {
            break;
        };
        chosen.push(local);
        alive[local] = false;
        for &nbr in &adj[comp[local]] {
            let nl = local_of[nbr];
            if nl != usize::MAX {
                alive[nl] = false;
            }
        }
    }
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nodes(pairs: &[(u64, u64)]) -> Vec<MwisNode> {
        pairs.iter().map(|&(key, weight)| MwisNode { key, weight }).collect()
    }

    #[test]
    fn classic_hub_counterexample_beats_weight_greedy() {
        // Hub PR 1 (w=10) conflicts with disjoint PR 2 (w=8) and PR 3 (w=8).
        let graph = nodes(&[(1, 10), (2, 8), (3, 8)]);
        let edges = [(0, 1), (0, 2)];
        let sol = solve(&graph, &edges);
        assert_eq!(sol.selected, vec![1, 2]);
        assert_eq!(sol.total_weight, 16);
        assert_eq!(sol.components_solved, 1);
        assert!(!sol.used_greedy_fallback);
    }

    #[test]
    fn tie_breaking_prefers_higher_weight_then_lower_key() {
        // Equal total weight 10: {PR 1 (w=6), PR 4 (w=4)} vs {PR 2 (w=5), PR 3 (w=5)}.
        let graph = nodes(&[(1, 6), (2, 5), (3, 5), (4, 4)]);
        let edges = [(0, 1), (0, 2), (3, 1), (3, 2)];
        let sol = solve(&graph, &edges);
        assert_eq!(sol.selected, vec![0, 3]);
        assert_eq!(sol.total_weight, 10);

        // Identical weights: lower PR key wins deterministically regardless of input order.
        let equal_a = nodes(&[(20, 7), (10, 7)]);
        let equal_b = nodes(&[(10, 7), (20, 7)]);
        let sol_a = solve(&equal_a, &[(0, 1)]);
        let sol_b = solve(&equal_b, &[(0, 1)]);
        assert_eq!(equal_a[sol_a.selected[0]].key, 10);
        assert_eq!(equal_b[sol_b.selected[0]].key, 10);
    }

    #[test]
    fn disconnected_components_decompose_beyond_single_component_bound() {
        // 30 disjoint triangles (90 nodes >> 32) solve EXACTLY in 30 components of size 3.
        let mut graph = Vec::new();
        let mut edges = Vec::new();
        let mut expected = Vec::new();
        for group in 0..30_u64 {
            let base = (group * 3) as usize;
            graph.push(MwisNode { key: group * 10 + 1, weight: 5 });
            graph.push(MwisNode { key: group * 10 + 2, weight: 9 });
            graph.push(MwisNode { key: group * 10 + 3, weight: 4 });
            edges.extend([(base, base + 1), (base + 1, base + 2), (base, base + 2)]);
            expected.push(base + 1);
        }
        let sol = solve(&graph, &edges);
        assert_eq!(sol.selected, expected);
        assert_eq!(sol.total_weight, 30 * 9);
        assert_eq!(sol.components_solved, 30);
        assert!(!sol.used_greedy_fallback);
    }

    #[test]
    fn component_over_bound_uses_deterministic_greedy_fallback() {
        // Single connected path of 34 equal-weight nodes (> 32) triggers greedy fallback.
        let graph: Vec<MwisNode> = (0..34).map(|i| MwisNode { key: i + 1, weight: 10 }).collect();
        let edges: Vec<(usize, usize)> = (0..33).map(|i| (i, i + 1)).collect();
        let sol = solve(&graph, &edges);
        assert!(sol.used_greedy_fallback);
        assert_eq!(sol.components_solved, 1);
        // Must remain a valid independent set.
        for &(u, v) in &edges {
            assert!(!(sol.selected.contains(&u) && sol.selected.contains(&v)));
        }
        assert!(sol.selected.len() >= 16);
    }

    #[test]
    fn slice_weight_prioritizes_cardinality_then_strict_priority_order() {
        assert!(slice_weight(0) > slice_weight(1));
        assert!(slice_weight(u32::MAX - 1) > slice_weight(u32::MAX));
        let max_slices = super::super::MAX_TRAIN_SLICES as u64;
        assert!(max_slices.checked_mul(slice_weight(0)).is_some());
        assert!((max_slices - 1) * slice_weight(0) < max_slices * slice_weight(u32::MAX));
    }

    #[test]
    fn k_3_4_four_lowest_priority_slices_strictly_beat_three_highest_priority_slices() {
        // Complete bipartite graph K_{3,4}: 3 priority-0 slices vs 4 priority-u32::MAX slices.
        let mut graph = Vec::new();
        for pr in 1..=3_u64 {
            graph.push(MwisNode { key: pr, weight: slice_weight(0) });
        }
        for pr in 4..=7_u64 {
            graph.push(MwisNode { key: pr, weight: slice_weight(u32::MAX) });
        }
        let mut edges = Vec::new();
        for left in 0..3 {
            for right in 3..7 {
                edges.push((left, right));
            }
        }
        let sol = solve(&graph, &edges);
        assert_eq!(sol.selected, vec![3, 4, 5, 6]);
        assert!(sol.total_weight > u128::from(slice_weight(0)) * 3);
        assert_eq!(sol.total_weight, u128::from(slice_weight(u32::MAX)) * 4);
        assert_eq!(sol.components_solved, 1);
        assert!(!sol.used_greedy_fallback);
    }

    #[test]
    fn exact_mwis_handles_full_32_node_component() {
        // Complete graph K_32: clique-cover upper bound solves it exactly with no bit shift overflow.
        let graph: Vec<MwisNode> =
            (0..32_u64).map(|i| MwisNode { key: i + 1, weight: if i == 17 { 99 } else { 10 } }).collect();
        let mut edges = Vec::new();
        for i in 0..32 {
            for j in (i + 1)..32 {
                edges.push((i, j));
            }
        }
        let sol = solve(&graph, &edges);
        assert!(!sol.used_greedy_fallback);
        assert_eq!(sol.components_solved, 1);
        assert_eq!(sol.selected, vec![17]);
        assert_eq!(sol.total_weight, 99);
    }
}
