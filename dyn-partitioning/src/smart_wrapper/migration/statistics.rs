//! Loads setter, log of the round, hotspot thresholds and report.

use rayon::prelude::*;

use super::{
    core::MigrationReport,
    flows::{Applied, min_len},
};
use crate::smart_wrapper::{
    core::DynSmart,
    models::{Migration, MigrationParams},
};

impl DynSmart {
    /// Setter of the loads. They are not stored: `get_loads()` reads the last closed round of `meta`,
    /// so setting them means closing that round again (`update_node_meta` with the strategy's
    /// statistics). The last round is replaced, not appended; if no round was closed yet one is opened.
    /// Hence the breach streak is recomputed from the round before: it restarts for the nodes that
    /// are no longer over Lhigh.
    pub(in crate::smart_wrapper) fn set_loads(&mut self, high_ratio: f64, loads: Vec<u64>) {
        debug_assert_eq!(loads.len(), self.meta.len());
        if self.meta.iter().any(|meta| !meta.objects_count.is_empty()) {
            for meta in self.meta.iter_mut() {
                meta.objects_count.pop();
                meta.l_imb.pop();
                meta.breach_streak.pop();
            }
        }
        self.update_node_meta(high_ratio, loads);
    }

    /// Sync the ring, log the round and build the report.
    pub(super) fn finish_rebalance(
        &mut self,
        params: &MigrationParams,
        loads_before: Vec<u64>,
        loads_after: Vec<u64>,
        applied: Applied,
        neighs: Option<usize>,
    ) -> MigrationReport {
        let Applied {
            migrations,
            relocated,
            cuts,
        } = applied;

        let triggered = !migrations.is_empty();
        let objects_moved = migrations.iter().map(|migration| migration.cost).sum();
        // by cut index: on a ring of 2 nodes both cuts join the same pair of nodes
        let cuts_moved = cuts.len();
        let count = migrations.len();

        if triggered {
            self.sync_ring();
            self.epoch += 1;
            self.current_round_slot().extend(migrations);
            self.set_loads(params.high_ratio, loads_after.clone());
        }

        MigrationReport {
            triggered,
            migrations: count,
            cuts_moved,
            objects_moved,
            objects_relocated: relocated,
            unresolved: Self::hotspots(&loads_after, params, neighs),
            loads_before,
            loads_after,
        }
    }

    /// `self.migrations` has one slot per closed round of `meta`, whatever calls `ingest` /
    /// `insert_routed` did or did not create. Returns the slot of the current (last) round.
    pub(super) fn current_round_slot(&mut self) -> &mut Vec<Migration> {
        let rounds = self.meta.first().map_or(0, |meta| meta.objects_count.len());
        let slot = rounds.max(1) - 1;

        if self.migrations.len() <= slot {
            self.migrations.resize_with(slot + 1, Vec::new);
        }
        &mut self.migrations[slot]
    }

    #[inline]
    pub(super) fn align_migration_slots(&mut self) {
        let _ = self.current_round_slot();
    }

    /// Nodes over Lhigh (global mean, or the mean of the key window for `Neighbors`).
    pub(super) fn hotspots(
        loads: &[u64],
        params: &MigrationParams,
        neighs: Option<usize>,
    ) -> Vec<usize> {
        let global = neighs
            .is_none()
            .then(|| Self::global_l_high(loads, params.high_ratio));

        (0..loads.len())
            .filter(|&index| {
                let l_high = match (global, neighs) {
                    (Some(l_high), _) => l_high,
                    (None, Some(neighbors)) => {
                        Self::window_l_high(loads, index, neighbors, params.high_ratio).0
                    }
                    (None, None) => unreachable!("`global` is set when there is no window"),
                };
                loads[index] > l_high
            })
            .collect()
    }

    /// A hotspot is treated only if its breach streak (last closed round) is long enough.
    pub(super) fn is_hotspot(&self, index: usize, min_streak: u8) -> bool {
        self.meta[index]
            .breach_streak
            .last()
            .copied()
            .flatten()
            .is_some_and(|streak| streak >= min_streak)
    }

    #[inline]
    pub(super) fn global_l_high(loads: &[u64], high_ratio: f64) -> u64 {
        let mean = loads.iter().sum::<u64>() as f64 / loads.len() as f64;
        (mean * high_ratio).ceil() as u64
    }

    /// `(Lhigh, mean, first, len)` of the ring window of `index` (`len` nodes from `first`).
    pub(super) fn window_l_high(
        loads: &[u64],
        index: usize,
        neighs: usize,
        high_ratio: f64,
    ) -> (u64, f64, usize, usize) {
        let num_nodes = loads.len();
        let (first, len) = Self::key_window(index, num_nodes, neighs);
        let total: u64 = (0..len).map(|step| loads[(first + step) % num_nodes]).sum();
        let mean = total as f64 / len as f64;
        ((mean * high_ratio).ceil() as u64, mean, first, len)
    }

    #[inline]
    /// Window of a node on the ring: `(first, len)`, the `neighs` predecessors, the node and its
    /// `neighs` successors, across the edge `n-1 -> 0` if needed. When it would cover the ring
    /// (`2 * neighs + 1 >= n`) it is the whole ring `(0, n)` (the caller picks where it starts).
    pub(super) fn key_window(index: usize, num_nodes: usize, neighs: usize) -> (usize, usize) {
        if neighs.saturating_mul(2).saturating_add(1) >= num_nodes {
            return (0, num_nodes);
        }
        ((index + num_nodes - neighs) % num_nodes, 2 * neighs + 1)
    }

    /// Sorted clockwise positions (unrolled frame from `bounds[first].lower`, see `frame_starts`)
    /// of the objects stored by the `len` nodes from `first`: the key order of the window, even
    /// when it crosses key 0.
    ///
    /// The positions of a node never pass those of the next one (an arc starts where the previous one
    /// ends, or on its last key), so each node is sorted on its own, in parallel, and the window is
    /// their concatenation. `loads` only tells how big the job is (small windows stay on this thread).
    pub(super) fn ring_positions(&self, loads: &[u64], first: usize, len: usize) -> Vec<i128> {
        let num_nodes = self.bounds.len();
        let starts = self.frame_starts(first, len);

        let objects: u64 = (0..len).map(|step| loads[(first + step) % num_nodes]).sum();
        let per_node: Vec<Vec<i128>> = (0..len)
            .into_par_iter()
            .with_min_len(min_len(objects as usize))
            .map(|step| {
                let index = (first + step) % num_nodes;
                let mut positions: Vec<i128> = self.net.nodes[index]
                    .storage
                    .values()
                    .flatten()
                    .map(|segment| self.frame_position(index, starts[step], segment.sfc_key))
                    .collect();
                positions.par_sort_unstable();
                positions
            })
            .collect();

        let mut positions = Vec::with_capacity(per_node.iter().map(Vec::len).sum());
        for node_positions in per_node {
            positions.extend(node_positions);
        }
        positions
    }
}
