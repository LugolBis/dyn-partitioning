//! Chord routing

use std::collections::HashSet;

use rayon::prelude::*;

use smartnode::node::Segment;

use super::{
    core::DynSmart,
    models::{KeyBound, RangeHits},
};

impl DynSmart {
    /// Nodes whose bound contains `key`, in ring order: never empty, more than one only when `key`
    /// is a shared boundary key (the run may cross the index edge `n-1 -> 0`). O(log n).
    pub(super) fn candidates(&self, key: u64) -> impl ExactSizeIterator<Item = usize> + Clone + '_ {
        let len = self.linear_len();
        let first = self
            .linear_partition(|piece| piece.upper < key)
            .min(len - 1);

        debug_assert!(
            self.linear_at(first).1.contains(key),
            "key {key} is outside the tiled key space"
        );
        let count = (first..len)
            .take_while(|&pos| self.linear_at(pos).1.lower <= key)
            .count()
            .max(1);
        (first..first + count).map(move |pos| self.linear_at(pos).0)
    }

    /// Is `key` in `(id(index), id(succ(index))]`, i.e. is the ring successor of `index` the first
    /// node whose id is >= `key`? Read from `origin` the ids never decrease, so only the edge that
    /// enters the origin is a real wrap-around, and there equal ids mean the WHOLE ring (the origin
    /// owns everything up to its id).
    /// On any other edge, equal ids mean an empty interval : `Network::in_interval_open_closed`
    /// answers "full ring" for `a == b`, which sends every lookup to the wrong node.
    #[inline]
    fn in_edge(&self, index: usize, key: u64) -> bool {
        let idx_succ = (index + 1) % self.bounds.len();
        let (lower_key, upper_key) = (self.bounds[index].upper, self.bounds[idx_succ].upper);
        if idx_succ == self.origin {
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
    /// owning `range.0`, then successors (ring order, across the edge `n-1 -> 0` if needed) while
    /// they meet the range. `range.0 > range.1` is a wrapped range: `[range.0, key_max] ∪ [0, range.1]`.
    ///
    /// The walk follows the linearised ring, so a range that covers both sides of the wrapped
    /// node visits it twice (start and end of the walk): it counts once in `nodes`, its segments
    /// are not repeated, and the hops are those of the ring walk.
    pub fn query_range_with_nodes(&self, entry: usize, range: (u64, u64)) -> RangeHits<'_> {
        let key_max = self.key_max();
        let (lower_b, upper_b) = range;
        let (first_piece, second_piece) = KeyBound::new(lower_b, upper_b).split(key_max);
        let (first, lookup_hops) = self.lookup(entry, lower_b);

        let mut segments: Vec<(usize, &Segment)> = Vec::new();
        let mut nodes: Vec<usize> = Vec::new();
        let mut steps = 0usize;
        let mut previous: Option<usize> = None;

        for wanted in [Some(first_piece), second_piece].into_iter().flatten() {
            let mut pos = self.linear_partition(|piece| piece.upper < wanted.lower);

            while pos < self.linear_len() {
                let (index, piece) = self.linear_at(pos);

                if piece.lower > wanted.upper {
                    break;
                }
                pos += 1;

                let Some(sub) = piece.intersect(&wanted, key_max).next() else {
                    continue;
                };

                if previous.is_some_and(|prev| prev != index) {
                    steps += 1;
                }
                previous = Some(index);

                let (local, _) = self.net.nodes[index].query_range((sub.lower, sub.upper));
                // only the origin can be met twice (both sides of its wrapped arc)
                if index == self.origin && nodes.contains(&index) {
                    let seen: HashSet<*const Segment> = segments
                        .iter()
                        .filter(|(node, _)| *node == index)
                        .map(|(_, segment)| *segment as *const Segment)
                        .collect();

                    segments.extend(
                        local
                            .into_iter()
                            .filter(|segment| !seen.contains(&(*segment as *const Segment)))
                            .map(|segment| (index, segment)),
                    );
                } else {
                    segments.extend(local.into_iter().map(|segment| (index, segment)));
                    nodes.push(index);
                }
            }
        }
        debug_assert_eq!(
            nodes.first(),
            Some(&first),
            "walk does not start at the lookup result"
        );

        RangeHits {
            segments,
            nodes,
            hops: lookup_hops + steps,
        }
    }

    /// Align the Chord ring on `bounds` (node id = upper bound) and rebuild the fingers.\
    /// /!\ Need to called after any change of `bounds`.\
    /// `net.node_ids` stays indexed like `net.nodes`: once the cut `n-1 -> 0` moved it is sorted
    /// from `origin`, not from index 0 (DynSmart never routes through `Network`).
    pub(super) fn sync_ring(&mut self) {
        self.refresh_origin();
        for (index, bound) in self.bounds.iter().enumerate() {
            self.net.nodes[index].node_id = bound.upper;
            self.net.node_ids[index] = bound.upper;
        }
        self.rebuild_fingers_dup_safe();
        self.fingers_stale = false;
    }

    /// Same finger targets as `Network::rebuild_fingers` (`id + 2^k`, not reduced modulo 2^m, so the
    /// hops stay comparable with the baselines: a target past the largest id goes to the origin),
    /// but on the ring read from `origin` (ids sorted from there) and with equal ids handled:
    ///  - `fingers[i][k]` is the FIRST node whose id >= target (`binary_search` returns any of them),
    ///  - `fingers[i][0]` is the ring successor `(i + 1) % n` (the id-based one skips equal ids).
    fn rebuild_fingers_dup_safe(&mut self) {
        let num_nodes = self.net.nodes.len();
        let max_k = self.net.m.min(63);
        let origin = self.origin;
        let bounds = &self.bounds;
        let ring_ids: Vec<u64> = (0..num_nodes)
            .map(|step| bounds[(origin + step) % num_nodes].upper)
            .collect();
        debug_assert!(ring_ids.windows(2).all(|w| w[0] <= w[1]), "{ring_ids:?}");

        self.net
            .fingers
            .par_iter_mut()
            .enumerate()
            .for_each(|(index, fingers)| {
                let node_id = bounds[index].upper;
                let mut table: Vec<usize> = (0..max_k)
                    .map(|k| {
                        let target = node_id.wrapping_add(1u64 << k);
                        let succ = ring_ids.partition_point(|&id| id < target);
                        (origin + if succ >= num_nodes { 0 } else { succ }) % num_nodes
                    })
                    .collect();

                if let Some(f0) = table.first_mut() {
                    *f0 = (index + 1) % num_nodes;
                }
                *fingers = table;
            });
    }
}

#[cfg(test)]
mod tests {
    use smartnode::placement::Placement;

    use crate::smart_wrapper::{
        core::DynSmart,
        migration::core::test_utils::*,
        models::{KeyBound, SmartStrategy},
    };

    /// 4 nodes on [0, 255], the cut 3 -> 0 moved to key 10: node 3 owns [192, 255] ∪ [0, 10].
    fn wrapped_ring() -> DynSmart {
        let mut d = DynSmart::new(4, 8, 2, SmartStrategy::SuccessorOnly);
        d.set_cut(3, 10, false).unwrap();
        d.sync_ring();
        d
    }

    fn candidates(d: &DynSmart, key: u64) -> Vec<usize> {
        d.candidates(key).collect()
    }

    #[test]
    fn the_initial_tiling_is_exact_for_any_node_count() {
        for n in [2usize, 3, 5, 7, 8, 13] {
            let d = DynSmart::new(n, 8, 2, SmartStrategy::Global);
            assert!(d.bounds_are_valid(), "n={n} {:?}", d.bounds);
            assert_eq!(d.bounds[0].lower, 0);
            assert_eq!(d.bounds[n - 1].upper, 255);
            assert_eq!(d.origin, 0);
            assert_routing_is_right(&d);
        }
    }

    #[test]
    fn the_stored_arc_of_a_wrapped_node_crosses_key_0() {
        let mut d = wrapped_ring();
        // node 3 owns [192, 255] ∪ [0, 10]: keys on the side of key_max only, then on both sides
        d.ingest(1.05, vec![seg(200, 0), seg(250, 1)]);
        assert_eq!(d.stored_arc(3), Some(KeyBound::new(200, 250)));
        d.ingest(1.05, vec![seg(3, 2), seg(7, 3), seg(9, 4)]);
        assert_eq!(d.stored_arc(3), Some(KeyBound::new(200, 9)));
        assert_eq!(d.node_key_extent(3), (Some(3), Some(250)));

        // a node that does not wrap keeps its numeric extremes, an empty one has none
        d.ingest(1.05, vec![seg(20, 5), seg(40, 6)]);
        assert_eq!(d.stored_arc(0), Some(KeyBound::new(20, 40)));
        assert_eq!(d.stored_arc(1), None);
    }

    #[test]
    fn a_wrapped_node_owns_both_ends_of_the_ring() {
        let d = wrapped_ring();
        assert_eq!(d.bounds[3], KeyBound::new(192, 10));
        assert_eq!(d.bounds[0], KeyBound::new(11, 63));
        assert_eq!(d.origin, 3);
        assert!(d.bounds_are_valid());

        for key in [192, 200, 255, 0, 5, 10] {
            assert_eq!(candidates(&d, key), vec![3], "key {key}");
        }
        assert_eq!(candidates(&d, 11), vec![0]);
        assert_eq!(candidates(&d, 63), vec![0]);
        assert_eq!(candidates(&d, 64), vec![1]);
        assert_eq!(candidates(&d, 191), vec![2]);
        assert_routing_is_right(&d);
        // node ids sorted from the origin: 10, 63, 127, 191
        assert_eq!(d.net.node_ids, vec![63, 127, 191, 10]);
    }

    #[test]
    fn shared_keys_across_the_index_edge() {
        let mut d = DynSmart::new(4, 8, 2, SmartStrategy::SuccessorOnly);
        // node 3 and node 0 share key 255 (cut on key_max), then key 0
        d.set_cut(3, 255, true).unwrap();
        d.sync_ring();
        assert_eq!(d.bounds[0], KeyBound::new(255, 63));
        assert_eq!(candidates(&d, 255), vec![3, 0]);
        assert_eq!(candidates(&d, 0), vec![0]);
        assert_routing_is_right(&d);

        let mut d = DynSmart::new(4, 8, 2, SmartStrategy::SuccessorOnly);
        d.set_cut(3, 0, true).unwrap();
        d.sync_ring();
        assert_eq!(d.bounds[3], KeyBound::new(192, 0));
        assert_eq!(d.bounds[0], KeyBound::new(0, 63));
        assert_eq!(d.origin, 3);
        assert_eq!(candidates(&d, 0), vec![3, 0]);
        assert_routing_is_right(&d);

        // two nodes that both own key 0: the one that wraps comes first
        let mut d = DynSmart::new(2, 8, 2, SmartStrategy::SuccessorOnly);
        d.set_cut(1, 0, true).unwrap();
        d.set_cut(0, 100, false).unwrap();
        d.sync_ring();
        assert_eq!(d.bounds, vec![KeyBound::new(0, 100), KeyBound::new(101, 0)]);
        assert_eq!(d.origin, 1);
        assert_eq!(candidates(&d, 0), vec![1, 0]);
        assert_routing_is_right(&d);
    }

    #[test]
    fn set_cut_checks_the_arc_of_the_two_nodes() {
        let mut d = wrapped_ring();
        // the cut 3 -> 0 can go back across key 0 ...
        d.set_cut(3, 250, false).unwrap();
        assert_eq!(d.bounds[3], KeyBound::new(192, 250));
        assert_eq!(d.bounds[0], KeyBound::new(251, 63));
        assert_eq!(d.origin, 0);
        assert!(d.fingers_stale);
        d.sync_ring();
        assert!(d.bounds_are_valid());
        assert_routing_is_right(&d);
        // ... but not out of the arc [192, 63] of nodes 3 and 0
        assert!(d.set_cut(3, 100, false).is_err());
        assert!(d.set_cut(3, 63, false).is_err(), "node 0 would be empty");
        assert!(
            d.set_cut(3, 63, true).is_ok(),
            "node 0 keeps the shared key 63"
        );
        assert!(d.set_cut(3, 300, false).is_err());
        assert!(d.set_cut(4, 10, false).is_err());
        d.sync_ring();
        assert!(d.bounds_are_valid());
        assert_routing_is_right(&d);
    }

    #[test]
    fn ingest_and_queries_across_key_0() {
        let mut d = wrapped_ring();
        d.ingest(1.05, (0..=255u32).map(|key| seg(key as u64, key)).collect());
        assert_consistent_storage(&d);
        assert_eq!(d.get_loads(), vec![53, 64, 64, 75]);

        let ids = |hits: &crate::smart_wrapper::models::RangeHits| {
            let mut ids: Vec<u32> = hits.segments.iter().map(|(_, s)| s.segment_id).collect();
            ids.sort_unstable();
            ids
        };

        // plain range inside the wrapped node
        let hits = d.query_range_with_nodes(1, (2, 8));
        assert_eq!(hits.nodes, vec![3]);
        assert!(ids(&hits).iter().all(|&id| id <= 11));

        // wrapped range: [250, 255] ∪ [0, 20]: node 3 then node 0, one successor hop
        let hits = d.query_range_with_nodes(1, (250, 20));
        assert_eq!(hits.nodes, vec![3, 0]);
        assert_eq!(hits.hops, d.lookup(1, 250).1 + 1);
        let found = ids(&hits);
        for key in (250..=255).chain(0..=20) {
            assert!(found.contains(&key), "key {key}");
        }

        // plain range that covers both sides of the wrapped node: it is visited at both ends of the
        // walk, counted once, and its segments are not repeated
        let hits = d.query_range_with_nodes(0, (5, 200));
        assert_eq!(hits.nodes, vec![3, 0, 1, 2]);
        assert_eq!(hits.hops, d.lookup(0, 5).1 + 4);
        let found = ids(&hits);
        let mut dedup = found.clone();
        dedup.dedup();
        assert_eq!(found, dedup, "a segment is returned twice");
        assert!((5..=200).all(|key| found.contains(&key)));

        // the whole ring, written as a wrapped range
        let hits = d.query_range_with_nodes(2, (11, 10));
        assert_eq!(ids(&hits), (0..=255).collect::<Vec<u32>>());
        assert_eq!(hits.nodes, vec![0, 1, 2, 3]);

        // routed insertion on the wrapped node
        let mut d = wrapped_ring();
        let hops = d.insert_routed(1, seg(3, 999), 1.05);
        assert_eq!(hops, d.lookup(1, 3).1);
        assert_eq!(d.node_stats(3).0, 1);
    }

    #[test]
    fn placement_reports_wrapped_intervals() {
        let mut d = wrapped_ring();
        d.ingest(1.05, vec![seg(5, 0), seg(250, 1), seg(100, 2)]);
        assert_eq!(d.observed_extent(), Some(KeyBound::new(5, 250)));
        // node 3 holds keys on both sides of key 0: its responsibility stays wrapped
        assert_eq!(d.effective_bound(3), Some(KeyBound::new(192, 10)));
        assert_eq!(d.node_responsible_interval(3), (192, 10, true));
        assert_eq!(d.node_responsible_interval(1), (64, 127, false));
        let ranges = d.export_node_ranges();
        assert!(ranges[3].4 && !ranges[0].4);
        let details = d.export_pnode_vnode_details();
        assert!(details[3].6);

        let mut d = wrapped_ring();
        d.ingest(1.05, vec![seg(250, 0), seg(100, 1)]);
        // only the high side holds data: clamped to it, not wrapped
        assert_eq!(d.effective_bound(3), Some(KeyBound::new(192, 250)));
        assert_eq!(d.node_responsible_interval(3), (192, 250, false));
    }

    #[test]
    fn a_ring_of_2_pow_64_keys() {
        let mut d = DynSmart::new(4, 64, 2, SmartStrategy::SuccessorOnly);
        assert!(d.bounds_are_valid());
        assert_eq!(d.bounds[3].upper, u64::MAX);
        d.set_cut(3, 1000, false).unwrap();
        d.sync_ring();
        assert!(d.bounds_are_valid());
        assert_eq!(d.origin, 3);
        for key in [0, 1000, u64::MAX, 3 << 62] {
            assert_eq!(d.lookup(0, key).0, 3, "key {key}");
        }
        assert_eq!(d.lookup(2, 1001).0, 0);
        d.ingest(1.05, vec![seg(u64::MAX, 0), seg(0, 1), seg(1001, 2)]);
        assert_eq!(d.get_loads(), vec![1, 0, 0, 2]);
    }

    /// Stored keys are inside the bound of their node, and the loads describe the storage.
    fn assert_consistent_storage(d: &DynSmart) {
        assert!(d.bounds_are_valid(), "{:?}", d.bounds);
        let loads = d.get_loads();
        for (index, bound) in d.bounds.iter().enumerate() {
            assert_eq!(d.net.nodes[index].data_len() as u64, loads[index]);
            for segment in d.net.nodes[index].iter_segments() {
                assert!(
                    bound.contains(segment.sfc_key),
                    "node {index}: {}",
                    segment.sfc_key
                );
            }
        }
    }
}
