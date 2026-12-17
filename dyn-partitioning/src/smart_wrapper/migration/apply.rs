//! From flows across the cuts to data moves, new bounds and new loads.
//!
//! A rebalancing is described by its FLOWS: `flows[j]` is the net number of objects that cross the
//! cut `j`, between node `j` and its ring successor `(j + 1) % n` (positive: `j -> j + 1`,
//! negative: `j + 1 -> j`). Every cut can move, the cut `n-1 -> 0` included: the objects are laid
//! out in an unrolled frame (clockwise positions from the start of a run of nodes, no wrap-around),
//! the linear layout is computed there, and the bounds are folded back onto the ring, wrapping
//! when they cross key 0.
//!
//! The runs of consecutive moving cuts are independent, and so are the nodes inside a run, so the
//! work is spread over all the cores (rayon):
//!  1. the storage of every node of every run is taken out (a pointer move),
//!  2. each run is planned: counts, the key of the few ranks that decide the new bounds and the
//!     migrations log, new bounds (parallel over the runs and over the nodes),
//!  3. each node is cut at the ranks of the new cuts, from the nearest end (see `fragments`): the
//!     objects that stay in a node are never touched, a whole stretch of buckets that changes
//!     node moves as one `BTreeMap`,
//!  4. the pieces are joined to their new node (parallel over the nodes).
//!
//! The result is exactly the layout of a global sort of the run (ring order, equal keys in node
//! order) cut at the new counts, which is what `reference_rebuild_region` (tests) computes.

use rayon::prelude::*;

use super::fragments::{Seq, Storage};
use crate::smart_wrapper::{
    core::DynSmart,
    migration::flows::{Applied, Cutting, Layout, NODES_PER_TASK, Taken, min_len, prefix},
    models::{KeyBound, Migration},
};

impl DynSmart {
    /// Apply `flows` (one per cut, see the module doc): data moves, new bounds, new `loads`.
    /// Only the nodes around a moving cut are touched. The ring is not synced here.
    pub(super) fn apply_flows(&mut self, loads: &mut [u64], flows: &[i128]) -> Applied {
        let num_nodes = self.bounds.len();
        debug_assert_eq!(flows.len(), num_nodes);
        debug_assert_eq!(loads.len(), num_nodes);

        let Some(still) = flows.iter().position(|&flow| flow == 0) else {
            // every cut moves: one region over the whole ring, closed by the cut n-1 -> 0
            return self.rebuild_regions(loads, flows, &[(0, num_nodes)]);
        };

        // runs of moving cuts, read clockwise from a still cut: a run of cuts `c..c+k` rebuilds the
        // nodes `c..=c+k` (k + 1 nodes, at most n when all the other cuts move)
        let mut regions: Vec<(usize, usize)> = Vec::new(); // (first node, number of nodes)
        let mut run: Option<(usize, usize)> = None; // (first cut, number of cuts)
        for step in 1..=num_nodes {
            let cut = (still + step) % num_nodes;
            if flows[cut] != 0 {
                run = Some(run.map_or((cut, 1), |(first, len)| (first, len + 1)));
            } else if let Some((first, len)) = run.take() {
                regions.push((first, len + 1));
            }
        }
        self.rebuild_regions(loads, flows, &regions)
    }

    /// Redistribute the objects of each region `(first, len)`: the `len` nodes `first, first+1, ...`
    /// (ring order) following `flows`. The cuts inside the run move; the cut that enters the run
    /// (`first - 1 -> first`) moves too only when the run is the whole ring (`len == n`) and its flow
    /// is not 0; otherwise the outer bounds do not change. The regions do not share any node.
    fn rebuild_regions(
        &mut self,
        loads: &mut [u64],
        flows: &[i128],
        regions: &[(usize, usize)],
    ) -> Applied {
        if regions.is_empty() {
            return Applied::default();
        }
        let num_nodes = self.bounds.len();

        // 1) the storages leave the nodes (the loads, not the storages, drive the plan)
        let taken: Vec<Taken> = regions
            .iter()
            .map(|&(first, len)| Taken {
                first,
                len,
                storages: (0..len)
                    .map(|step| {
                        std::mem::take(&mut self.net.nodes[(first + step) % num_nodes].storage)
                    })
                    .collect(),
            })
            .collect();

        // 2) new layout of each region
        let objects: u64 = regions
            .iter()
            .flat_map(|&(first, len)| (0..len).map(move |step| (first + step) % num_nodes))
            .map(|index| loads[index])
            .sum();
        let min_regions = min_len(objects as usize);
        let planned: Vec<(Layout, Cutting)> = {
            let (this, current): (&DynSmart, &[u64]) = (self, loads);
            taken
                .into_par_iter()
                .with_min_len(min_regions)
                .map(|run| this.plan_region(run, current, flows))
                .collect()
        };
        let (layouts, cuttings): (Vec<Layout>, Vec<Cutting>) = planned.into_iter().unzip();

        // 3) + 4) cut the nodes, join the pieces to their new node
        let dealt: Vec<(Vec<Storage>, u64)> = cuttings
            .into_par_iter()
            .with_min_len(min_regions)
            .map(Cutting::deal)
            .collect();

        // 5) put everything back
        let mut applied = Applied::default();
        for (layout, (storages, relocated)) in layouts.into_iter().zip(dealt) {
            for (step, storage) in storages.into_iter().enumerate() {
                let index = (layout.first + step) % num_nodes;
                self.net.nodes[index].storage = storage;
                loads[index] = layout.counts[step];
                self.bounds[index] = layout.bounds[step];
                debug_assert_eq!(self.net.nodes[index].data_len() as u64, loads[index]);
            }
            applied.merge(Applied {
                migrations: layout.migrations,
                relocated,
                cuts: layout.cuts.into_iter().collect(),
            });
        }
        self.refresh_origin();
        self.fingers_stale = true;
        applied
    }

    /// Decide the new layout of one run of nodes (no object moves here).
    ///
    /// The old layout is "ranks `[P_i, P_i + old_i)` belong to node i", in ring order (equal keys: node
    /// order). The new one is the same ranks cut at the new counts. When the cut that closes the run
    /// moves, the stream is turned so that it starts with the first object of `first` in the new
    /// layout, and the closing cut is set right after the last object, like any other cut: logical rank
    /// `r` is the rank `(r + cutpoint) % size` of the old layout, and the turned objects are one frame
    /// (`ring`) further. Only the objects at the ranks that decide the bounds or the migrations log are
    /// read; they are found in parallel.
    fn plan_region(&self, run: Taken, loads: &[u64], flows: &[i128]) -> (Layout, Cutting) {
        let Taken {
            first,
            len,
            storages,
        } = run;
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
        let size = total as usize;

        // the objects of each node in ring order; the loads come from `meta`: refuse to go on if
        // they do not describe the storage
        let seqs: Vec<Seq> = storages
            .into_par_iter()
            .with_min_len(NODES_PER_TASK)
            .enumerate()
            .map(|(step, storage)| {
                let index = node_of(step);
                let tail_bits = self.net.nodes[index].tail_bits;
                Seq::from_storage(storage, self.bounds[index], tail_bits, index)
            })
            .collect();
        assert!(
            seqs.iter()
                .enumerate()
                .all(|(step, seq)| seq.len() as u64 == loads[node_of(step)]),
            "loads out of sync with the storage of nodes {first}..+{len}"
        );

        let old_prefix = prefix(seqs.iter().map(Seq::len));
        let new_prefix = prefix(counts.iter().map(|&count| count as usize));
        let starts = self.frame_starts(first, len);
        let last_step = len - 1;

        // the closing cut moves: `turn` objects go from one end of the run to the other
        let turn = closing.unsigned_abs() as usize;
        if closing != 0 {
            assert!(
                turn <= size,
                "flow {closing} across cut {closing_cut} exceeds {size} objects"
            );
        }
        let cutpoint = match closing.signum() {
            1 => size - turn, // the tail of the last node goes to the head of `first`
            -1 => turn,       // the head of `first` goes to the tail of the last node
            _ => 0,
        };

        // objects crossing each cut: ranks between the new cut and the old one (`new + flow`), read
        // round the stream, because the objects in transit can cross the closing cut as well
        let mut moves: Vec<(usize, usize, usize, usize, usize)> = Vec::new(); // (cut, from, to, rank, cost)
        let last_rank = |rank: usize, cost: usize| (rank + cost - 1) % size;
        let mut new_rank = 0usize;
        for (step, &count) in counts[..last_step].iter().enumerate() {
            new_rank += count as usize;
            let cut = node_of(step);
            let flow = flows[cut];
            let shift = flow.unsigned_abs() as usize;
            if flow > 0 {
                // the cut moves back: the tail of `step` goes to `step + 1`
                moves.push((cut, cut, node_of(step + 1), new_rank % size, shift));
            } else if flow < 0 {
                // the cut moves forward: the head of `step + 1` goes to `step`
                let rank = (new_rank as i128 + flow).rem_euclid(size as i128) as usize;
                moves.push((cut, node_of(step + 1), cut, rank, shift));
            }
        }
        if closing > 0 {
            moves.push((closing_cut, node_of(last_step), first, 0, turn));
        } else if closing < 0 {
            moves.push((closing_cut, first, node_of(last_step), size - turn, turn));
        }

        // ranks whose position or key is needed: around each new cut (the node ends at the last
        // position it holds, and may share it with the next one), the ends of each migration, and
        // the ends of the turned stream
        let mut wanted: Vec<usize> = Vec::new();
        let mut offset = 0usize;
        for &count in &counts[..last_step] {
            offset += count as usize;
            if count != 0 {
                wanted.push(offset - 1);
            }
            if offset < size {
                wanted.push(offset);
            }
        }
        for &(_, _, _, rank, cost) in &moves {
            wanted.push(rank);
            wanted.push(last_rank(rank, cost));
        }
        if closing != 0 {
            wanted.extend([0, size - 1]);
        }
        wanted.sort_unstable();
        wanted.dedup();

        // (rank, clockwise position in the frame of the run, key)
        let table: Vec<(usize, i128, u64)> = wanted
            .par_iter()
            .with_min_len(4 * NODES_PER_TASK)
            .map(|&rank| {
                let old_rank = (rank + cutpoint) % size;
                let step = old_prefix.partition_point(|&start| start <= old_rank) - 1;
                let key = seqs[step].key_at(old_rank - old_prefix[step]);
                let position = self.frame_position(node_of(step), starts[step], key);
                let turned = if closing > 0 && rank < turn {
                    -ring
                } else if closing < 0 && rank >= size - turn {
                    ring
                } else {
                    0
                };
                (rank, position + turned, key)
            })
            .collect();
        let entry = |rank: usize| {
            let at = table
                .binary_search_by_key(&rank, |entry| entry.0)
                .expect("rank was not requested");
            table[at]
        };
        let position_at = |rank: usize| entry(rank).1;

        // outer bounds of the frame. Kept, unless the closing cut moves: then the closing cut is set
        // right after the last object of the turned stream.
        let (lower_first, upper_last) = if closing == 0 {
            let last = self.bounds[node_of(last_step)];
            (0, starts[last_step] + last.len(key_max) as i128 - 1)
        } else {
            let (head, tail) = (position_at(0), position_at(size - 1));
            let lower = if head + ring == tail {
                head
            } else {
                tail + 1 - ring
            };
            (lower, tail)
        };

        // new bounds, folded back onto the ring
        let frame_lower = self.bounds[first].lower;
        let bounds: Vec<KeyBound> =
            Self::layout_by(&position_at, size, &counts, lower_first, upper_last)
                .into_iter()
                .map(|(lower, upper)| self.frame_bound(frame_lower, lower, upper))
                .collect();

        let mut cuts = Vec::with_capacity(moves.len());
        let migrations = moves
            .into_iter()
            .map(|(cut, from, to, rank, cost)| {
                cuts.push(cut);
                Migration {
                    from,
                    to,
                    cost: cost as u64,
                    bound: KeyBound::new(entry(rank).2, entry(last_rank(rank, cost)).2),
                }
            })
            .collect();

        (
            Layout {
                first,
                counts,
                bounds,
                migrations,
                cuts,
            },
            Cutting {
                seqs,
                old_prefix,
                new_prefix,
                cutpoint,
            },
        )
    }

    /// Bounds of a run of nodes from the sorted frame positions they hold and their target counts.
    /// `lower_first` / `upper_last` are the outer bounds of the run and are kept. A node ends at the
    /// last position it holds; the next one starts at `upper + 1`, or at `upper` (shared key) when
    /// the run of identical keys is split between them. An empty node gets the degenerate `[x, x]`.
    #[cfg(test)]
    fn layout(
        keys: &[i128],
        counts: &[u64],
        lower_first: i128,
        upper_last: i128,
    ) -> Vec<(i128, i128)> {
        Self::layout_by(
            &|rank| keys[rank],
            keys.len(),
            counts,
            lower_first,
            upper_last,
        )
    }

    /// `layout` with the sorted positions behind a function: only a few of them are read, around the
    /// cuts. `position(rank)` is the position of the object of rank `rank` (`rank < total`).
    fn layout_by(
        position: &impl Fn(usize) -> i128,
        total: usize,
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
                position(offset - 1)
            };
            bounds.push((lower, upper));

            if !is_last {
                let shared = count == 0
                    || upper >= upper_last
                    || (offset < total && position(offset) == upper);
                lower = if shared { upper } else { upper + 1 };
            }
        }
        bounds
    }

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

    /// `counts_after` would not panic: no node gives more objects than it holds.
    #[cfg(test)]
    pub(super) fn counts_after_checked(loads: &[u64], flows: &[i128]) -> bool {
        let num_nodes = loads.len();
        (0..num_nodes).all(|index| {
            loads[index] as i128 - flows[index] + flows[(index + num_nodes - 1) % num_nodes] >= 0
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::core::test_utils::*;
    use super::*;
    use crate::smart_wrapper::migration::flows::{cheapest_circulation, flows_from_counts};
    use crate::smart_wrapper::models::SmartStrategy;
    use smartnode::node::Segment;

    /// The sequential implementation the parallel one replaced: every object of the run goes through
    /// one sorted `Vec` and is dealt out again. Kept to check the rebuild against it.
    mod reference {
        use std::collections::BTreeSet;

        use super::*;

        impl DynSmart {
            /// Apply `flows` (one per cut, see the module doc): data moves, new bounds, new `loads`.
            /// Only the nodes around a moving cut are touched. The ring is not synced here.
            pub(super) fn reference_apply_flows(
                &mut self,
                loads: &mut [u64],
                flows: &[i128],
            ) -> Applied {
                let num_nodes = self.bounds.len();
                debug_assert_eq!(flows.len(), num_nodes);
                debug_assert_eq!(loads.len(), num_nodes);

                let mut applied = Applied::default();
                let Some(still) = flows.iter().position(|&flow| flow == 0) else {
                    // every cut moves: one region over the whole ring, closed by the cut n-1 -> 0
                    applied.merge(self.reference_rebuild_region(loads, 0, num_nodes, flows));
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
                        applied.merge(self.reference_rebuild_region(loads, first, len + 1, flows));
                    }
                }
                applied
            }

            /// Redistribute the objects of the `len` nodes `first, first+1, ...` (ring order) following
            /// `flows`. The cuts inside the run move; the cut that enters the run (`first - 1 -> first`) moves
            /// too only when the run is the whole ring (`len == n`) and its flow is not 0; otherwise the
            /// outer bounds do not change.
            fn reference_rebuild_region(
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
                // `ranks` can go past the ends of the stream, which is a ring
                let mut moved =
                    |cut: usize, from: usize, to: usize, ranks: std::ops::Range<i128>| {
                        let key = |rank: i128| {
                            stream[rank.rem_euclid(stream.len() as i128) as usize]
                                .2
                                .sfc_key
                        };
                        cuts.insert(cut);
                        migrations.push(Migration {
                            from,
                            to,
                            cost: (ranks.end - ranks.start) as u64,
                            bound: KeyBound::new(key(ranks.start), key(ranks.end - 1)),
                        });
                    };
                let mut new_rank = 0i128;
                for (step, &count) in counts[..last_step].iter().enumerate() {
                    new_rank += count as i128;
                    let cut = node_of(step);
                    let flow = flows[cut];
                    if flow > 0 {
                        // the cut moves back: the tail of `step` goes to `step + 1`
                        moved(cut, cut, node_of(step + 1), new_rank..new_rank + flow);
                    } else if flow < 0 {
                        // the cut moves forward: the head of `step + 1` goes to `step`
                        moved(cut, node_of(step + 1), cut, new_rank + flow..new_rank);
                    }
                }
                let size = stream.len() as i128;
                if closing > 0 {
                    moved(closing_cut, node_of(last_step), first, 0..closing);
                } else if closing < 0 {
                    moved(closing_cut, first, node_of(last_step), size + closing..size);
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
                    self.bounds[index] = self.frame_bound(frame_lower, lower, upper);
                }
                self.refresh_origin();
                self.fingers_stale = true;

                Applied {
                    migrations,
                    relocated,
                    cuts,
                }
            }
        }
    }

    /// Both implementations from the same state, then the same flows: same bounds, loads, migrations
    /// log and same objects on every node, after several rounds (wrapped nodes, shared keys, runs that
    /// close the ring, empty nodes included).
    #[test]
    fn rebuild_matches_the_sequential_reference() {
        fn build(n: usize, seed: u64) -> DynSmart {
            let mut rng = Lcg(seed);
            let mut id = 0;
            let mut d = DynSmart::new(n, 8, 2, SmartStrategy::SuccessorOnly);
            let hot = rng.next(200);
            let groups = [
                (0, 255, 20 + rng.next(120) as usize),
                (hot, hot + rng.next(50), rng.next(200) as usize),
                (100, 100, rng.next(60) as usize), // duplicates
                (240, 255, rng.next(80) as usize),
                (0, 10, rng.next(80) as usize),
                (255, 255, rng.next(30) as usize),
            ];
            d.ingest(1.05, batch(&mut rng, &groups, &mut id));
            d
        }

        /// Flows that keep every count >= 0, some of them 0 (separate runs).
        fn random_flows(rng: &mut Lcg, loads: &[u64]) -> Vec<i128> {
            let n = loads.len();
            for _ in 0..200 {
                let reach = 1 + rng.next(60);
                let flows: Vec<i128> = (0..n)
                    .map(|_| {
                        if rng.next(10) < 3 {
                            0
                        } else {
                            rng.next(2 * reach + 1) as i128 - reach as i128
                        }
                    })
                    .collect();
                if DynSmart::counts_after_checked(loads, &flows) {
                    return flows;
                }
            }
            vec![0; n]
        }

        fn migrations(applied: &Applied) -> Vec<(usize, usize, u64, KeyBound)> {
            applied
                .migrations
                .iter()
                .map(|m| (m.from, m.to, m.cost, m.bound))
                .collect()
        }

        fn contents(d: &DynSmart) -> Vec<Vec<u32>> {
            d.net
                .nodes
                .iter()
                .map(|node| {
                    let mut ids: Vec<u32> = node.iter_segments().map(|s| s.segment_id).collect();
                    ids.sort_unstable();
                    ids
                })
                .collect()
        }

        let mut rng = Lcg(2024);
        let (mut rotated, mut wrapped, mut runs) = (0, 0, 0);
        for case in 0..400 {
            let n = [2usize, 3, 4, 8, 16][rng.next(5) as usize];
            let seed = rng.next(1_000_000);
            let (mut fast, mut slow) = (build(n, seed), build(n, seed));
            let mut id = 100_000;

            for round in 0..5 {
                let mut loads_fast = fast.get_loads();
                let mut loads_slow = slow.get_loads();
                assert_eq!(loads_fast, loads_slow);
                let flows = random_flows(&mut rng, &loads_fast);
                rotated += usize::from(flows.iter().all(|&flow| flow != 0));
                runs += usize::from(flows.iter().any(|&flow| flow != 0));

                let got = fast.apply_flows(&mut loads_fast, &flows);
                let want = slow.reference_apply_flows(&mut loads_slow, &flows);
                let context = format!("case {case} round {round} n={n} flows={flows:?}");

                assert_eq!(fast.bounds, slow.bounds, "{context}");
                assert_eq!(loads_fast, loads_slow, "{context}");
                assert_eq!(got.relocated, want.relocated, "{context}");
                assert_eq!(got.cuts, want.cuts, "{context}");
                assert_eq!(migrations(&got), migrations(&want), "{context}");
                assert_eq!(contents(&fast), contents(&slow), "{context}");
                assert_eq!(fast.origin, slow.origin, "{context}");

                for (d, loads) in [(&mut fast, &loads_fast), (&mut slow, &loads_slow)] {
                    d.sync_ring();
                    d.set_loads(1.05, loads.clone());
                    assert_consistent(d);
                }
                wrapped += usize::from(fast.bounds.iter().any(|bound| bound.is_wrapped()));

                // new objects land on both, the next round starts from a state with shared keys
                let fresh = batch(
                    &mut rng,
                    &[(0, 255, 30), (100, 100, 10), (250, 255, 20), (0, 5, 20)],
                    &mut id,
                );
                let copy: Vec<_> = fresh.clone();
                fast.ingest(1.05, fresh);
                slow.ingest(1.05, copy);
            }
            assert_routing_is_right(&fast);
        }
        assert!(runs > 800, "only {runs} rounds moved something");
        assert!(rotated > 20, "only {rotated} rounds moved every cut");
        assert!(
            wrapped > 300,
            "only {wrapped} rounds ended with a wrapped bound"
        );
    }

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
    fn objects_in_transit_cross_the_closing_cut() {
        // every cut moves and a node at the end of the run passes on more than it held: what crosses
        // the inner cuts starts (or ends) beyond the closing cut 3 -> 0. One object per key.
        type Moves = [(usize, usize, u64, KeyBound); 4];
        let cases: [([i128; 4], [u64; 4], Moves); 2] = [
            (
                // node 0 holds 64 objects and sends 100 to node 3
                [-80, -20, 30, -100],
                [44, 4, 14, 194],
                [
                    (1, 0, 80, KeyBound::new(64, 143)),
                    (2, 1, 20, KeyBound::new(128, 147)),
                    (2, 3, 30, KeyBound::new(162, 191)),
                    (0, 3, 100, KeyBound::new(0, 99)),
                ],
            ),
            (
                // node 3 holds 64 objects and sends 100 to node 0
                [-30, 20, 80, 100],
                [194, 14, 4, 44],
                [
                    (1, 0, 30, KeyBound::new(64, 93)),
                    (1, 2, 20, KeyBound::new(108, 127)),
                    (2, 3, 80, KeyBound::new(112, 191)),
                    (3, 0, 100, KeyBound::new(156, 255)),
                ],
            ),
        ];
        for (flows, counts, moves) in cases {
            let mut d = one_per_key(SmartStrategy::SuccessorOnly);
            let mut loads = d.get_loads();
            let applied = d.apply_flows(&mut loads, &flows);
            d.sync_ring();
            d.set_loads(1.05, loads.clone());

            assert_eq!(loads, counts, "{flows:?}");
            let logged: Vec<_> = applied
                .migrations
                .iter()
                .map(|m| (m.from, m.to, m.cost, m.bound))
                .collect();
            assert_eq!(logged, moves, "{flows:?}");
            assert_consistent(&d);
            assert_routing_is_right(&d);
        }
    }

    #[test]
    fn one_node_owns_the_whole_ring_and_shares_its_last_key() {
        // all the objects on one key, and the closing cut moves: the key is on both ends of the frame,
        // and the arc of the node that holds both must not read as this single key
        for key in [0u64, 100, 255] {
            let mut d = DynSmart::new(3, 8, 2, SmartStrategy::SuccessorOnly);
            d.ingest(1.05, (0..30).map(|id| seg(key, id)).collect());
            let mut loads = d.get_loads();
            let hot = loads.iter().position(|&load| load == 30).unwrap();
            // 12 objects to the successor, which passes 2 of them on, and 8 to the predecessor
            let mut flows = [0i128; 3];
            flows[hot] = 12;
            flows[(hot + 1) % 3] = 2;
            flows[(hot + 2) % 3] = -8;
            d.apply_flows(&mut loads, &flows);
            d.sync_ring();
            d.set_loads(1.05, loads.clone());

            assert_eq!(loads, vec![10; 3], "key {key}");
            let lengths: u128 = d.bounds.iter().map(|bound| bound.len(255)).sum();
            assert_eq!(lengths, 256 + 2, "key {key}: {:?}", d.bounds);
            assert_consistent(&d);
            assert_eq!(d.candidates(key).count(), 3, "key {key}");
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
