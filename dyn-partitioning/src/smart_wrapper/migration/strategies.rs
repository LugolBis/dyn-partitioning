//! The strategies. Each one decides the flows of objects across the cuts of the ring (`apply`).

use std::iter::Peekable;

use smartnode::node::Segment;

use super::flows::{Applied, cheapest_circulation, flows_from_counts};
use crate::smart_wrapper::{core::DynSmart, models::MigrationParams};

/// The runs of equal keys of objects stored by buckets, for ranks asked in increasing order: one
/// pass over the buckets, only the ones that hold an asked rank are sorted.
struct RunCursor<'a, I: Iterator<Item = &'a Vec<Segment>>> {
    buckets: Peekable<I>,
    bucket: &'a [Segment],
    /// Rank of the first object of `bucket`.
    base: usize,
    /// Sorted keys of `bucket`, empty until needed.
    keys: Vec<u64>,
    /// End of the last run found.
    end: usize,
}

impl<'a, I: Iterator<Item = &'a Vec<Segment>>> RunCursor<'a, I> {
    /// `buckets` in key order (a block of keys cut across two nodes comes twice, in a row).
    fn new(buckets: I) -> Self {
        Self {
            buckets: buckets.peekable(),
            bucket: &[],
            base: 0,
            keys: Vec::new(),
            end: 0,
        }
    }

    /// Number of objects whose key is `<=` the one of the object of rank `rank`.
    /// `rank` must be below the number of objects and never decrease from one call to the next.
    fn run_end(&mut self, rank: usize) -> usize {
        if rank < self.end {
            // Same run as the last one
            return self.end;
        }

        while rank >= self.base + self.bucket.len() {
            self.step();
        }
        self.sort_keys();
        let key = self.keys[rank - self.base];

        loop {
            let within = self.keys.partition_point(|&other| other <= key);
            // the run goes on if the rest of the block, on the next node, holds `key` too
            let goes_on = within == self.keys.len()
                && self
                    .buckets
                    .peek()
                    .is_some_and(|next| next.iter().any(|object| object.sfc_key == key));
            if !goes_on {
                self.end = self.base + within;
                return self.end;
            }
            self.step();
            self.sort_keys();
        }
    }

    fn step(&mut self) {
        self.base += self.bucket.len();
        self.bucket = self
            .buckets
            .next()
            .expect("rank outside the stored objects");
        self.keys.clear();
    }

    fn sort_keys(&mut self) {
        if self.keys.is_empty() {
            self.keys
                .extend(self.bucket.iter().map(|object| object.sfc_key));
            self.keys.sort_unstable();
        }
    }
}

impl DynSmart {
    /// `SuccessorOnly`: SmartNode as `SmartDirect::finalize` does it, on the objects stored now. As
    /// soon as one hotspot has to be treated, the nodes are filled again in key order with the band
    /// `[Llow, Lhigh]` of the global mean (see `smartnode_counts`): what a node cannot hold goes to
    /// its successor, a node that does not reach Llow takes from it, and the last node keeps what is
    /// left (nothing goes round the ring to node 0). Returns the flows, `None` without a hotspot.
    pub(super) fn plan_successor_only(
        &self,
        loads: &[u64],
        params: &MigrationParams,
    ) -> Option<Vec<i128>> {
        if !(0..loads.len()).any(|index| self.is_hotspot(index, params.min_streak)) {
            return None;
        }
        // The cut n-1 -> 0 never moves here, so node order is key order
        assert!(
            self.origin == 0 && !self.bounds[0].is_wrapped(),
            "SuccessorOnly needs the cut n-1 -> 0 at the end of the key ring"
        );

        let total: u64 = loads.iter().sum();
        let mean = total as f64 / loads.len() as f64;
        let low = ((mean * params.low_ratio).floor() as u64).max(1);
        let high = Self::global_l_high(loads, params.high_ratio);

        // The keys are read where they are stored, bucket by bucket: nothing is gathered
        let mut runs = RunCursor::new(self.net.nodes.iter().flat_map(|node| node.storage.values()));
        let counts = smartnode_counts(total as usize, loads.len(), low, high, |rank| {
            runs.run_end(rank)
        });
        Some(flows_from_counts(loads, &counts))
    }

    /// `Global`: equi-depth counts (T/N per node, remainder spread) as soon as one hotspot has to be
    /// treated, `None` otherwise. The ideal bounds follow from the key distribution of the objects.
    /// On the ring the counts do not fix where the layout starts: the flows are the cheapest ones
    /// (`cheapest_circulation`), so the cut `n-1 -> 0` moves like any other.
    pub(super) fn plan_global(&self, loads: &[u64], params: &MigrationParams) -> Option<Vec<i128>> {
        let triggered = (0..loads.len()).any(|index| self.is_hotspot(index, params.min_streak));

        if !triggered {
            return None;
        }

        let total: u128 = loads.iter().map(|&load| load as u128).sum();
        let num_nodes = self.net.nodes.len() as u128;
        let counts: Vec<u64> = (0..num_nodes)
            .map(|index| (total * (index + 1) / num_nodes - total * index / num_nodes) as u64)
            .collect();
        Some(cheapest_circulation(&flows_from_counts(loads, &counts)))
    }

    /// `Neighbors(k)`: for each hotspot (ring order), run the SmartNode sweep of
    /// `SmartDirect::finalize` on its window (the `k` predecessors and `k` successors on the ring,
    /// across the edge `n-1 -> 0` if needed) and apply the result at once, so that the next hotspot
    /// sees the new loads. The outer cuts of the window do not move. A window that covers the
    /// ring (`2k + 1 >= n`) starts at the origin (owner of key 0), like `SmartDirect` on the key line.
    pub(super) fn migrate_neighbors(
        &mut self,
        loads: &mut [u64],
        params: &MigrationParams,
        neighs: usize,
    ) -> Applied {
        let num_nodes = loads.len();
        let mut applied = Applied::default();

        for index in 0..num_nodes {
            let (l_high, mean, first, len) =
                Self::window_l_high(loads, index, neighs, params.high_ratio);
            if !self.is_hotspot(index, params.min_streak) {
                continue;
            }
            let first = if len == num_nodes { self.origin } else { first };
            let low = ((mean * params.low_ratio).floor() as u64).max(1);

            let window: Vec<usize> = (0..len).map(|step| (first + step) % num_nodes).collect();
            let old: Vec<u64> = window.iter().map(|&node| loads[node]).collect();
            let positions = self.ring_positions(loads, first, len);
            let window_counts = smartnode_sweep(&positions, len, low, l_high);
            if window_counts == old {
                continue;
            }

            // flows across the cuts inside the window; the outer ones stay still
            let mut flows = vec![0i128; num_nodes];
            let inner = flows_from_counts(&old, &window_counts);
            for (step, flow) in inner.into_iter().enumerate().take(len - 1) {
                flows[window[step]] = flow;
            }
            applied.merge(self.apply_flows(loads, &flows));
        }
        applied
    }

    /// `SuccessorPredecessor(percent_succ, percent_pred)` : every hotspot migrate part of its excess
    /// (load - mean) to its ring successor and another one to its ring predecessor, in one step (no
    /// cascade: a neighbour that ends up over Lhigh is treated by the next rebalancing).
    pub(super) fn migrate_both(
        &mut self,
        loads: &mut [u64],
        percent_succ: f64,
        percent_pred: f64,
        params: &MigrationParams,
    ) -> Applied {
        let flows = self.plan_both(loads, percent_succ, percent_pred, params);
        self.apply_flows(loads, &flows)
    }

    /// Flows of the `SuccessorPredecessor` strategy:
    ///  - Hotspot = over Lhigh (global mean) and breach streak long enough (like the other strategies),
    ///  - The shares are `(percent_succ, percent_pred)` of the excess, clamped to [0, 1] and scaled
    ///    down if they sum to more than 1. Every node has both neighbours on the ring (the edge
    ///    `n-1 -> 0` is an ordinary edge), so no node is special-cased,
    ///  - The flow across a cut is `to_succ[i] - to_pred[i + 1]` : positive goes `i -> i + 1`,
    ///    negative goes `i + 1 -> i`. A node that is not a hotspot never migrate anything.
    pub(super) fn plan_both(
        &self,
        loads: &[u64],
        percent_succ: f64,
        percent_pred: f64,
        params: &MigrationParams,
    ) -> Vec<i128> {
        let num_nodes = loads.len();

        let fn_clean = |percent: f64| {
            if percent.is_finite() {
                percent.clamp(0.0, 1.0)
            } else {
                0.0
            }
        };
        let (percent_succ, percent_pred) = (fn_clean(percent_succ), fn_clean(percent_pred));
        let scale = (percent_succ + percent_pred).max(1.0);
        let (percent_succ, percent_pred) = (percent_succ / scale, percent_pred / scale);

        let (mut to_succ, mut to_pred) = (vec![0u64; num_nodes], vec![0u64; num_nodes]);
        for (index, meta) in self.meta.iter().enumerate() {
            if !self.is_hotspot(index, params.min_streak) {
                continue;
            }

            let l_imb = meta.l_imb.last().copied().unwrap_or(0.0).max(0.0);
            to_succ[index] = (l_imb * percent_succ).floor() as u64;
            to_pred[index] = (l_imb * percent_pred).floor() as u64;
        }

        let flows: Vec<i128> = (0..num_nodes)
            .map(|cut| to_succ[cut] as i128 - to_pred[(cut + 1) % num_nodes] as i128)
            .collect();
        flows
    }
}

/// Port of the sweep of `SmartDirect::finalize`, counts only: `total` objects sorted by key are dealt
/// to `num_nodes` nodes with the band `[low, high]` (`low >= 1`). A node closes right after the first
/// run of equal keys that fits once `low` is reached, a run is cut at `high`, and what is left once
/// all the nodes are used goes to the last node (it can exceed `high`, and the last nodes can stay
/// under `low`).
///
/// The keys are only seen through `run_end(rank)`, the number of objects whose key is `<=` the one
/// of rank `rank`: the runs that leave a node under `low` are jumped over, so it is called at most
/// twice per node, with ranks that never decrease.
pub(super) fn smartnode_counts(
    total: usize,
    num_nodes: usize,
    low: u64,
    high: u64,
    mut run_end: impl FnMut(usize) -> usize,
) -> Vec<u64> {
    let (low, high) = ((low as usize).max(1), high as usize);
    let mut counts = vec![0u64; num_nodes];
    let mut start = 0;

    for node in 0..num_nodes {
        if start == total {
            break;
        }
        let full = start.saturating_add(high); // rank that gives `high` objects to the node
        let reached = start.saturating_add(low - 1); // rank of the object that brings it to `low`

        let end = if node + 1 == num_nodes {
            total
        } else if reached >= total {
            total.min(full)
        } else {
            let first_end = run_end(reached);

            if first_end > full {
                full // the run is cut at `high`
            } else if first_end == total {
                total
            } else {
                let next_end = run_end(first_end);

                if next_end <= full {
                    next_end // one more whole run, then the node closes
                } else {
                    full.max(first_end + 1) // cut at `high`, `SmartDirect` takes one object at least
                }
            }
        };
        counts[node] = (end - start) as u64;
        start = end;
    }
    counts
}

/// `smartnode_counts` on sorted keys held in a slice (any type: only the runs of equal keys matter,
/// the window passes frame positions).
pub(super) fn smartnode_sweep<T: Copy + Eq>(
    keys: &[T],
    num_nodes: usize,
    low: u64,
    high: u64,
) -> Vec<u64> {
    smartnode_counts(keys.len(), num_nodes, low, high, |rank| {
        let key = keys[rank];
        rank + keys[rank..].partition_point(|&other| other == key)
    })
}

#[cfg(test)]
mod tests {
    use super::super::core::test_utils::*;
    use super::*;
    use crate::smart_wrapper::models::SmartStrategy;
    use smartnode::placement::Placement;
    use smartnode::smart::SmartDirect;

    #[test]
    fn sweep_matches_smartdirect_finalize() {
        let mut rng = Lcg(11);
        for round in 0..500 {
            let p = 1 + rng.next(12) as usize;
            let total = rng.next(700) as usize;
            let key_range = [4u64, 50, 5000][rng.next(3) as usize];
            let hot = rng.next(2) == 0;
            let mut keys: Vec<u64> = (0..total)
                .map(|_| {
                    if hot && rng.next(3) == 0 {
                        7
                    } else {
                        rng.next(key_range)
                    }
                })
                .collect();
            let (low_ratio, high_ratio) = [
                (0.99, 1.05),
                (0.9, 1.1),
                (0.5, 1.5),
                (1.0, 1.0),
                (0.0, 1.0),
                (1.5, 0.5), // inverted band
            ][rng.next(6) as usize];

            let mut direct = SmartDirect::new(p, 16, 2);
            for (i, &key) in keys.iter().enumerate() {
                direct.insert(0, seg(key, i as u32));
            }
            direct.finalize(low_ratio, high_ratio);
            let expected: Vec<u64> = direct
                .node_distribution_rows()
                .iter()
                .map(|row| row.2 as u64)
                .collect();

            keys.sort_unstable();
            let mu = total as f64 / p as f64;
            let low = ((mu * low_ratio).floor() as u64).max(1);
            let high = (mu * high_ratio).ceil() as u64;
            assert_eq!(
                smartnode_sweep(&keys, p, low, high),
                expected,
                "round {round} p={p} total={total}"
            );
        }
    }

    #[test]
    fn neighbors_over_the_whole_ring_is_exactly_smartdirect_finalize() {
        // Neighbors(k >= n - 1): the window of every hotspot is the whole ring, so the result must be
        // the layout `SmartDirect::finalize` builds from the same objects: same counts, same extremes
        let mut rng = Lcg(77);
        let mut checked = 0;
        for _ in 0..200 {
            let n = [2usize, 4, 8][rng.next(3) as usize];
            let mut d = DynSmart::new(n, 8, 2, SmartStrategy::Neighbors(n));
            let mut id = 0;
            let groups = [
                (0, 255, 30 + rng.next(60) as usize),
                (rng.next(200), 255, rng.next(200) as usize),
                (100, 100, rng.next(120) as usize),
            ];
            let all = batch(&mut rng, &groups, &mut id);
            let keys: Vec<u64> = all.iter().map(|s| s.sfc_key).collect();
            d.ingest(1.05, all);

            let params = MigrationParams::default();
            let l_high = DynSmart::global_l_high(&d.get_loads(), params.high_ratio);
            if d.get_loads().iter().all(|&load| load <= l_high) {
                continue; // no hotspot: nothing to compare
            }
            d.rebalance(params);

            let expected = smartdirect(&keys, n, &params);
            let got: Vec<_> = (0..n).map(|i| d.node_stats(i)).collect();
            assert_eq!(got, expected, "n={n}");
            assert_eq!(
                d.get_loads(),
                expected.iter().map(|e| e.0).collect::<Vec<_>>()
            );
            assert_consistent(&d);
            checked += 1;
        }
        assert!(checked > 50, "only {checked} scenarios had a hotspot");
    }

    /// Counts and extreme keys of every node once `SmartDirect` has placed `keys`.
    fn smartdirect(
        keys: &[u64],
        n: usize,
        params: &MigrationParams,
    ) -> Vec<(u64, Option<u64>, Option<u64>)> {
        let mut direct = SmartDirect::new(n, 16, 2);
        for (i, &key) in keys.iter().enumerate() {
            direct.insert(0, seg(key, i as u32));
        }
        direct.finalize(params.low_ratio, params.high_ratio);
        direct
            .node_distribution_rows()
            .iter()
            .map(|row| (row.2 as u64, row.3, row.4))
            .collect()
    }

    #[test]
    fn successor_only_is_smartdirect_finalize_round_after_round() {
        // whatever the previous layout, a rebalancing ends on the one `SmartDirect` builds from all
        // the objects ingested so far: duplicates, shared keys and empty nodes included
        let mut rng = Lcg(123);
        let mut checked = 0;
        for case in 0..300 {
            let n = [2usize, 3, 4, 8, 16][rng.next(5) as usize];
            let (low_ratio, high_ratio) =
                [(0.99, 1.05), (0.95, 1.10), (0.5, 1.5), (1.0, 1.0)][rng.next(4) as usize];
            let params = MigrationParams {
                low_ratio,
                high_ratio,
                min_streak: 0,
            };
            let mut d = DynSmart::new(n, 8, 2, SmartStrategy::SuccessorOnly);
            let (mut id, mut keys) = (0, Vec::new());

            for round in 0..5 {
                let hot = rng.next(200);
                let groups = [
                    (0, 255, rng.next(80) as usize),
                    (hot, hot + rng.next(40), rng.next(250) as usize),
                    (100, 100, rng.next(100) as usize),
                    (240, 255, rng.next(100) as usize),
                    (0, 10, rng.next(100) as usize),
                ];
                let all = batch(&mut rng, &groups, &mut id);
                keys.extend(all.iter().map(|s| s.sfc_key));
                d.ingest(high_ratio, all);

                let l_high = DynSmart::global_l_high(&d.get_loads(), high_ratio);
                let hotspot = d.get_loads().iter().any(|&load| load > l_high);
                let report = d.rebalance(params);
                assert_consistent(&d);
                assert!(!d.bounds.iter().any(|bound| bound.is_wrapped()));
                if !hotspot {
                    assert!(!report.triggered);
                    continue;
                }
                let got: Vec<_> = (0..n).map(|i| d.node_stats(i)).collect();
                assert_eq!(
                    got,
                    smartdirect(&keys, n, &params),
                    "case {case} round {round} n={n} ({low_ratio}, {high_ratio})"
                );
                checked += 1;
            }
            assert_routing_is_right(&d);
        }
        assert!(checked > 500, "only {checked} rounds had a hotspot");
    }
}
