//! The strategies. Each one only decides the new number of objects of the nodes.

use super::apply::Applied;
use crate::smart_wrapper::{core::DynSmart, models::MigrationParams};

impl DynSmart {
    /// `SuccessorOnly` : forward sweep in key order with cascade. A hotspot keeps Lhigh objects and
    /// gives the rest (its tail) to its key successor, which may become a hotspot and spill in turn.
    /// The last node has no successor : it can stay over Lhigh.
    pub(super) fn plan_successor_only(&self, loads: &[u64], params: &MigrationParams) -> Vec<u64> {
        let l_high = Self::global_l_high(loads, params.high_ratio);
        let mut counts = loads.to_vec();
        let mut received = 0u64;

        for index in 0..counts.len() - 1 {
            // a node that just received objects is treated even if its own streak is too short
            let eligible = received > 0 || self.streak_ok(index, params.min_streak);
            if counts[index] > l_high && eligible {
                let excess = counts[index] - l_high;
                counts[index] = l_high;
                counts[index + 1] += excess;
                received = excess;
            } else {
                received = 0;
            }
        }
        counts
    }

    /// `Global`: equi-depth counts (T/N per node, remainder spread) as soon as one hotspot has to be
    /// treated, `None` otherwise. The ideal bounds follow from the key distribution of the objects.
    pub(super) fn plan_global(&self, loads: &[u64], params: &MigrationParams) -> Option<Vec<u64>> {
        let l_high = Self::global_l_high(loads, params.high_ratio);
        let triggered = (0..loads.len())
            .any(|index| loads[index] > l_high && self.streak_ok(index, params.min_streak));

        if !triggered {
            return None;
        }

        let total: u128 = loads.iter().map(|&load| load as u128).sum();
        let num_nodes = self.net.nodes.len() as u128;
        Some(
            (0..num_nodes)
                .map(|index| (total * (index + 1) / num_nodes - total * index / num_nodes) as u64)
                .collect(),
        )
    }

    /// `Neighbors(k)`: for each hotspot (key order), run the SmartNode sweep of `SmartDirect::finalize`
    /// on its window and apply the result at once, so that the next hotspot sees the new loads.
    pub(super) fn migrate_neighbors(
        &mut self,
        loads: &mut [u64],
        params: &MigrationParams,
        neighs: usize,
    ) -> Applied {
        let mut applied = Applied::default();

        for index in 0..loads.len() {
            let (l_high, mean, first, last) =
                Self::window_l_high(loads, index, neighs, params.high_ratio);
            if loads[index] <= l_high || !self.streak_ok(index, params.min_streak) {
                continue;
            }
            let low = ((mean * params.low_ratio).floor() as u64).max(1);

            let keys = self.sorted_keys(first, last);
            let window_counts = smartnode_sweep(&keys, last - first + 1, low, l_high);
            if window_counts[..] == loads[first..=last] {
                continue;
            }

            let mut counts = loads.to_vec();
            counts[first..=last].copy_from_slice(&window_counts);
            applied.merge(self.apply_counts(loads, &counts));
        }
        applied
    }

    /// `SuccessorPredecessor(percent_succ, percent_pred)` : every hotspot migrate part of its excess
    /// (load - mean) to its key successor and another one to its key predecessor, in one step (no
    /// cascade: a neighbour that ends up over Lhigh is treated by the next rebalancing).
    pub(super) fn migrate_both(
        &mut self,
        loads: &mut [u64],
        percent_succ: f64,
        percent_pred: f64,
        params: &MigrationParams,
    ) -> Applied {
        let counts = self.plan_both(loads, percent_succ, percent_pred, params);
        self.apply_counts(loads, &counts)
    }

    /// Compute count for `SuccessorPredecessor` strategy as follow :
    ///  - Hotspot = over Lhigh (global mean) and breach streak long enough (like the other strategies),
    ///  - The shares are `(percent_succ, percent_pred)` of the excess, clamped to [0, 1] and scaled
    ///    down if they sum to more than 1; the first node (no predecessor) gives everything to its
    ///    successor, the last node (no successor) everything to its predecessor,
    ///  - The flow across a cut is `to_succ[i] - to_pred[i + 1]` : positive goes `i -> i + 1`,
    ///    negative goes `i + 1 -> i`. A node that is not a hotspot never migrate anything.
    pub(super) fn plan_both(
        &self,
        loads: &[u64],
        percent_succ: f64,
        percent_pred: f64,
        params: &MigrationParams,
    ) -> Vec<u64> {
        let num_nodes = loads.len();
        let mean = loads.iter().sum::<u64>() as f64 / num_nodes as f64;
        let l_high = Self::global_l_high(loads, params.high_ratio);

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
        for index in 0..num_nodes {
            if loads[index] <= l_high || !self.streak_ok(index, params.min_streak) {
                continue;
            }

            let excess = (loads[index] as f64 - mean).max(0.0);
            let (succ, pred) = if index == 0 {
                (1.0, 0.0)
            } else if index == num_nodes - 1 {
                (0.0, 1.0)
            } else {
                (percent_succ, percent_pred)
            };

            to_succ[index] = (excess * succ).floor() as u64;
            to_pred[index] = (excess * pred).floor() as u64;
        }

        let mut delta = vec![0i128; num_nodes];
        for cut in 0..num_nodes - 1 {
            let flow = to_succ[cut] as i128 - to_pred[cut + 1] as i128;
            delta[cut] -= flow;
            delta[cut + 1] += flow;
        }

        loads
            .iter()
            .zip(&delta)
            .map(|(&load, &shift)| {
                u64::try_from(load as i128 + shift)
                    .expect("a node never migrate more than its excess")
            })
            .collect()
    }
}

/// Port of the sweep of `SmartDirect::finalize`, counts only: given the sorted
/// keys, the number of nodes and the band `[low, high]`, how many objects each node receives.
/// Same branches, including their limits: a node closes right after the first run that fits once
/// `low` is reached, a run is cut at `high`, and what is left once all the nodes are used goes to the
/// last node (it can exceed `high`, and the last nodes can stay under `low`).
pub(super) fn smartnode_sweep(keys: &[u64], num_nodes: usize, low: u64, high: u64) -> Vec<u64> {
    let mut counts = vec![0u64; num_nodes];
    let (mut node, mut acc) = (0usize, 0u64);

    let mut index = 0;
    while index < keys.len() {
        let key = keys[index];
        let mut index_neigh = index + 1;

        while index_neigh < keys.len() && keys[index_neigh] == key {
            index_neigh += 1;
        }
        let mut remain = (index_neigh - index) as u64; // run of identical keys

        while remain > 0 {
            if node >= num_nodes {
                counts[num_nodes - 1] += remain; // nodes exhausted: everything goes to the last one
                break;
            }

            if acc < low {
                let cap = high.saturating_sub(acc);

                if cap == 0 {
                    node += 1;
                    acc = 0;
                    continue;
                }

                let take = cap.min(remain);
                counts[node] += take;
                acc += take;
                remain -= take;

                if remain > 0 && acc >= high {
                    node += 1;
                    acc = 0;
                }
            } else if acc + remain <= high {
                counts[node] += remain; // eat the whole run, then close the node
                remain = 0;
                node += 1;
                acc = 0;
            } else {
                let take = high.saturating_sub(acc).max(1).min(remain); // cut the run at `high`
                counts[node] += take;
                remain -= take;
                node += 1;
                acc = 0;
            }
        }
        index = index_neigh;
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
            let (low_ratio, high_ratio) =
                [(0.99, 1.05), (0.9, 1.1), (0.5, 1.5), (1.0, 1.0)][rng.next(4) as usize];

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

            let mut direct = SmartDirect::new(n, 16, 2);
            for (i, &key) in keys.iter().enumerate() {
                direct.insert(0, seg(key, i as u32));
            }
            direct.finalize(params.low_ratio, params.high_ratio);
            let expected: Vec<(u64, Option<u64>, Option<u64>)> = direct
                .node_distribution_rows()
                .iter()
                .map(|row| (row.2 as u64, row.3, row.4))
                .collect();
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
}
