//! From flows across the cuts to data moves, new bounds and new loads.
//!
//! A rebalancing is described by its FLOWS: `flows[j]` is the net number of objects that cross the
//! cut `j`, between node `j` and its ring successor `(j + 1) % n` (positive: `j -> j + 1`,
//! negative: `j + 1 -> j`). Every cut can move, the cut `n-1 -> 0` included: the objects are laid
//! out in an unrolled frame (clockwise positions from the start of a run of nodes, no wrap-around),
//! the linear layout is computed there, and the bounds are folded back onto the ring, wrapping
//! when they cross key 0.

use std::collections::BTreeSet;

use smartnode::node::Segment;

use crate::smart_wrapper::{
    core::DynSmart,
    models::{KeyBound, Migration},
};

/// What a rebuild did.
#[derive(Debug, Default)]
pub(super) struct Applied {
    /// One entry per moved cut, hop by hop.
    pub migrations: Vec<Migration>,
    /// Objects that changed node (one count per rebuild of a region).
    pub relocated: u64,
    /// Cuts that moved (cut `j` is the edge `j -> (j + 1) % n`).
    pub cuts: BTreeSet<usize>,
}

impl Applied {
    pub(super) fn merge(&mut self, other: Applied) {
        self.migrations.extend(other.migrations);
        self.relocated += other.relocated;
        self.cuts.extend(other.cuts);
    }
}

/// Flows that turn `loads` into `counts` (same total) with the cut `n-1 -> 0` kept still:
/// `flows[j] = Σ_{i <= j} (loads[i] - counts[i])`, so `flows[n-1] = 0`.
pub(super) fn flows_from_counts(loads: &[u64], counts: &[u64]) -> Vec<i128> {
    debug_assert_eq!(loads.len(), counts.len());
    let mut flow = 0i128;
    let flows: Vec<i128> = loads
        .iter()
        .zip(counts)
        .map(|(&load, &count)| {
            flow += load as i128 - count as i128;
            flow
        })
        .collect();
    debug_assert_eq!(flows.last(), Some(&0), "counts and loads differ in total");
    flows
}

/// On a ring the counts fix the flows up to a constant (a circulation of objects around the whole
/// ring). Remove the circulation that moves the fewest objects: `Σ |flows[j] - c|` is minimal for
/// `c` = a median of the flows. The counts do not change, and at least one cut stays still.
pub(super) fn cheapest_circulation(flows: &[i128]) -> Vec<i128> {
    let mut sorted = flows.to_vec();
    sorted.sort_unstable();
    let median = sorted[(sorted.len() - 1) / 2];
    flows.iter().map(|&flow| flow - median).collect()
}

impl DynSmart {
    /// New load of every node once `flows` is applied.
    #[cfg(test)]
    pub(super) fn counts_after(loads: &[u64], flows: &[i128]) -> Vec<u64> {
        let num_nodes = loads.len();
        (0..num_nodes)
            .map(|index| {
                let count = loads[index] as i128 - flows[index]
                    + flows[(index + num_nodes - 1) % num_nodes];
                u64::try_from(count).expect("a node cannot give more objects than it holds")
            })
            .collect()
    }

    /// Apply `flows` (one per cut, see the module doc): data moves, new bounds, new `loads`.
    /// Only the nodes around a moving cut are touched. The ring is not synced here.
    pub(super) fn apply_flows(&mut self, loads: &mut [u64], flows: &[i128]) -> Applied {
        let num_nodes = self.bounds.len();
        debug_assert_eq!(flows.len(), num_nodes);
        debug_assert_eq!(loads.len(), num_nodes);

        let mut applied = Applied::default();
        let Some(still) = flows.iter().position(|&flow| flow == 0) else {
            // every cut moves: one region over the whole ring, closed by the cut n-1 -> 0
            applied.merge(self.rebuild_region(loads, 0, num_nodes, flows));
            return applied;
        };

        // runs of moving cuts, read clockwise from a still cut: a run of cuts `c..c+k` rebuilds the
        // nodes `c..=c+k` (k + 1 nodes, at most n when all the other cuts move)
        let mut run: Option<(usize, usize)> = None; // (first cut, number of cuts)
        for step in 1..=num_nodes {
            let cut = (still + step) % num_nodes;
            if flows[cut] != 0 {
                run = Some(run.map_or((cut, 1), |(first, len)| (first, len + 1)));
            } else if let Some((first, len)) = run.take() {
                applied.merge(self.rebuild_region(loads, first, len + 1, flows));
            }
        }
        applied
    }

    /// Redistribute the objects of the `len` nodes `first, first+1, ...` (ring order) following
    /// `flows`. The cuts inside the run move; the cut that enters the run (`first - 1 -> first`) moves
    /// too only when the run is the whole ring (`len == n`) and its flow is not 0; otherwise the
    /// outer bounds do not change.
    fn rebuild_region(
        &mut self,
        loads: &mut [u64],
        first: usize,
        len: usize,
        flows: &[i128],
    ) -> Applied {
        let num_nodes = self.bounds.len();
        let key_max = self.key_max();
        let ring = self.ring_size();
        let node_of = |step: usize| (first + step) % num_nodes;
        let closing_cut = (first + num_nodes - 1) % num_nodes;
        let closing = flows[closing_cut];
        debug_assert!(
            closing == 0 || len == num_nodes,
            "the cut before a partial run must be still"
        );

        // a node of the run only depends on its own load and on the two cuts around it (both in the
        // run, or still): the loads of the runs already rebuilt by the caller do not matter
        let counts: Vec<u64> = (0..len)
            .map(|step| {
                let index = node_of(step);
                let count = loads[index] as i128 - flows[index]
                    + flows[(index + num_nodes - 1) % num_nodes];
                u64::try_from(count).expect("a node cannot give more objects than it holds")
            })
            .collect();
        let total: u64 = (0..len).map(|step| loads[node_of(step)]).sum();
        debug_assert_eq!(total, counts.iter().sum::<u64>());

        // 1) gather in ring order, with the clockwise position of each object in the frame that
        //    starts at `bounds[first].lower`; a stable sort keeps the node order for equal keys,
        //    so that the old layout is "ranks [P_i, P_i + old_i) belong to node i"
        let frame_lower = self.bounds[first].lower;
        let starts = self.frame_starts(first, len);
        let mut stream: Vec<(i128, usize, Segment)> = Vec::with_capacity(total as usize);
        for (step, &start) in starts.iter().enumerate() {
            let index = node_of(step);
            for (_, bucket) in std::mem::take(&mut self.net.nodes[index].storage) {
                for segment in bucket {
                    let position = self.frame_position(index, start, segment.sfc_key);
                    stream.push((position, step, segment));
                }
            }
        }
        // the loads come from `meta`: refuse to go on if they do not describe the storage
        assert_eq!(
            stream.len() as u64,
            total,
            "loads out of sync with the storage of nodes {first}..+{len}"
        );
        stream.sort_by_key(|(position, step, _)| (*position, *step));

        // 2) outer bounds of the frame. Kept, unless the closing cut moves: then the stream is turned
        //    so that it starts with the first object of `first` in the new layout, and the closing cut
        //    is set right after the last object, like any other cut.
        let last_step = len - 1;
        let (lower_first, upper_last) = if closing == 0 {
            let last = self.bounds[node_of(last_step)];
            (0, starts[last_step] + last.len(key_max) as i128 - 1)
        } else {
            let size = stream.len();
            let turn = closing.unsigned_abs() as usize;
            assert!(
                turn <= size,
                "flow {closing} across cut {closing_cut} exceeds {size} objects"
            );
            if closing > 0 {
                // the tail of the last node goes to the head of `first`
                stream.rotate_right(turn);
                stream[..turn]
                    .iter_mut()
                    .for_each(|object| object.0 -= ring);
            } else {
                // the head of `first` goes to the tail of the last node
                stream.rotate_left(turn);
                stream[size - turn..]
                    .iter_mut()
                    .for_each(|object| object.0 += ring);
            }
            let (head, tail) = (stream[0].0, stream[size - 1].0);
            let lower = if head + ring == tail {
                head
            } else {
                tail + 1 - ring
            };
            (lower, tail)
        };
        let positions: Vec<i128> = stream.iter().map(|object| object.0).collect();

        // 3) new bounds, folded back onto the ring
        let new_bounds = Self::layout(&positions, &counts, lower_first, upper_last);

        // 4) objects crossing each cut: ranks between the new cut and the old one (`new + flow`)
        let mut migrations = Vec::new();
        let mut cuts = BTreeSet::new();
        let mut moved = |cut: usize, from: usize, to: usize, ranks: std::ops::Range<usize>| {
            cuts.insert(cut);
            migrations.push(Migration {
                from,
                to,
                cost: ranks.len() as u64,
                bound: KeyBound::new(
                    stream[ranks.start].2.sfc_key,
                    stream[ranks.end - 1].2.sfc_key,
                ),
            });
        };
        let mut new_rank = 0usize;
        for (step, &count) in counts[..last_step].iter().enumerate() {
            new_rank += count as usize;
            let cut = node_of(step);
            let flow = flows[cut];
            let shift = flow.unsigned_abs() as usize;
            if flow > 0 {
                // the cut moves back: the tail of `step` goes to `step + 1`
                moved(cut, cut, node_of(step + 1), new_rank..new_rank + shift);
            } else if flow < 0 {
                // the cut moves forward: the head of `step + 1` goes to `step`
                moved(cut, node_of(step + 1), cut, new_rank - shift..new_rank);
            }
        }
        let (size, shift) = (stream.len(), closing.unsigned_abs() as usize);
        if closing > 0 {
            moved(closing_cut, node_of(last_step), first, 0..shift);
        } else if closing < 0 {
            moved(closing_cut, first, node_of(last_step), size - shift..size);
        }

        // 5) deal the objects out again (moved, never cloned); an object relocates when its new
        //    node is not its old one
        let mut relocated = 0u64;
        let mut stream = stream.into_iter();
        for (step, &count) in counts.iter().enumerate() {
            let index = node_of(step);
            for (_, old_step, segment) in stream.by_ref().take(count as usize) {
                relocated += u64::from(old_step != step);
                self.net.nodes[index].insert(segment);
            }
            loads[index] = count;
            let (lower, upper) = new_bounds[step];
            self.bounds[index] = KeyBound::new(
                self.frame_key(frame_lower, lower),
                self.frame_key(frame_lower, upper),
            );
        }
        self.refresh_origin();
        self.fingers_stale = true;

        Applied {
            migrations,
            relocated,
            cuts,
        }
    }

    /// Bounds of a run of nodes from the sorted frame positions they hold and their target counts.
    /// `lower_first` / `upper_last` are the outer bounds of the run and are kept. A node ends at the
    /// last position it holds; the next one starts at `upper + 1`, or at `upper` (shared key) when
    /// the run of identical keys is split between them. An empty node gets the degenerate `[x, x]`.
    fn layout(
        keys: &[i128],
        counts: &[u64],
        lower_first: i128,
        upper_last: i128,
    ) -> Vec<(i128, i128)> {
        let len = counts.len();
        let mut bounds = Vec::with_capacity(len);
        let (mut lower, mut offset) = (lower_first, 0usize);

        for (index, &count) in counts.iter().enumerate() {
            offset += count as usize;
            let is_last = index + 1 == len;
            let upper = if is_last {
                upper_last
            } else if count == 0 {
                lower
            } else {
                keys[offset - 1]
            };
            bounds.push((lower, upper));

            if !is_last {
                let shared = count == 0 || upper >= upper_last || keys.get(offset) == Some(&upper);
                lower = if shared { upper } else { upper + 1 };
            }
        }
        bounds
    }
}

#[cfg(test)]
mod tests {
    use super::super::core::test_utils::*;
    use super::*;
    use crate::smart_wrapper::models::SmartStrategy;

    #[test]
    fn layout_is_valid_for_any_counts() {
        let mut rng = Lcg(3);
        for _ in 0..3000 {
            let len = 2 + rng.next(7) as usize;
            let total = rng.next(60) as usize;
            let mut keys: Vec<u64> = (0..total).map(|_| 10 + rng.next(30)).collect();
            keys.sort_unstable();
            let mut counts = vec![0u64; len];
            for _ in 0..total {
                counts[rng.next(len as u64) as usize] += 1;
            }
            let lower_first = keys.first().map_or(10, |&k| rng.next(k + 1));
            let upper_last = keys.last().copied().unwrap_or(10) + rng.next(20);

            let positions: Vec<i128> = keys.iter().map(|&key| key as i128).collect();
            let bounds: Vec<KeyBound> =
                DynSmart::layout(&positions, &counts, lower_first as i128, upper_last as i128)
                    .into_iter()
                    .map(|(lower, upper)| KeyBound::new(lower as u64, upper as u64))
                    .collect();
            assert_eq!(bounds[0].lower, lower_first);
            assert_eq!(bounds[len - 1].upper, upper_last);
            assert!(bounds.iter().all(|b| b.lower <= b.upper), "{bounds:?}");
            assert!(
                bounds
                    .windows(2)
                    .all(|w| w[1].lower == w[0].upper || w[1].lower == w[0].upper + 1),
                "{bounds:?}"
            );
            let mut offset = 0;
            for (j, &count) in counts.iter().enumerate() {
                for &key in &keys[offset..offset + count as usize] {
                    assert!(
                        bounds[j].contains(key),
                        "key {key} outside {:?} (node {j})",
                        bounds[j]
                    );
                }
                offset += count as usize;
            }
        }
    }

    #[test]
    fn same_counts_touch_nothing() {
        let mut d = front_hotspot(SmartStrategy::SuccessorOnly);
        let (bounds, mut loads) = (d.bounds.clone(), d.get_loads());
        let flows = flows_from_counts(&loads, &loads.clone());
        assert!(flows.iter().all(|&flow| flow == 0));
        let applied = d.apply_flows(&mut loads, &flows);
        assert!(applied.migrations.is_empty());
        assert_eq!(applied.relocated, 0);
        assert_eq!(d.bounds, bounds);
    }

    #[test]
    #[should_panic(expected = "out of sync")]
    fn loads_that_do_not_describe_the_storage_are_refused() {
        let mut d = front_hotspot(SmartStrategy::SuccessorOnly);
        let mut loads = d.get_loads();
        loads[1] += 5; // lie: 5 objects that are not stored on node 1
        let mut flows = vec![0i128; loads.len()];
        flows[0] = 5;
        d.apply_flows(&mut loads, &flows);
    }

    #[test]
    fn flows_and_circulation() {
        let loads = [300, 20, 20, 20, 20, 20, 20, 20];
        let counts = [55; 8];
        let flows = flows_from_counts(&loads, &counts);
        assert_eq!(flows, vec![245, 210, 175, 140, 105, 70, 35, 0]);
        assert_eq!(DynSmart::counts_after(&loads, &flows), counts.to_vec());

        // same counts, the cheapest way round the ring: part of the excess goes backwards
        let cheap = cheapest_circulation(&flows);
        assert_eq!(cheap, vec![140, 105, 70, 35, 0, -35, -70, -105]);
        assert_eq!(DynSmart::counts_after(&loads, &cheap), counts.to_vec());
        let cost = |flows: &[i128]| flows.iter().map(|flow| flow.unsigned_abs()).sum::<u128>();
        assert!(cost(&cheap) < cost(&flows));
    }

    /// One object on every key of the ring [0, 255].
    fn one_per_key(strategy: SmartStrategy) -> DynSmart {
        let mut d = DynSmart::new(4, 8, 2, strategy);
        d.ingest(1.05, (0..=255u32).map(|key| seg(key as u64, key)).collect());
        d.sync_ring();
        d
    }

    #[test]
    fn the_wrap_cut_moves_backwards_and_forwards() {
        let mut d = one_per_key(SmartStrategy::SuccessorOnly);
        let mut loads = d.get_loads();
        assert_eq!(loads, vec![64; 4]);

        // node 3 gives its 10 highest keys to node 0 across the cut 3 -> 0: node 0 wraps
        let applied = d.apply_flows(&mut loads, &[0, 0, 0, 10]);
        d.sync_ring();
        assert_eq!(loads, vec![74, 64, 64, 54]);
        assert_eq!(d.bounds[3], KeyBound::new(192, 245));
        assert_eq!(d.bounds[0], KeyBound::new(246, 63));
        assert_eq!(d.origin, 0);
        assert_eq!(applied.cuts.iter().copied().collect::<Vec<_>>(), vec![3]);
        let migration = &applied.migrations[0];
        assert_eq!((migration.from, migration.to, migration.cost), (3, 0, 10));
        assert_eq!(migration.bound, KeyBound::new(246, 255));
        assert_eq!(applied.relocated, 10);
        d.set_loads(1.05, loads.clone());
        assert_consistent(&d);
        assert_routing_is_right(&d);

        // then node 0 gives 20 objects to node 3: the 10 it got back, and 10 more across key 0
        let applied = d.apply_flows(&mut loads, &[0, 0, 0, -20]);
        d.sync_ring();
        assert_eq!(loads, vec![54, 64, 64, 74]);
        assert_eq!(d.bounds[3], KeyBound::new(192, 9));
        assert_eq!(d.bounds[0], KeyBound::new(10, 63));
        assert_eq!(d.origin, 3, "node 3 now owns key 0");
        let migration = &applied.migrations[0];
        assert_eq!((migration.from, migration.to, migration.cost), (0, 3, 20));
        assert_eq!(
            migration.bound,
            KeyBound::new(246, 9),
            "the moved keys straddle key 0"
        );
        d.set_loads(1.05, loads.clone());
        assert_consistent(&d);
        assert_routing_is_right(&d);
    }

    #[test]
    fn every_cut_moves_at_once() {
        // a rotation of the whole ring: no cut is still, the region is closed by the cut 3 -> 0
        for flows in [
            [5i128, 5, 5, 5],
            [-7, -7, -7, -7],
            [3, -2, 4, -1],
            [-3, 2, -4, 1],
        ] {
            let mut d = one_per_key(SmartStrategy::SuccessorOnly);
            let mut loads = d.get_loads();
            let before = owners(&d);
            let applied = d.apply_flows(&mut loads, &flows);
            d.sync_ring();
            d.set_loads(1.05, loads.clone());

            assert_eq!(loads, DynSmart::counts_after(&[64; 4], &flows), "{flows:?}");
            assert_eq!(applied.cuts.len(), 4, "{flows:?}");
            let moved: u64 = applied.migrations.iter().map(|m| m.cost).sum();
            assert_eq!(
                moved as u128,
                flows.iter().map(|f| f.unsigned_abs()).sum::<u128>()
            );
            let after = owners(&d);
            let changed = before
                .iter()
                .filter(|(id, node)| after[id] != **node)
                .count();
            assert_eq!(applied.relocated, changed as u64, "{flows:?}");
            assert_consistent(&d);
            assert_routing_is_right(&d);
            // one object per key: every node owns exactly its objects' keys
            for (index, bound) in d.bounds.iter().enumerate() {
                assert_eq!(
                    bound.len(255) as u64,
                    loads[index],
                    "{flows:?} {:?}",
                    d.bounds
                );
            }
        }
    }

    #[test]
    fn a_run_closing_the_ring_on_a_shared_key() {
        // node 3 and node 0 share key 0: the run 0..=3 (cut 3 -> 0 still) has 257 frame positions
        let mut d = DynSmart::new(4, 8, 2, SmartStrategy::SuccessorOnly);
        d.set_cut(3, 0, true).unwrap();
        d.sync_ring();
        assert_eq!(d.bounds[3], KeyBound::new(192, 0));
        assert_eq!(d.bounds[0], KeyBound::new(0, 63));
        let mut objects: Vec<Segment> = (0..=255u32).map(|key| seg(key as u64, key)).collect();
        objects.extend((0..4).map(|i| seg(0, 1000 + i)));
        d.ingest(1.05, objects);
        assert_consistent(&d);

        let mut loads = d.get_loads();
        let total: u64 = loads.iter().sum();
        let applied = d.apply_flows(&mut loads, &[10, -5, 7, 0]);
        d.sync_ring();
        d.set_loads(1.05, loads.clone());
        assert_eq!(loads.iter().sum::<u64>(), total);
        assert_eq!(
            applied.cuts.iter().copied().collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
        assert_eq!(d.bounds[3].upper, 0, "the still cut keeps its shared key");
        assert_eq!(d.bounds[0].lower, 0);
        assert_consistent(&d);
        assert_routing_is_right(&d);
    }
}
