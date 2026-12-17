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
    /// `SuccessorOnly`: SmartNode as `SmartDirect::finalize` does it, on the objects stored now: one
    /// sweep (`plan_sweep`) with the band of the global mean for every node.
    pub(super) fn plan_successor_only(
        &self,
        loads: &[u64],
        params: &MigrationParams,
    ) -> Option<Vec<i128>> {
        let mean = loads.iter().sum::<u64>() as f64 / loads.len() as f64;
        let band = smartnode_band(mean, params);
        self.plan_sweep(loads, params, |_, _| band)
    }

    /// `Neighbors(k)`: the sweep of `SuccessorOnly` where the mean of a node is the one of its window
    /// (its `k` predecessors, itself and its `k` successors on the ring, across `n-1 -> 0` if needed)
    /// instead of the global one. The means are the ones of `loads`, before anything moves.
    ///
    /// With local means the band of node `i` is placed around the rank `mean_0 + ... + mean_i`, not
    /// after the first object of the node: otherwise what the nodes take over their mean adds up, the
    /// last nodes get nothing, a window of empty nodes has a zero mean and never fills again, and the
    /// objects gather on fewer nodes at each round. A window that covers the ring has the global mean:
    /// it is `SuccessorOnly`.
    pub(super) fn plan_neighbors(
        &self,
        loads: &[u64],
        params: &MigrationParams,
        neighs: usize,
    ) -> Option<Vec<i128>> {
        let num_nodes = loads.len();
        if Self::key_window(0, num_nodes, neighs).1 == num_nodes {
            return self.plan_successor_only(loads, params);
        }

        let means = window_means(loads, neighs);
        self.plan_sweep(loads, params, |node, start| {
            anchored_band(means[node], start, params)
        })
    }

    /// As soon as one hotspot has to be treated, the nodes are filled again in key order, with the
    /// band `band(node, start) = (Llow, Lhigh)` (see `smartnode_counts`): what a node cannot hold goes
    /// to its successor, a node that does not reach its Llow takes from it, and the last node keeps
    /// what is left (nothing goes round the ring to node 0). Each cut moves at most once.
    /// Returns the flows, `None` without a hotspot.
    fn plan_sweep(
        &self,
        loads: &[u64],
        params: &MigrationParams,
        band: impl Fn(usize, usize) -> (u64, u64),
    ) -> Option<Vec<i128>> {
        if !(0..loads.len()).any(|index| self.is_hotspot(index, params.min_streak)) {
            return None;
        }
        // The cut n-1 -> 0 never moves here, so node order is key order
        assert!(
            self.origin == 0 && !self.bounds[0].is_wrapped(),
            "the sweep needs the cut n-1 -> 0 at the end of the key ring"
        );

        // The keys are read where they are stored, bucket by bucket: nothing is gathered
        let mut runs = RunCursor::new(self.net.nodes.iter().flat_map(|node| node.storage.values()));
        let total = loads.iter().sum::<u64>() as usize;
        let counts = smartnode_counts(total, loads.len(), band, |rank| runs.run_end(rank));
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

/// `[Llow, Lhigh]` of the SmartNode band around `mean`, as `SmartDirect::finalize` rounds it.
pub(super) fn smartnode_band(mean: f64, params: &MigrationParams) -> (u64, u64) {
    (
        ((mean * params.low_ratio).floor() as u64).max(1),
        (mean * params.high_ratio).ceil() as u64,
    )
}

/// `(mean of the window of the node, sum of the means up to it)` for every node, `neighs` below the
/// size that covers the ring. The windows then have the same size and wrap around, so the last sum is
/// the number of objects.
fn window_means(loads: &[u64], neighs: usize) -> Vec<(f64, f64)> {
    let num_nodes = loads.len();
    let mut cumulated = 0u64;
    (0..num_nodes)
        .map(|node| {
            let (first, len) = DynSmart::key_window(node, num_nodes, neighs);
            let sum: u64 = (0..len).map(|step| loads[(first + step) % num_nodes]).sum();
            cumulated += sum;
            (sum as f64 / len as f64, cumulated as f64 / len as f64)
        })
        .collect()
}

/// SmartNode band of a node that starts at rank `start`, around its ideal last rank: `(mean, ideal)`
/// come from `window_means`, the cut stays in `[ideal - (1 - low) mean, ideal + (high - 1) mean]`.
fn anchored_band((mean, ideal): (f64, f64), start: usize, params: &MigrationParams) -> (u64, u64) {
    let lower = (ideal - mean * (1.0 - params.low_ratio)).floor() as u64;
    let upper = (ideal + mean * (params.high_ratio - 1.0)).ceil() as u64;
    let start = start as u64;
    (
        lower.saturating_sub(start).max(1),
        upper.saturating_sub(start),
    )
}

/// Port of the sweep of `SmartDirect::finalize`, counts only: `total` objects sorted by key are dealt
/// to `num_nodes` nodes. `band(node, start) = (low, high)` bounds what the node takes from rank
/// `start` (`low >= 1`). A node closes right after the first run of equal keys that fits once `low` is
/// reached, a run is cut at `high`, and the last node takes what is left (it can exceed `high`, or stay
/// under `low`).
///
/// The keys are only seen through `run_end(rank)`, the number of objects whose key is `<=` the one
/// of rank `rank`: the runs that leave a node under `low` are jumped over, so it is called at most
/// twice per node, with ranks that never decrease.
pub(super) fn smartnode_counts(
    total: usize,
    num_nodes: usize,
    band: impl Fn(usize, usize) -> (u64, u64),
    mut run_end: impl FnMut(usize) -> usize,
) -> Vec<u64> {
    let mut counts = vec![0u64; num_nodes];
    let mut start = 0;

    for node in 0..num_nodes {
        if start == total {
            break;
        }
        let (low, high) = band(node, start);
        let (low, high) = ((low as usize).max(1), high as usize);
        let full = start.saturating_add(high); // rank that gives `high` objects to the node
        let reached = start.saturating_add(low - 1); // rank of the object that brings it to `low`

        let end = if node + 1 == num_nodes {
            total
        } else if low > high || reached >= total {
            total.min(full) // the node is full, or out of objects, before it reaches `low`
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

#[cfg(test)]
mod tests {
    use super::super::core::test_utils::*;
    use super::*;
    use crate::smart_wrapper::models::SmartStrategy;
    use smartnode::placement::Placement;
    use smartnode::smart::SmartDirect;

    /// `smartnode_counts` with one band for all the nodes, on sorted keys.
    fn smartnode_sweep(keys: &[u64], num_nodes: usize, low: u64, high: u64) -> Vec<u64> {
        smartnode_counts(
            keys.len(),
            num_nodes,
            |_, _| (low, high),
            |rank| rank + keys[rank..].partition_point(|&key| key == keys[rank]),
        )
    }

    /// The loop of `SmartDirect::finalize` run object by object, with the band `band(node, start)`.
    fn run_by_run(
        keys: &[u64],
        num_nodes: usize,
        band: impl Fn(usize, usize) -> (u64, u64),
    ) -> Vec<u64> {
        let mut counts = vec![0u64; num_nodes];
        let (mut node, mut acc) = (0usize, 0u64);

        for run in keys.chunk_by(|a, b| a == b) {
            let mut remain = run.len() as u64;
            while remain > 0 {
                if node >= num_nodes {
                    counts[num_nodes - 1] += remain;
                    break;
                }
                let start = counts[..node].iter().sum::<u64>() as usize;
                let (low, high) = band(node, start);
                if acc < low.max(1) {
                    let take = high.saturating_sub(acc).min(remain);
                    counts[node] += take;
                    acc += take;
                    remain -= take;
                    if take == 0 || (remain > 0 && acc >= high) {
                        node += 1;
                        acc = 0;
                    }
                } else {
                    let take = if acc + remain <= high {
                        remain
                    } else {
                        high.saturating_sub(acc).max(1).min(remain)
                    };
                    counts[node] += take;
                    remain -= take;
                    node += 1;
                    acc = 0;
                }
            }
        }
        counts
    }

    #[test]
    fn neighbors_is_one_sweep_with_the_band_of_each_window() {
        let mut rng = Lcg(321);
        let mut checked = 0;
        for case in 0..400 {
            let n = [2usize, 3, 4, 8, 16, 32][rng.next(6) as usize];
            let neighs = rng.next(5) as usize;
            let (low_ratio, high_ratio) =
                [(0.99, 1.05), (0.95, 1.10), (0.5, 1.5), (1.0, 1.0)][rng.next(4) as usize];
            let params = MigrationParams {
                low_ratio,
                high_ratio,
                min_streak: 0,
            };
            let mut d = DynSmart::new(n, 8, 2, SmartStrategy::Neighbors(neighs));
            let (mut id, mut keys) = (0, Vec::new());

            for round in 0..5 {
                let hot = rng.next(200);
                let groups = [
                    (0, 255, rng.next(40) as usize),
                    (hot, hot + rng.next(40), rng.next(250) as usize),
                    (100, 100, rng.next(100) as usize),
                    (240, 255, rng.next(60) as usize),
                ];
                let all = batch(&mut rng, &groups, &mut id);
                keys.extend(all.iter().map(|s| s.sfc_key));
                keys.sort_unstable();
                d.ingest(high_ratio, all);

                // the means, from the loads before anything moves
                let loads = d.get_loads();
                let ring = 2 * neighs + 1 >= n;
                let global = smartnode_band(loads.iter().sum::<u64>() as f64 / n as f64, &params);
                let means = if ring {
                    Vec::new()
                } else {
                    window_means(&loads, neighs)
                };
                let band = |node: usize, start: usize| {
                    if ring {
                        global
                    } else {
                        anchored_band(means[node], start, &params)
                    }
                };
                let before = d.bounds.clone();
                let report = d.rebalance(params);
                assert_consistent(&d);
                assert!(!d.bounds.iter().any(|bound| bound.is_wrapped()));
                // each cut moves at most once, the cut n-1 -> 0 never
                assert_eq!(report.migrations, report.cuts_moved);
                assert!(report.migrations < n, "{} moves", report.migrations);
                if !report.triggered {
                    assert_eq!(d.bounds, before);
                    continue;
                }
                assert_eq!(
                    d.get_loads(),
                    run_by_run(&keys, n, band),
                    "case {case} round {round} n={n} k={neighs} ({low_ratio}, {high_ratio})"
                );
                // whatever the runs, a cut stays next to the cumulated means: nothing adds up
                if !ring {
                    let new = d.get_loads();
                    let (mut cut, mut ideal, mut ceiling) = (0u64, 0.0, 0.0f64);
                    for node in 0..n - 1 {
                        let (first, len) = DynSmart::key_window(node, n, neighs);
                        let sum: u64 = (0..len).map(|step| loads[(first + step) % n]).sum();
                        let mean = sum as f64 / len as f64;
                        ideal += mean;
                        ceiling = ceiling.max((ideal + mean * (high_ratio - 1.0)).ceil() + 1.0);
                        cut += new[node];
                        let floor = (ideal - mean * (1.0 - low_ratio)).floor() - 1.0;
                        assert!(
                            cut as f64 <= ceiling && cut as f64 >= floor.min(keys.len() as f64),
                            "case {case} round {round} node {node}: {cut} for {ideal}"
                        );
                    }
                }
                checked += 1;
            }
            assert_routing_is_right(&d);
        }
        assert!(checked > 500, "only {checked} rounds moved something");
    }

    #[test]
    fn neighbors_does_not_gather_the_objects_on_fewer_nodes() {
        // runs of 25 equal keys and about 100 objects per node: most nodes cut a run at Lhigh, 5 % over
        // their mean. Carried from node to node, this excess empties the end of the ring round after round
        let mut d = DynSmart::new(64, 8, 2, SmartStrategy::Neighbors(2));
        let mut id = 0;
        for round in 0..60 {
            // every key, plus one hot block of keys that goes round the ring
            let hot = (round * 37) % 256;
            let objects = (0..=255u64)
                .chain(hot..(hot + 8).min(256))
                .flat_map(|key| std::iter::repeat_n(key, if round == 0 { 25 } else { 2 }))
                .map(|key| {
                    id += 1;
                    seg(key, id)
                })
                .collect();
            d.ingest(1.05, objects);
            d.rebalance(MigrationParams::default());
            assert_consistent(&d);
        }
        let loads = d.get_loads();
        let empty = loads.iter().filter(|&&load| load == 0).count();
        let mean = loads.iter().sum::<u64>() / 64;
        assert!(
            empty == 0 && loads.iter().all(|&load| load < 2 * mean),
            "mean {mean}, {empty} empty nodes: {loads:?}"
        );
    }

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
        // Neighbors(k >= n - 1): the window of every node is the whole ring, so the result must be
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
