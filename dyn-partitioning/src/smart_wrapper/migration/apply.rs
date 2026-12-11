//! From target counts to data moves, new bounds and new loads.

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
}

impl Applied {
    pub(super) fn merge(&mut self, other: Applied) {
        self.migrations.extend(other.migrations);
        self.relocated += other.relocated;
    }
}

impl DynSmart {
    /// Turn the target `counts` (same total as `loads`) into data moves, new bounds and new `loads`.
    /// Only the nodes around a moving cut are touched. The ring is not synced here.
    pub(super) fn apply_counts(&mut self, loads: &mut [u64], counts: &[u64]) -> Applied {
        let num_nodes = self.bounds.len();
        debug_assert_eq!(counts.len(), num_nodes);
        debug_assert_eq!(loads.len(), num_nodes);
        debug_assert_eq!(counts.iter().sum::<u64>(), loads.iter().sum::<u64>());

        // cut j (between node j and j+1) moves iff the number of objects before it changes
        let mut regions: Vec<(usize, usize)> = Vec::new();
        let mut region_start: Option<usize> = None;
        let mut shift: i128 = 0;
        for cut in 0..num_nodes - 1 {
            shift += counts[cut] as i128 - loads[cut] as i128;
            match (shift != 0, region_start) {
                (true, None) => region_start = Some(cut),
                (false, Some(start)) => {
                    regions.push((start, cut));
                    region_start = None;
                }
                _ => {}
            }
        }
        if let Some(start) = region_start {
            regions.push((start, num_nodes - 1));
        }

        let mut applied = Applied::default();
        for (first, last) in regions {
            applied.merge(self.rebuild_region(loads, first, last, &counts[first..=last]));
        }
        applied
    }

    /// Redistribute the objects of the nodes `first..=last` following `counts` (same total).
    fn rebuild_region(
        &mut self,
        loads: &mut [u64],
        first: usize,
        last: usize,
        counts: &[u64],
    ) -> Applied {
        let old: Vec<u64> = loads[first..=last].to_vec();
        let total: u64 = old.iter().sum();
        debug_assert_eq!(total, counts.iter().sum::<u64>());

        // 1) gather in node order, then a stable sort : equal keys keep the node order, so that the
        //    old layout is "ranks [P_i, P_i + old_i) belong to node i"
        let mut stream: Vec<Segment> = Vec::with_capacity(total as usize);
        for node in first..=last {
            for (_, bucket) in std::mem::take(&mut self.net.nodes[node].storage) {
                stream.extend(bucket);
            }
        }
        // the loads come from `meta`: refuse to go on if they do not describe the storage
        assert_eq!(
            stream.len() as u64,
            total,
            "loads out of sync with the storage of nodes {first}..={last}"
        );

        stream.sort_by_key(|segment| segment.sfc_key);
        let keys: Vec<u64> = stream.iter().map(|segment| segment.sfc_key).collect();

        // 2) new bounds, the outer ones do not change
        let new_bounds = Self::layout(
            &keys,
            counts,
            self.bounds[first].lower,
            self.bounds[last].upper,
        );

        // 3) objects crossing each inner cut: ranks between the old and the new cut position
        let mut migrations = Vec::new();
        let (mut old_rank, mut new_rank) = (0usize, 0usize);
        for index in 0..counts.len() - 1 {
            old_rank += old[index] as usize;
            new_rank += counts[index] as usize;

            if new_rank < old_rank {
                // the cut moves left : the tail of node `index` goes to node `index + 1`
                migrations.push(Migration {
                    from: first + index,
                    to: first + index + 1,
                    cost: (old_rank - new_rank) as u64,
                    bound: KeyBound {
                        lower: keys[new_rank],
                        upper: keys[old_rank - 1],
                    },
                });
            } else if new_rank > old_rank {
                // the cut moves right: the head of node `index + 1` goes to node `index`
                migrations.push(Migration {
                    from: first + index + 1,
                    to: first + index,
                    cost: (new_rank - old_rank) as u64,
                    bound: KeyBound {
                        lower: keys[old_rank],
                        upper: keys[new_rank - 1],
                    },
                });
            }
        }

        // objects that stay on their node : overlap of its old and new rank interval
        let mut relocated = 0u64;
        let (mut old_start, mut new_start) = (0u64, 0u64);
        for index in 0..counts.len() {
            let (old_end, new_end) = (old_start + old[index], new_start + counts[index]);
            relocated += old[index]
                - old_end
                    .min(new_end)
                    .saturating_sub(old_start.max(new_start));
            (old_start, new_start) = (old_end, new_end);
        }

        // 4) deal the objects out again (moved, never cloned)
        let mut stream = stream.into_iter();
        for (index, &count) in counts.iter().enumerate() {
            for segment in stream.by_ref().take(count as usize) {
                self.net.nodes[first + index].insert(segment);
            }
            loads[first + index] = count;
            self.bounds[first + index] = new_bounds[index];
        }
        self.fingers_stale = true;

        Applied {
            migrations,
            relocated,
        }
    }

    /// Bounds of a run of nodes from the sorted keys they hold and their target counts.
    /// `lower_first` / `upper_last` are the outer bounds of the run and are kept. A node ends at the
    /// last key it holds; the next one starts at `upper + 1`, or at `upper` (shared key) when the run
    /// of identical keys is split between them. An empty node gets the degenerate bound `[x, x]`.
    fn layout(keys: &[u64], counts: &[u64], lower_first: u64, upper_last: u64) -> Vec<KeyBound> {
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
            bounds.push(KeyBound { lower, upper });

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

            let bounds = DynSmart::layout(&keys, &counts, lower_first, upper_last);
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
        let counts = loads.clone();
        let applied = d.apply_counts(&mut loads, &counts);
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
        let mut counts = loads.clone();
        counts[0] -= 5;
        counts[1] += 5;
        d.apply_counts(&mut loads, &counts);
    }
}
