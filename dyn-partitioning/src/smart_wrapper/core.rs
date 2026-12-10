//! A wrapper developped on top of `smartnode` to extend and simulate
//! the behavior of SmartNode rebalancing

use super::models::*;
use smartnode::network::Network;

#[derive(Debug)]
pub struct DynSmart {
    /// Chord routing + data storage
    pub(super) net: Network,
    /// The strategy used for SmartNode rebalancing
    pub(super) strategy: SmartStrategy,
    /// Closed key interval owned by each node, indexed like `net.nodes`, moedelize the ownership.
    /// The `bounds[i].upper` could be equal to `bounds[i+1].lower`, so the bounds are always : `[k_lower, k_upper]`.
    /// More over `sync_ring()` set `net.nodes[i].node_id = bounds[i].upper`.
    pub(super) bounds: Vec<KeyBound>,
    /// Smallest / largest key ingested so far (`None` before the first segment).
    pub(super) observed: Option<KeyBound>,
    /// Migrations for each round
    pub(super) migrations: Vec<Vec<Migration>>,
    /// State of each node, indexed such as `net.nodes`
    pub(super) meta: Vec<NodeMeta>,
    /// Incremented at each rebalancing (log timestamp)
    pub(super) epoch: u64,
    /// True if there is nodes who migrate their bound since the last `sync_ring()`
    pub(super) fingers_stale: bool,
}

impl DynSmart {
    pub fn new(num_nodes: usize, m: usize, tail_bits: u8, strategy: SmartStrategy) -> Self {
        let num_nodes = num_nodes.max(2);
        let mut net = Network::new(num_nodes, m, tail_bits);

        for (index, node) in net.nodes.iter_mut().enumerate() {
            let pred_idx = if index == 0 { num_nodes - 1 } else { index - 1 };
            node.predecessor = Some(pred_idx);
        }

        let ring = Self::key_max_of(m) as u128 + 1;
        let step = ring / num_nodes as u128;
        let bounds: Vec<KeyBound> = (0..num_nodes)
            .map(|index| KeyBound {
                lower: (index as u128 * step) as u64,
                upper: ((index + 1) as u128 * step - 1) as u64,
            })
            .collect();

        let mut dyn_smart = Self {
            net,
            strategy,
            bounds,
            observed: None,
            migrations: Vec::new(),
            meta: vec![NodeMeta::default(); num_nodes],
            epoch: 0,
            fingers_stale: true,
        };

        dyn_smart.sync_ring();
        debug_assert!(dyn_smart.bounds_are_valid());
        dyn_smart
    }

    /// Exact `(count, min_key, max_key)` of a node, the same triple as `SmartDirect::stats_of_bucket`
    /// (`Node::stats_range` returns BUCKET STARTS, so its max can be lower than the real max key).
    /// Buckets are aligned blocks of keys, so the extremes are in the first / last bucket only.
    pub fn node_stats(&self, index: usize) -> (u64, Option<u64>, Option<u64>) {
        let storage = &self.net.nodes[index].storage;
        let min = storage
            .first_key_value()
            .and_then(|(_, bucket)| bucket.iter().map(|segment| segment.sfc_key).min());
        let max = storage
            .last_key_value()
            .and_then(|(_, bucket)| bucket.iter().map(|segment| segment.sfc_key).max());
        let count = storage
            .values()
            .into_iter()
            .map(|val| val.len() as u64)
            .sum::<u64>();
        (count, min, max)
    }

    pub(super) fn key_max_of(m: usize) -> u64 {
        if m >= 64 { u64::MAX } else { (1u64 << m) - 1 }
    }
}
