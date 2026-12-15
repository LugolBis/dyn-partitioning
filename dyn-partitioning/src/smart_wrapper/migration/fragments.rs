//! Pieces of the storage of a node: cut by rank, join, read the key of the k-th object.
//!
//! A node keeps its objects in a `BTreeMap` of buckets (aligned blocks of keys). A rebalancing only
//! changes the owner of the objects that sit between the old and the new cut of a node, so a run of
//! nodes is not emptied and dealt out again object by object (`O(objects)` insertions into a
//! `BTreeMap`). Each node is cut at the ranks of the new cuts instead (`O(buckets scanned)`, from the
//! nearest end of the node) and the pieces are joined to their new node, bucket by bucket.
//!
//! The order of the objects is the one of the ring: ascending keys, equal keys in the order they are
//! stored, and for the node that wraps around key 0 (`lower > upper`) the keys `>= lower` first, then
//! the keys `<= upper`. Nothing here needs a global sort: a bucket is only sorted (stable, by key)
//! when a cut falls inside it.

use std::collections::{BTreeMap, btree_map::Entry};

use smartnode::node::Segment;

use crate::smart_wrapper::models::KeyBound;

/// Under this number of buckets a map is merged into another one bucket by bucket (`O(log)` each)
/// instead of rebuilding the bigger one.
const MERGE_ONE_BY_ONE: usize = 64;

/// `Node::storage`: objects by bucket start key.
pub(super) type Storage = BTreeMap<u64, Vec<Segment>>;

/// Objects of one `BTreeMap` in key order. For which `len` counts objects, not buckets.
#[derive(Debug, Default)]
struct Run {
    map: Storage,
    len: usize,
}

/// Objects of a node, or of a piece of it, in ring order: one run, or two for a wrapped node.
/// Empty runs are never kept.
#[derive(Debug, Default)]
pub(super) struct Seq {
    runs: Vec<Run>,
}

/// Start of the bucket of `key`. Same rule as `smartnode::node::Node` (whose helper is private).
#[inline]
fn bucket_start(tail_bits: u8, key: u64) -> u64 {
    if tail_bits >= 63 {
        0
    } else {
        key & !((1u64 << tail_bits) - 1)
    }
}

fn count(map: &Storage) -> usize {
    map.values().map(Vec::len).sum()
}

/// Every key must lie in `[lower, upper]`. Only the extreme buckets are read: the buckets are
/// disjoint blocks of keys, so the extremes of the map are the ones of its first / last bucket.
fn check_extremes(map: &Storage, lower: u64, upper: u64, node: usize) {
    let smallest = map
        .first_key_value()
        .and_then(|(_, bucket)| bucket.iter().map(|segment| segment.sfc_key).min());
    let largest = map
        .last_key_value()
        .and_then(|(_, bucket)| bucket.iter().map(|segment| segment.sfc_key).max());

    for key in [smallest, largest].into_iter().flatten() {
        assert!(
            lower <= key && key <= upper,
            "key {key} stored outside the bound of node {node}"
        );
    }
}

/// The `index`-th smallest key of a bucket (ties are equal keys: the value does not depend on them).
fn kth_key(bucket: &[Segment], index: usize) -> u64 {
    if bucket.len() == 1 {
        return bucket[0].sfc_key;
    }
    let mut keys: Vec<u64> = bucket.iter().map(|segment| segment.sfc_key).collect();
    *keys.select_nth_unstable(index).1
}

/// Put `objects` in the bucket `key` of `map`. If the bucket already exists, `objects_first` tells
/// which side comes first in ring order (the objects of a shared bucket must stay in ring order).
fn put(map: &mut Storage, key: u64, mut objects: Vec<Segment>, objects_first: bool) {
    match map.entry(key) {
        Entry::Vacant(slot) => {
            slot.insert(objects);
        }
        Entry::Occupied(mut slot) => {
            let held = slot.get_mut();
            if objects_first {
                objects.append(held);
                *held = objects;
            } else {
                held.append(&mut objects);
            }
        }
    }
}

/// Merge `small` into `big`; `small_first`: the objects of `small` come before those of `big` in ring
/// order (they decide the order inside a bucket held by both).
fn absorb(big: &mut Storage, mut small: Storage, small_first: bool) {
    if small.len() <= MERGE_ONE_BY_ONE || small.len().saturating_mul(16) <= big.len() {
        for (key, objects) in small {
            put(big, key, objects, small_first);
        }
        return;
    }

    // `append` overwrites a bucket held by both maps: merge those first. They can only be in the span
    // of keys the two maps share, which is at most the bucket where two pieces meet.
    let span = match (
        big.first_key_value().zip(small.first_key_value()),
        big.last_key_value().zip(small.last_key_value()),
    ) {
        (Some((first_big, first_small)), Some((last_big, last_small))) => Some((
            *first_big.0.max(first_small.0),
            *last_big.0.min(last_small.0),
        )),
        _ => None,
    };

    if let Some((lower, upper)) = span.filter(|(lower, upper)| lower <= upper) {
        let shared: Vec<u64> = small
            .range(lower..=upper)
            .map(|(key, _)| *key)
            .filter(|key| big.contains_key(key))
            .collect();

        for key in shared {
            if let Some(objects) = small.remove(&key) {
                put(big, key, objects, small_first);
            }
        }
    }
    big.append(&mut small);
}

/// `left` then `right`, in ring order.
fn join(left: Storage, right: Storage) -> Storage {
    if left.is_empty() {
        return right;
    }
    if right.is_empty() {
        return left;
    }

    // always rebuild the bigger map the least: the smaller one is poured into it
    if right.len() <= left.len() {
        let mut big = left;
        absorb(&mut big, right, false);
        big
    } else {
        let mut big = right;
        absorb(&mut big, left, true);
        big
    }
}

impl Run {
    /// `(bucket key, index in that bucket in key order)` of the object of rank `rank`. The buckets are
    /// scanned from the end that is the nearest to `rank`.
    fn locate(&self, rank: usize) -> (u64, usize) {
        assert!(
            rank < self.len,
            "rank {rank} is outside the {} objects of the run",
            self.len
        );

        if rank < self.len - rank {
            let mut before = 0;
            for (&key, bucket) in &self.map {
                if rank < before + bucket.len() {
                    return (key, rank - before);
                }
                before += bucket.len();
            }
        } else {
            let mut end = self.len;
            for (&key, bucket) in self.map.iter().rev() {
                let start = end - bucket.len();
                if rank >= start {
                    return (key, rank - start);
                }
                end = start;
            }
        }
        unreachable!("the run holds fewer than {} objects", self.len)
    }

    fn key_at(&self, rank: usize) -> u64 {
        let (bucket, index) = self.locate(rank);
        kth_key(&self.map[&bucket], index)
    }

    /// Keep the first `at` objects (`0 < at < len`) and return the others.
    fn split_off(&mut self, at: usize) -> Run {
        let (bucket, index) = self.locate(at);
        let mut tail = self.map.split_off(&bucket);

        if index > 0 {
            // the cut is inside this bucket: its first `index` objects (by key) stay here
            let objects = tail.get_mut(&bucket).expect("located bucket");
            objects.sort_by_key(|segment| segment.sfc_key);
            let rest = objects.split_off(index);
            let head = std::mem::replace(objects, rest);
            self.map.insert(bucket, head);
        }

        let moved = Run {
            map: tail,
            len: self.len - at,
        };
        self.len = at;
        moved
    }
}

impl Seq {
    /// Objects of the node `node`, whose arc is `bound`, in ring order.
    ///
    /// # Panics
    /// If a stored key is outside `bound`. Only the extreme keys are checked.
    pub(super) fn from_storage(map: Storage, bound: KeyBound, tail_bits: u8, node: usize) -> Seq {
        if map.is_empty() {
            return Seq::default();
        }

        if !bound.is_wrapped() {
            check_extremes(&map, bound.lower, bound.upper, node);
            let len = count(&map);
            return Seq {
                runs: vec![Run { map, len }],
            };
        }

        // wrapped arc `[lower, key_max] ∪ [0, upper]`: clockwise, the keys `>= lower` come first
        let start = bucket_start(tail_bits, bound.lower);
        let mut low = map;
        let mut high = low.split_off(&start);

        // the bucket of `lower` can hold keys of both sides
        let mixed = high
            .get(&start)
            .is_some_and(|bucket| bucket.iter().any(|segment| segment.sfc_key < bound.lower));
        if mixed {
            let bucket = high.remove(&start).expect("bucket of the lower bound");
            let (keep, below): (Vec<Segment>, Vec<Segment>) = bucket
                .into_iter()
                .partition(|segment| segment.sfc_key >= bound.lower);
            if !keep.is_empty() {
                high.insert(start, keep);
            }
            low.insert(start, below);
        }

        check_extremes(&high, bound.lower, u64::MAX, node);
        check_extremes(&low, 0, bound.upper, node);

        let runs = [high, low]
            .into_iter()
            .map(|map| Run {
                len: count(&map),
                map,
            })
            .filter(|run| run.len > 0)
            .collect();
        Seq { runs }
    }

    pub(super) fn len(&self) -> usize {
        self.runs.iter().map(|run| run.len).sum()
    }

    /// Key of the object of rank `rank`. Does not modify anything.
    pub(super) fn key_at(&self, rank: usize) -> u64 {
        let mut before = 0;
        for run in &self.runs {
            if rank < before + run.len {
                return run.key_at(rank - before);
            }
            before += run.len;
        }
        panic!("rank {rank} is outside the {before} objects of the node")
    }

    /// Keep the first `at` objects and return the others.
    pub(super) fn split_off(&mut self, at: usize) -> Seq {
        let mut before = 0;
        let mut index = 0;
        while index < self.runs.len() && before + self.runs[index].len <= at {
            before += self.runs[index].len;
            index += 1;
        }
        if index == self.runs.len() {
            return Seq::default();
        }

        let mut tail = Vec::new();
        if at > before {
            tail.push(self.runs[index].split_off(at - before));
            index += 1;
        }
        tail.extend(self.runs.drain(index..));
        Seq { runs: tail }
    }

    /// Put `other` after `self`.
    pub(super) fn append(&mut self, other: Seq) {
        self.runs.extend(other.runs);
    }

    pub(super) fn into_storage(self) -> Storage {
        self.runs
            .into_iter()
            .map(|run| run.map)
            .reduce(join)
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::smart_wrapper::migration::core::test_utils::{Lcg, seg};

    const TAIL_BITS: u8 = 2;

    /// Objects with the ids `0, 1, ...` in the order of `keys`, stored by bucket.
    fn storage(keys: &[u64]) -> Storage {
        let mut map = Storage::new();
        for (id, &key) in keys.iter().enumerate() {
            map.entry(bucket_start(TAIL_BITS, key))
                .or_default()
                .push(seg(key, id as u32));
        }
        map
    }

    /// `(key, id)` of every object, in the order of the runs and of the buckets.
    fn flat(seq: &Seq) -> Vec<(u64, u32)> {
        seq.runs
            .iter()
            .flat_map(|run| run.map.values().flatten())
            .map(|segment| (segment.sfc_key, segment.segment_id))
            .collect()
    }

    /// Ring order of a plain node: by key, equal keys in the order they were stored.
    fn ring_order(mut objects: Vec<(u64, u32)>) -> Vec<(u64, u32)> {
        objects.sort_by_key(|(key, _)| *key); // stable
        objects
    }

    fn whole(keys: &[u64]) -> Seq {
        Seq::from_storage(storage(keys), KeyBound::new(0, 255), TAIL_BITS, 0)
    }

    #[test]
    fn rank_and_cut_inside_a_bucket() {
        // keys 4..7 share one bucket, stored in a scrambled order, with equal keys
        let keys = [5u64, 4, 7, 6, 6, 9, 9, 9, 20];
        let reference = ring_order(flat(&whole(&keys)));
        for (rank, &(key, _)) in reference.iter().enumerate() {
            assert_eq!(whole(&keys).key_at(rank), key, "rank {rank}");
        }

        for at in 1..keys.len() {
            let mut left = whole(&keys);
            let right = left.split_off(at);
            assert_eq!((left.len(), right.len()), (at, keys.len() - at));
            // the first `at` objects of the ring order stay, equal keys keep their stored order
            assert_eq!(ring_order(flat(&left)), reference[..at], "cut at {at}");
            assert_eq!(ring_order(flat(&right)), reference[at..], "cut at {at}");
        }
    }

    #[test]
    fn cut_then_join_gives_back_the_same_objects() {
        let mut rng = Lcg(42);
        for _ in 0..500 {
            let total = 1 + rng.next(80) as usize;
            let keys: Vec<u64> = (0..total).map(|_| rng.next(60)).collect();
            let seq = whole(&keys);
            let reference = ring_order(flat(&seq));

            // cut at several ranks from the back, like the rebuild does
            let mut cuts: Vec<usize> = (0..rng.next(5))
                .map(|_| rng.next(total as u64) as usize)
                .filter(|&at| at > 0)
                .collect();
            cuts.sort_unstable();
            cuts.dedup();

            let mut rest = seq;
            let mut pieces = Vec::new();
            for &at in cuts.iter().rev() {
                pieces.push(rest.split_off(at));
            }
            pieces.push(rest);
            pieces.reverse();
            assert_eq!(pieces.iter().map(Seq::len).sum::<usize>(), total);

            let mut joined = Seq::default();
            for piece in pieces {
                joined.append(piece);
            }
            let map = joined.into_storage();
            assert_eq!(count(&map), total);
            for (bucket, objects) in &map {
                assert!(!objects.is_empty());
                assert!(
                    objects
                        .iter()
                        .all(|s| bucket_start(TAIL_BITS, s.sfc_key) == *bucket)
                );
            }

            let mut got: Vec<(u64, u32)> = map
                .values()
                .flatten()
                .map(|s| (s.sfc_key, s.segment_id))
                .collect();
            got.sort_by_key(|(_, id)| *id);
            let mut want = reference;
            want.sort_by_key(|(_, id)| *id);
            assert_eq!(got, want);
        }
    }

    #[test]
    fn a_wrapped_node_reads_its_high_keys_first() {
        // arc [250, 5] of the ring [0, 255], buckets of 4 keys
        let keys = [1u64, 250, 3, 252, 255, 0, 5, 251];
        let seq = Seq::from_storage(storage(&keys), KeyBound::new(250, 5), TAIL_BITS, 3);
        assert_eq!(seq.runs.len(), 2);
        let order: Vec<u64> = (0..keys.len()).map(|rank| seq.key_at(rank)).collect();
        assert_eq!(order, vec![250, 251, 252, 255, 0, 1, 3, 5]);

        // arc [2, 1] owns the whole ring but the gap between 1 and 2: the bucket 0..3 holds both sides
        let keys = [0u64, 1, 2, 3];
        let seq = Seq::from_storage(storage(&keys), KeyBound::new(2, 1), TAIL_BITS, 0);
        let order: Vec<u64> = (0..keys.len()).map(|rank| seq.key_at(rank)).collect();
        assert_eq!(order, vec![2, 3, 0, 1]);

        let mut seq = Seq::from_storage(storage(&keys), KeyBound::new(2, 1), TAIL_BITS, 0);
        let tail = seq.split_off(3);
        assert_eq!(seq.len(), 3);
        assert_eq!(flat(&tail), vec![(1, 1)]);
    }

    #[test]
    #[should_panic(expected = "stored outside the bound of node 7")]
    fn a_key_outside_the_arc_is_refused() {
        Seq::from_storage(storage(&[10, 200]), KeyBound::new(0, 100), TAIL_BITS, 7);
    }

    #[test]
    fn join_keeps_a_shared_bucket_in_ring_order() {
        let ids = |map: &Storage, bucket: u64| -> Vec<u32> {
            map[&bucket].iter().map(|s| s.segment_id).collect()
        };
        // objects 1 and 2 (keys 5, 6) are before object 99 (key 7) in the ring: same bucket 4
        let left = storage(&[1, 5, 6]);
        let mut right = Storage::new();
        right.entry(4).or_default().push(seg(7, 99));
        assert_eq!(ids(&join(left.clone(), right.clone()), 4), vec![1, 2, 99]);

        // few buckets poured into a big one on its right, bucket by bucket
        let mut big = Storage::new();
        for k in 0..100u64 {
            big.entry(4 * k + 400)
                .or_default()
                .push(seg(4 * k + 400, 1000 + k as u32));
        }
        big.entry(4).or_default().push(seg(7, 99));
        let joined = join(left, big);
        assert_eq!(ids(&joined, 4), vec![1, 2, 99]);
        assert_eq!(count(&joined), 3 + 101);

        // two big maps that meet in one bucket: rebuilt with `append`, in both size orders
        let run = |from: u64, to: u64, id: u32| -> Storage {
            (from..to)
                .map(|k| (4 * k, vec![seg(4 * k, id + k as u32)]))
                .collect()
        };
        for (left, right) in [
            (run(0, 100, 0), run(99, 199, 1000)),
            (run(0, 100, 0), run(99, 249, 1000)),
        ] {
            let expected = count(&left) + count(&right);
            let joined = join(left, right);
            assert_eq!(count(&joined), expected);
            assert_eq!(ids(&joined, 396), vec![99, 1099]);
            assert!(joined.keys().zip(joined.keys().skip(1)).all(|(a, b)| a < b));
        }
    }
}
