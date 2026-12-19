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
    /// Closed arc of the key ring owned by each node, indexed like `net.nodes`, modelize the ownership.
    ///
    /// The arcs tile the ring `[0, key_max]` in index order, the edge `n-1 -> 0` included:
    /// `bounds[(i+1) % n].lower` is `bounds[i].upper` (shared key) or the key right after it.
    /// At most one arc wraps (`lower > upper`, it owns `[lower, key_max] ∪ [0, upper]`).
    /// More over `sync_ring()` set `net.nodes[i].node_id = bounds[i].upper`.
    pub(super) bounds: Vec<KeyBound>,
    /// Chord successor of key 0: the node where the ids start over (see `find_origin`). Its arc
    /// contains key 0, and reading the ring from it the node ids (upper bounds) never decrease.
    /// Kept in sync with `bounds` by `refresh_origin()`.
    pub(super) origin: usize,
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

        // Equal arcs; `i * ring / n` keeps the tiling exact when `n` does not divide the ring
        let ring = Self::key_max_of(m) as u128 + 1;
        let fn_cut = |index: usize| (index as u128 * ring / num_nodes as u128) as u64;
        let bounds: Vec<KeyBound> = (0..num_nodes)
            .map(|index| {
                let next = index as u128 + 1;
                let upper = (next * ring / num_nodes as u128 - 1) as u64;
                KeyBound::new(fn_cut(index), upper)
            })
            .collect();

        let mut dyn_smart = Self {
            net,
            strategy,
            bounds,
            origin: 0,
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
    /// (`Node::stats_range` returns bucket starts, so its max can be lower than the real max key).
    /// Buckets are aligned blocks of keys, so the extremes are in the first / last bucket only.
    /// The extremes are numeric, a wrapped node holding keys 250 and 3 gives `(.., Some(3), Some(250))`.
    pub fn node_stats(&self, index: usize) -> (u64, Option<u64>, Option<u64>) {
        let (min, max) = self.node_key_extent(index);
        let count = self.net.nodes[index]
            .storage
            .values()
            .map(|val| val.len() as u64)
            .sum::<u64>();
        (count, min, max)
    }

    /// `(min_key, max_key)` of `node_stats`, without walking the whole storage of the node: only its
    /// first and last buckets are read, so it is cheap enough to be called at every round.
    pub fn node_key_extent(&self, index: usize) -> (Option<u64>, Option<u64>) {
        let storage = &self.net.nodes[index].storage;
        let min = storage
            .first_key_value()
            .and_then(|(_, bucket)| bucket.iter().map(|segment| segment.sfc_key).min());
        let max = storage
            .last_key_value()
            .and_then(|(_, bucket)| bucket.iter().map(|segment| segment.sfc_key).max());
        (min, max)
    }

    /// First and last key stored by `index`, read clockwise from its lower bound, `None` if it
    /// stores nothing. Unlike `node_key_extent` (numeric extremes), the arc is wrapped
    /// (`lower > upper`) when the stored keys straddle key 0, which only the node whose own arc wraps
    /// can do: its `upper - lower` then counts the keys it really spans, not the whole ring.
    pub fn stored_arc(&self, index: usize) -> Option<KeyBound> {
        let (Some(min), Some(max)) = self.node_key_extent(index) else {
            return None;
        };
        let upper = self.bounds[index].upper;
        if !self.bounds[index].is_wrapped() || max <= upper || min > upper {
            return Some(KeyBound::new(min, max));
        }

        // Keys on both sides of key 0: the arc starts at the smallest key after `upper` (the side of
        // key_max) and ends at the largest one up to `upper`. Buckets are aligned blocks of keys, so
        // only the bucket holding `upper` mixes both sides.
        let storage = &self.net.nodes[index].storage;
        let first = storage
            .range(..=upper)
            .next_back()
            .into_iter()
            .chain(storage.range(upper + 1..))
            .find_map(|(_, bucket)| {
                bucket
                    .iter()
                    .map(|segment| segment.sfc_key)
                    .filter(|&key| key > upper)
                    .min()
            });
        let last = storage.range(..=upper).rev().find_map(|(_, bucket)| {
            bucket
                .iter()
                .map(|segment| segment.sfc_key)
                .filter(|&key| key <= upper)
                .max()
        });
        Some(KeyBound::new(first.unwrap_or(min), last.unwrap_or(max)))
    }

    pub(super) fn key_max_of(m: usize) -> u64 {
        if m >= 64 { u64::MAX } else { (1u64 << m) - 1 }
    }

    /// Largest key of the ring (`2^m - 1`).
    #[inline]
    pub fn key_max(&self) -> u64 {
        Self::key_max_of(self.net.m)
    }

    /// Number of keys of the ring (`2^m`, up to `2^64`).
    #[inline]
    pub(super) fn ring_size(&self) -> i128 {
        self.key_max() as i128 + 1
    }

    /// The Chord successor of key 0: the node where the ids (upper bounds) start over, i.e. whose
    /// predecessor has a larger id. Its arc contains key 0 (it is the only one that may wrap), and
    /// read from it the ids never decrease. When all the ids are equal, the node that owns the rest
    /// of the ring: the one that wraps (on key 0 the others start at 0 too), or starts at key 0.
    pub(super) fn find_origin(bounds: &[KeyBound]) -> usize {
        let num_nodes = bounds.len();
        (0..num_nodes)
            .find(|&index| bounds[(index + num_nodes - 1) % num_nodes].upper > bounds[index].upper)
            .or_else(|| (0..num_nodes).find(|&index| bounds[index].is_wrapped()))
            .or_else(|| (0..num_nodes).find(|&index| bounds[index].lower == 0))
            .unwrap_or(0)
    }

    /// /!\ Need to be called after any change of `bounds` (routing and ownership depend on it).
    #[inline]
    pub(super) fn refresh_origin(&mut self) {
        self.origin = Self::find_origin(&self.bounds);
    }

    /// Number of positions of the linearised ring.
    #[inline]
    pub(super) fn linear_len(&self) -> usize {
        self.bounds.len() + usize::from(self.bounds[self.origin].is_wrapped())
    }

    /// Return a linear `Keybound` and it's index on the ring from `pos`.
    /// It return only the linear part of a wrapped `KeyBound`.
    #[inline]
    pub(super) fn linear_at(&self, pos: usize) -> (usize, KeyBound) {
        let num_nodes = self.bounds.len();
        let origin = self.bounds[self.origin];

        if pos == 0 {
            let piece = if origin.is_wrapped() {
                KeyBound::new(0, origin.upper)
            } else {
                origin
            };
            (self.origin, piece)
        } else if pos == num_nodes {
            (self.origin, KeyBound::new(origin.lower, self.key_max()))
        } else {
            let index = (self.origin + pos) % num_nodes;
            debug_assert!(
                !self.bounds[index].is_wrapped(),
                "node {index} wraps but is not the origin"
            );
            (index, self.bounds[index])
        }
    }

    /// First linear position whose piece does not satisfy `pred` (`pred` true then false).
    pub(super) fn linear_partition(&self, pred: impl Fn(&KeyBound) -> bool) -> usize {
        let (mut low, mut high) = (0, self.linear_len());
        while low < high {
            let mid = low + (high - low) / 2;

            if pred(&self.linear_at(mid).1) {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        low
    }

    /// Unrolled frame of `len` consecutive nodes from `first` (ring order): position 0 is
    /// `bounds[first].lower` and positions grow clockwise without ever wrapping (`i128`, the frame can
    /// hold `2^64 + 1` positions when the run closes the ring on a shared key).
    /// Returns, for each node of the run, the position of its lower bound.
    pub(super) fn frame_starts(&self, first: usize, len: usize) -> Vec<i128> {
        let (num_nodes, key_max) = (self.bounds.len(), self.key_max());
        let mut starts = Vec::with_capacity(len);
        let mut start = 0i128;

        for step in 0..len {
            let index = (first + step) % num_nodes;

            if step > 0 {
                let prev = self.bounds[(index + num_nodes - 1) % num_nodes];
                let shared = self.bounds[index].lower == prev.upper;
                start += prev.len(key_max) as i128 - i128::from(shared);
            }
            starts.push(start);
        }
        starts
    }

    /// Position of `key`, stored by `index`, in a frame whose start of `index` is `start`.
    #[inline]
    pub(super) fn frame_position(&self, index: usize, start: i128, key: u64) -> i128 {
        let offset = self.bounds[index]
            .offset(key, self.key_max())
            .unwrap_or_else(|| panic!("key {key} stored outside the bound of node {index}"));
        start + offset as i128
    }

    /// Arc of the frame positions `[lower, upper]` (the frame starts at key `frame_lower`). A frame that
    /// ends on its first key has `2^m + 1` positions: a node that holds all of them keeps this key on its
    /// upper end only, otherwise its arc would read as this single key.
    pub(super) fn frame_bound(&self, frame_lower: u64, lower: i128, upper: i128) -> KeyBound {
        let twice = upper - lower == self.ring_size();
        KeyBound::new(
            self.frame_key(frame_lower, lower + i128::from(twice)),
            self.frame_key(frame_lower, upper),
        )
    }

    /// Key of a frame position (the frame starts at key `frame_lower`).
    #[inline]
    pub(super) fn frame_key(&self, frame_lower: u64, position: i128) -> u64 {
        (frame_lower as i128 + position).rem_euclid(self.ring_size()) as u64
    }
}
