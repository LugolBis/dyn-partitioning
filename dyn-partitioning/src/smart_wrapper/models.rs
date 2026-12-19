use serde::Deserialize;
use smartnode::node::Segment;

/// Closed arc of the key ring `[0, key_max]`, read clockwise from `lower` to `upper` (both included).
///  - `lower <= upper`: the plain interval `[lower, upper]`,
///  - `lower > upper`: the arc crosses the end of the ring, i.e. `[lower, key_max] ∪ [0, upper]`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyBound {
    pub lower: u64,
    pub upper: u64,
}

#[derive(Debug, Clone)]
pub struct Migration {
    /// Node index on the ring, from which the data will be migrate
    pub from: usize,
    /// Node index on the ring, to which the data will be migrate (`from ± 1` modulo the ring size)
    pub to: usize,
    /// Count of object migrated (for a split run, `bound` + `cost` define the move)
    pub cost: u64,
    /// Bound of keys who are migrated (wrapped when the moved objects straddle key 0)
    pub bound: KeyBound,
}

/// History of a node: one entry per round (= one `ingest` call), all vectors have the same length.
#[derive(Debug, Clone, Default)]
pub struct NodeMeta {
    /// Count of objects stored at each round
    pub objects_count: Vec<u64>,
    /// $L_n = |O_n| - T/N$
    pub l_imb: Vec<f64>,
    /// Consecutive rounds with load > Lhigh
    pub breach_streak: Vec<Option<u8>>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub enum SmartStrategy {
    /// Original SmartNode impl (`SmartDirect::finalize`) : the nodes are filled in key order, what a
    /// node cannot hold goes to its successor (and a node under Llow takes from it).\
    /// We suppose here that we have access to the Global statistics of data distribution
    SuccessorOnly,
    /// Migrate the data of hotspots on both Successor/Predecessor based on the percent took in input.\
    /// We suppose here that we have access to the Global statistics of data distribution
    SuccessorPredecessor(f64, f64),
    /// Compute the Global statistics to target the ideal node position / key bounds.
    Global,
    /// `SuccessorOnly`, but the [Llow, Lhigh] of each node come from the mean of the node and its X
    /// predecessors / successors instead of the global one.
    Neighbors(usize),
    /// Each hotspot sends its excess both ways as damped waves: every node crossed absorbs what it can
    /// hold under the mean. A node under Llow does not emit anything, it only absorbs the waves that
    /// cross it.\
    /// Every hotspot goes down to the mean and no node ends over Lhigh (if `high_ratio >= 1`), without
    /// aiming at the exact mean as `Global` does.
    Waves,
    /// Do nothing and preserve hotspot and natural key distribution based on ingested data.
    OP,
}

/// Result of a range query (mirror of `Network::query_range_with_nodes`).
#[derive(Debug)]
pub struct RangeHits<'a> {
    /// `(node index, segment)`. Bucket-granular superset, exactly like `Node::query_range`.
    pub segments: Vec<(usize, &'a Segment)>,
    /// Visited nodes, in ring order from the owner of the range start (their bound meets the range).
    pub nodes: Vec<usize>,
    /// Hops: lookup of the range start + one hop per successor step between visited nodes.
    pub hops: usize,
}

/// Parameters of one rebalancing.
#[derive(Debug, Clone, Copy)]
pub struct MigrationParams {
    /// lower ratio of the SmartNode band (used by `SuccessorOnly` and `Neighbors`).
    pub low_ratio: f64,
    /// Lhigh = ceil(mean · θhigh).
    pub high_ratio: f64,
    /// A node is a hotspot to treat only if its breach streak (last `ingest`) is >= this value.
    /// 0 = ignore the streak : every node currently over Lhigh is treated.
    pub min_streak: u8,
}

impl KeyBound {
    #[inline]
    pub const fn new(lower: u64, upper: u64) -> Self {
        Self { lower, upper }
    }

    /// `true` when the arc crosses the end of the ring (`key_max -> 0`).
    #[inline]
    pub const fn is_wrapped(&self) -> bool {
        self.lower > self.upper
    }

    /// Check if the interval contains the `key` according to `self.is_wrapped()`
    #[inline]
    pub const fn contains(&self, key: u64) -> bool {
        if self.is_wrapped() {
            key >= self.lower || key <= self.upper
        } else {
            self.lower <= key && key <= self.upper
        }
    }

    /// Clockwise distance from `from` to `to` on the ring `[0, key_max]` (0 when equal).
    #[inline]
    pub const fn ring_distance(from: u64, to: u64, key_max: u64) -> u128 {
        if to >= from {
            (to - from) as u128
        } else {
            (key_max - from) as u128 + 1 + to as u128
        }
    }

    /// Number of keys of the arc according to `key_max`.
    #[inline]
    pub const fn len(&self, key_max: u64) -> u128 {
        Self::ring_distance(self.lower, self.upper, key_max) + 1
    }

    /// Clockwise position of `key` from `lower` (`None` when the arc does not contain it).
    #[inline]
    pub fn offset(&self, key: u64, key_max: u64) -> Option<u128> {
        self.contains(key)
            .then(|| Self::ring_distance(self.lower, key, key_max))
    }

    /// The arc as non-wrapping intervals, in clockwise order: `[lower, upper]`, or
    /// `[lower, key_max]` then `[0, upper]` when it wraps.
    #[inline]
    pub const fn split(&self, key_max: u64) -> (KeyBound, Option<KeyBound>) {
        if self.is_wrapped() {
            (
                KeyBound::new(self.lower, key_max),
                Some(KeyBound::new(0, self.upper)),
            )
        } else {
            (*self, None)
        }
    }

    /// Intersection of two arcs of the same ring : 0, 1 or 2 arcs (two arcs that together cover the
    /// ring meet twice, e.g. `[80, 20] ∩ [10, 90] = [10, 20] ∪ [80, 90]`). A piece that ends at
    /// `key_max` and one that starts at 0 are merged back into one wrapped arc.
    pub fn intersect(&self, other: &KeyBound, key_max: u64) -> impl Iterator<Item = KeyBound> {
        let (edge_a, edge_b) = (self.split(key_max), other.split(key_max));
        let mut parts: [Option<KeyBound>; 4] = [None; 4];
        let mut found = 0;

        for left in [Some(edge_a.0), edge_a.1].into_iter().flatten() {
            for right in [Some(edge_b.0), edge_b.1].into_iter().flatten() {
                let (lower, upper) = (left.lower.max(right.lower), left.upper.min(right.upper));

                if lower <= upper {
                    parts[found] = Some(KeyBound::new(lower, upper));
                    found += 1;
                }
            }
        }

        let head = parts
            .iter()
            .position(|part| part.is_some_and(|p| p.lower == 0 && p.upper != key_max));

        let tail = parts
            .iter()
            .position(|part| part.is_some_and(|p| p.upper == key_max && p.lower != 0));

        if let (Some(head), Some(tail)) = (head, tail) {
            let (low, high) = (parts[head].unwrap(), parts[tail].unwrap());
            parts[tail] = Some(KeyBound::new(high.lower, low.upper));
            parts[head] = None;
        }
        parts.into_iter().flatten()
    }

    /// The smallest sub-arc of `self` that still holds every key of `self` lying in `extent`, a
    /// non-wrapping interval (e.g. the smallest / largest key ingested); `None` if they do not meet.
    /// A wrapped arc that meets `extent` on both of its sides is returned unchanged.
    pub fn clamp_to(&self, extent: &KeyBound) -> Option<KeyBound> {
        debug_assert!(!extent.is_wrapped(), "clamp_to expects a linear extent");
        if !self.is_wrapped() {
            let (lower, upper) = (self.lower.max(extent.lower), self.upper.min(extent.upper));
            return (lower <= upper).then_some(KeyBound::new(lower, upper));
        }

        // high side [lower, key_max] and low side [0, upper], each clamped to the extent
        let high = (extent.upper >= self.lower)
            .then(|| KeyBound::new(self.lower.max(extent.lower), extent.upper));
        let low = (extent.lower <= self.upper)
            .then(|| KeyBound::new(extent.lower, self.upper.min(extent.upper)));

        match (high, low) {
            (Some(high), Some(low)) => Some(KeyBound::new(high.lower, low.upper)),
            (high, low) => high.or(low),
        }
    }
}

impl NodeMeta {
    pub fn update_ingest(&mut self, obj_loaded: u64, l_high: u64, mean: f64) {
        let streak = (obj_loaded > l_high).then(|| {
            self.breach_streak
                .last()
                .copied()
                .flatten()
                .unwrap_or(0)
                .saturating_add(1)
        });

        self.objects_count.push(obj_loaded);
        self.l_imb.push(obj_loaded as f64 - mean);
        self.breach_streak.push(streak);
    }
}

impl Default for MigrationParams {
    fn default() -> Self {
        Self {
            low_ratio: 0.99,
            high_ratio: 1.05,
            min_streak: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::KeyBound;

    /// Ring of the examples: keys `[0, 100]`.
    const KEY_MAX: u64 = 100;

    fn arcs(bound: &KeyBound, other: &KeyBound) -> Vec<KeyBound> {
        let mut out: Vec<KeyBound> = bound.intersect(other, KEY_MAX).collect();
        out.sort_by_key(|arc| arc.lower);
        out
    }

    #[test]
    fn plain_interval() {
        let bound = KeyBound::new(20, 80);
        assert!(!bound.is_wrapped());
        for key in [20, 21, 50, 79, 80] {
            assert!(bound.contains(key), "{key}");
        }
        for key in [0, 19, 81, 100] {
            assert!(!bound.contains(key), "{key}");
        }
        assert_eq!(bound.len(KEY_MAX), 61);
        assert_eq!(bound.split(KEY_MAX), (bound, None));
        assert_eq!(bound.offset(20, KEY_MAX), Some(0));
        assert_eq!(bound.offset(80, KEY_MAX), Some(60));
        assert_eq!(bound.offset(81, KEY_MAX), None);
    }

    #[test]
    fn wrapped_interval() {
        // [80, 100] ∪ [0, 20]
        let bound = KeyBound::new(80, 20);
        assert!(bound.is_wrapped());
        for key in [80, 85, 99, 100, 0, 1, 15, 20] {
            assert!(bound.contains(key), "{key}");
        }
        for key in [21, 50, 79] {
            assert!(!bound.contains(key), "{key}");
        }
        assert_eq!(bound.len(KEY_MAX), 21 + 21);
        assert_eq!(
            bound.split(KEY_MAX),
            (KeyBound::new(80, 100), Some(KeyBound::new(0, 20)))
        );
        // clockwise from 80: 80..=100 then 0..=20
        assert_eq!(bound.offset(80, KEY_MAX), Some(0));
        assert_eq!(bound.offset(100, KEY_MAX), Some(20));
        assert_eq!(bound.offset(0, KEY_MAX), Some(21));
        assert_eq!(bound.offset(20, KEY_MAX), Some(41));
        assert_eq!(bound.offset(50, KEY_MAX), None);
    }

    #[test]
    fn edge_cases() {
        // low == high: one key
        let single = KeyBound::new(42, 42);
        assert!(!single.is_wrapped());
        assert!(single.contains(42) && !single.contains(41) && !single.contains(43));
        assert_eq!(single.len(KEY_MAX), 1);

        // low == 0 / high == key_max
        let head = KeyBound::new(0, 10);
        assert!(head.contains(0) && head.contains(10) && !head.contains(11));
        assert!(!head.contains(KEY_MAX));
        let tail = KeyBound::new(90, KEY_MAX);
        assert!(!tail.is_wrapped());
        assert!(tail.contains(90) && tail.contains(KEY_MAX) && !tail.contains(0));

        // the whole ring, written plainly or as a wrapped arc
        let full = KeyBound::new(0, KEY_MAX);
        let full_wrapped = KeyBound::new(31, 30);
        assert!(full_wrapped.is_wrapped());
        for key in 0..=KEY_MAX {
            assert!(full.contains(key) && full_wrapped.contains(key), "{key}");
        }
        assert_eq!(full.len(KEY_MAX), 101);
        assert_eq!(full_wrapped.len(KEY_MAX), 101);

        // wrapped arc that ends right on 0 / starts right on key_max
        let to_zero = KeyBound::new(95, 0);
        assert!(to_zero.contains(0) && to_zero.contains(KEY_MAX) && !to_zero.contains(1));
        assert_eq!(to_zero.len(KEY_MAX), 7);
        let from_top = KeyBound::new(KEY_MAX, 3);
        assert!(from_top.contains(KEY_MAX) && from_top.contains(3) && !from_top.contains(99));

        // u64 ring: the length does not overflow
        assert_eq!(KeyBound::new(0, u64::MAX).len(u64::MAX), 1u128 << 64);
        assert_eq!(KeyBound::new(10, 9).len(u64::MAX), 1u128 << 64);
        assert!(KeyBound::new(u64::MAX - 1, 1).contains(u64::MAX));
    }

    #[test]
    fn intersections() {
        let wrapped = KeyBound::new(80, 20);
        // plain ∩ plain
        assert_eq!(
            arcs(&KeyBound::new(10, 50), &KeyBound::new(40, 60)),
            vec![KeyBound::new(40, 50)]
        );
        assert!(arcs(&KeyBound::new(10, 20), &KeyBound::new(30, 40)).is_empty());
        // wrapped ∩ plain, on one side or on both sides
        assert_eq!(
            arcs(&wrapped, &KeyBound::new(10, 50)),
            vec![KeyBound::new(10, 20)]
        );
        assert_eq!(
            arcs(&wrapped, &KeyBound::new(10, 90)),
            vec![KeyBound::new(10, 20), KeyBound::new(80, 90)]
        );
        assert!(arcs(&wrapped, &KeyBound::new(30, 70)).is_empty());
        // wrapped ∩ wrapped stays one wrapped arc
        assert_eq!(
            arcs(&wrapped, &KeyBound::new(90, 10)),
            vec![KeyBound::new(90, 10)]
        );
        // two pieces that meet on both sides of the ring end are merged back
        assert_eq!(arcs(&KeyBound::new(0, KEY_MAX), &wrapped), vec![wrapped]);
        // two arcs that cover the ring together: two pieces, one of them wrapped
        assert_eq!(
            arcs(&wrapped, &KeyBound::new(10, 5)),
            vec![KeyBound::new(10, 20), KeyBound::new(80, 5)]
        );
    }

    #[test]
    fn clamp_to_the_ingested_extent() {
        let wrapped = KeyBound::new(80, 20);
        // data on both sides of the ring end: the arc is kept as is
        assert_eq!(wrapped.clamp_to(&KeyBound::new(5, 95)), Some(wrapped));
        // data on one side only
        assert_eq!(
            wrapped.clamp_to(&KeyBound::new(5, 50)),
            Some(KeyBound::new(5, 20))
        );
        assert_eq!(
            wrapped.clamp_to(&KeyBound::new(50, 95)),
            Some(KeyBound::new(80, 95))
        );
        assert_eq!(wrapped.clamp_to(&KeyBound::new(30, 70)), None);
        // plain arc
        assert_eq!(
            KeyBound::new(20, 60).clamp_to(&KeyBound::new(30, 90)),
            Some(KeyBound::new(30, 60))
        );
        assert_eq!(KeyBound::new(20, 60).clamp_to(&KeyBound::new(70, 90)), None);
    }
}
