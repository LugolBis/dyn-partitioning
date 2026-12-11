//! Chord routing

use std::ops::Range;

use super::{
    core::DynSmart,
    models::{KeyBound, RangeHits},
};

impl DynSmart {
    /// Indices of the nodes whose bound contains `key`: a non-empty contiguous range,
    /// longer than 1 only when `key` is a shared boundary key. O(log n).
    pub(super) fn candidates(&self, key: u64) -> Range<usize> {
        let num_nodes = self.bounds.len();
        let first = self
            .bounds
            .partition_point(|b| b.upper < key)
            .min(num_nodes - 1);

        debug_assert!(
            self.bounds[first].contains(key),
            "key {key} is outside the tiled key space"
        );
        let len = self.bounds[first..]
            .partition_point(|b| b.lower <= key)
            .max(1);
        first..first + len
    }

    /// Is `key` in `(id(index), id(succ(index))]`, i.e. is the ring successor of `index` the first
    /// node whose id is >= `key`? Ids are sorted, so only the wrap edge (n-1 -> 0) is a real
    /// wrap-around, and there equal ids mean the WHOLE ring (node 0 owns everything up to its id).
    /// On any other edge, equal ids mean an empty interval : `Network::in_interval_open_closed`
    /// answers "full ring" for `a == b`, which sends every lookup to the wrong node.
    #[inline]
    fn in_edge(&self, index: usize, key: u64) -> bool {
        let idx_succ = (index + 1) % self.bounds.len();
        let (lower_key, upper_key) = (self.bounds[index].upper, self.bounds[idx_succ].upper);
        if idx_succ == 0 {
            key > lower_key || key <= upper_key
        } else {
            key > lower_key && key <= upper_key
        }
    }

    /// `(a, b]` on the ring, used for the fingers : empty when `a == b` (no id strictly between).
    #[inline]
    fn in_open_closed(key: u64, lower_key: u64, upper_key: u64) -> bool {
        if lower_key < upper_key {
            key > lower_key && key <= upper_key
        } else if lower_key > upper_key {
            key > lower_key || key <= upper_key
        } else {
            false
        }
    }

    fn closest_preceding_finger(&self, index: usize, key: u64) -> usize {
        let node_id = self.bounds[index].upper;
        for &candidate in self.net.fingers[index].iter().rev() {
            if Self::in_open_closed(self.bounds[candidate].upper, node_id, key.wrapping_sub(1)) {
                return candidate;
            }
        }
        index
    }

    /// Chord lookup from `entry` (equivalent of `Network::find_successor_from`, safe with equal ids).\
    /// Returns `(first node whose id >= key, hops)`, i.e. the first element of `candidates(key)`.\
    /// Needs fresh fingers (`!fingers_stale`).
    pub fn lookup(&self, entry: usize, key: u64) -> (usize, usize) {
        debug_assert!(
            !self.fingers_stale,
            "lookup() with stale fingers: call sync_ring()"
        );
        let num_nodes = self.net.nodes.len();
        let mut index = entry % num_nodes;

        if self.in_edge(index, key) {
            return (self.net.fingers[index][0], 1);
        }

        let mut hops = 0usize;
        // a chain of nodes sharing one id is walked one node at a time: at most `n` extra steps
        while hops <= 2 * num_nodes + 8 {
            let next = self.closest_preceding_finger(index, key);
            index = if next == index {
                self.net.fingers[index][0]
            } else {
                next
            };
            hops += 1;

            if self.in_edge(index, key) {
                return (self.net.fingers[index][0], hops + 1);
            }
        }
        debug_assert!(false, "lookup({key}) did not converge");
        (self.net.fingers[index][0], hops.max(1))
    }

    /// Equivalent of `Network::query_range_with_nodes`, driven by `bounds`: lookup of the first node
    /// owning `range.0`, then successors while their lower bound is <= `range.1`.\
    /// Unlike `Network`, the walk does not stop at a shared key and never wraps around (tiling).
    pub fn query_range_with_nodes(&self, entry: usize, range: (u64, u64)) -> RangeHits<'_> {
        let (lower_b, upper_b) = range;
        if lower_b > upper_b {
            return RangeHits {
                segments: Vec::new(),
                nodes: Vec::new(),
                hops: 0,
            };
        }

        let wanted = KeyBound {
            lower: lower_b,
            upper: upper_b,
        };
        let (first, lookup_hops) = self.lookup(entry, lower_b);

        let mut segments = Vec::new();
        let mut nodes = Vec::new();
        let mut index = first;

        while index < self.bounds.len() && self.bounds[index].lower <= upper_b {
            if let Some(sub) = self.bounds[index].intersect(&wanted) {
                let (local, _) = self.net.nodes[index].query_range((sub.lower, sub.upper));
                segments.extend(local.into_iter().map(|segment| (index, segment)));
                nodes.push(index);
            }
            index += 1;
        }

        let steps = nodes.len().saturating_sub(1);
        RangeHits {
            segments,
            nodes,
            hops: lookup_hops + steps,
        }
    }

    /// Align the Chord ring on `bounds` (node id = upper bound) and rebuild the fingers.\
    /// /!\ Need to called after any change of `bounds`.
    pub(super) fn sync_ring(&mut self) {
        for (index, bound) in self.bounds.iter().enumerate() {
            self.net.nodes[index].node_id = bound.upper;
            self.net.node_ids[index] = bound.upper;
        }
        self.rebuild_fingers_dup_safe();
        self.fingers_stale = false;
    }

    /// Same finger targets as `Network::rebuild_fingers` (`id + 2^k`, not reduced modulo 2^m, so the
    /// hops stay comparable with the baselines), but with equal ids handled:
    ///  - `fingers[i][k]` is the FIRST node whose id >= target (`binary_search` returns any of them),
    ///  - `fingers[i][0]` is the ring successor `(i + 1) % n` (the id-based one skips equal ids).
    fn rebuild_fingers_dup_safe(&mut self) {
        let num_nodes = self.net.nodes.len();
        let max_k = self.net.m.min(63);
        let nodes_id: Vec<u64> = self.bounds.iter().map(|bound| bound.upper).collect();

        for index in 0..num_nodes {
            let mut table: Vec<usize> = (0..max_k)
                .map(|k| {
                    let target = nodes_id[index].wrapping_add(1u64 << k);
                    let succ = nodes_id.partition_point(|&id| id < target);
                    if succ >= num_nodes { 0 } else { succ }
                })
                .collect();

            if let Some(f0) = table.first_mut() {
                *f0 = (index + 1) % num_nodes;
            }
            self.net.fingers[index] = table;
        }
    }
}
