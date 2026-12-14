//! `Placement` for `DynSmart`, plus the read accessors the experiment needs.
//!
//! The trait is what `QueryExecutor`, the CSV exports and the sanity probe talk to. DynSmart is fed
//! by batches (`ingest` + `rebalance`), so `Placement::insert` is not supported.

use std::any::Any;

use smartnode::node::Segment;
use smartnode::placement::{NodeDistRow, NodeRangeRow, PNodeVNodeDetailRow, Placement};

use super::core::DynSmart;
use super::models::{KeyBound, Migration, NodeMeta};

/// Interval given to the query executor for a node that owns none of the ingested keys. It never
/// meets a real key range (keys are < 2^m), so such a node is never visited. Not wrapped.
const EMPTY_RANGE: (u64, u64) = (u64::MAX, u64::MAX);

impl DynSmart {
    /// Closed arc owned by each node (tiles the whole ring, shared keys possible). One of them may
    /// wrap (`lower > upper`): it owns `[lower, key_max] ∪ [0, upper]`.
    pub fn bounds(&self) -> &[KeyBound] {
        &self.bounds
    }

    /// Smallest / largest key ingested so far.
    pub fn observed_extent(&self) -> Option<KeyBound> {
        self.observed
    }

    /// Bound of `index` clamped to the extent of the keys actually ingested (`KeyBound::clamp_to`),
    /// `None` if it owns none of them. It is what `SmartDirect` exposes as its ranges (first lower
    /// bound = smallest data key, last upper bound = largest data key), hence what the node cover
    /// has to be computed on. A wrapped bound whose both sides hold ingested keys stays wrapped.
    pub fn effective_bound(&self, index: usize) -> Option<KeyBound> {
        self.observed
            .and_then(|observed| self.bounds[index].clamp_to(&observed))
    }

    /// Migrations of every round (one slot per round once `rebalance` ran).
    pub fn migration_log(&self) -> &[Vec<Migration>] {
        &self.migrations
    }

    /// Per-node history: one entry per round.
    pub fn node_history(&self) -> &[NodeMeta] {
        &self.meta
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Return `(start, end, wrapped)` of the responsibility interval seen by the query executor.
    fn responsible_range(&self, index: usize) -> (u64, u64, bool) {
        self.effective_bound(index)
            .map_or((EMPTY_RANGE.0, EMPTY_RANGE.1, false), |bound| {
                (bound.lower, bound.upper, bound.is_wrapped())
            })
    }
}

impl Placement for DynSmart {
    fn node_id(&self, idx: usize) -> u64 {
        self.net.nodes[idx].node_id
    }

    fn node_responsible_interval(&self, idx: usize) -> (u64, u64, bool) {
        self.responsible_range(idx)
    }

    fn insert(&mut self, _entry_node: usize, _seg: Segment) -> usize {
        unimplemented!("DynSmart is fed by batches: use `ingest()` then `rebalance()`")
    }

    fn query_range(&self, entry_node: usize, key_range: (u64, u64)) -> (Vec<&Segment>, usize) {
        let hits = DynSmart::query_range_with_nodes(self, entry_node, key_range);
        (
            hits.segments
                .into_iter()
                .map(|(_, segment)| segment)
                .collect(),
            hits.hops,
        )
    }

    fn query_range_with_nodes(
        &self,
        entry_node: usize,
        key_range: (u64, u64),
    ) -> (Vec<(usize, &Segment)>, usize, Vec<usize>) {
        let hits = DynSmart::query_range_with_nodes(self, entry_node, key_range);
        (hits.segments, hits.hops, hits.nodes)
    }

    fn node_distribution_rows(&self) -> Vec<NodeDistRow> {
        (0..self.bounds.len())
            .map(|index| {
                let (count, min, max) = self.node_stats(index);
                (
                    index,
                    self.net.nodes[index].node_id,
                    count as usize,
                    min,
                    max,
                )
            })
            .collect()
    }

    fn print_node_distribution(&self) {
        println!("pnode | node_id | count | min_key | max_key  (first 20 nodes)");
        for (index, id, count, min, max) in self.node_distribution_rows().into_iter().take(20) {
            println!("{index:>5} | {id:>10} | {count:>8} | {min:?} | {max:?}");
        }
    }

    fn export_node_ranges(&self) -> Vec<NodeRangeRow> {
        (0..self.bounds.len())
            .map(|index| {
                let (start, end, wrapped) = self.responsible_range(index);
                let (count, min, max) = self.node_stats(index);
                (
                    index,
                    self.net.nodes[index].node_id,
                    start,
                    end,
                    wrapped,
                    count as usize,
                    min,
                    max,
                )
            })
            .collect()
    }

    fn export_node_data<'a>(&'a self, idx: usize) -> Vec<&'a Segment> {
        self.net.nodes[idx].iter_segments().collect()
    }

    /// One row per node: every node is its own "vnode" (same convention as `SmartDirect`).
    fn export_pnode_vnode_details(&self) -> Vec<PNodeVNodeDetailRow> {
        (0..self.bounds.len())
            .map(|index| {
                let id = self.net.nodes[index].node_id;
                let (start, end, wrapped) = self.responsible_range(index);
                let (count, min, max) = self.node_stats(index);
                (
                    index,
                    id,
                    index,
                    id,
                    start,
                    end,
                    wrapped,
                    count as usize,
                    min,
                    max,
                )
            })
            .collect()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}
