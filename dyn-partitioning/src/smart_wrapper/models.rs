use serde::Deserialize;
use smartnode::node::Segment;

/// Closed key interval `[lower, upper]` (both ends included).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyBound {
    pub lower: u64,
    pub upper: u64,
}

#[derive(Debug, Clone)]
pub struct Migration {
    /// Node index on the ring, from which the data will be migrate
    pub from: usize,
    /// Node index on the ring, to which the data will be migrate
    pub to: usize,
    /// Count of object migrated (for a split run, `bound` + `cost` define the move)
    pub cost: u64,
    /// Bound of keys who are migrated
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
    /// Original SmartNode impl : we only migrate the data to the successor.\
    /// We suppose here that we have access to the Global statistics of data distribution
    SuccessorOnly,
    /// Migrate the data of hotspots on both Successor/Predecessor based on the percent took in input.\
    /// We suppose here that we have access to the Global statistics of data distribution
    SuccessorPredecessor(f64, f64),
    /// Compute the Global statistics to target the ideal node position / key bounds.
    Global,
    /// Compute the statistics against the X neighbors who are successors/predecessors.
    Neighbors(usize),
}

/// Result of a range query (mirror of `Network::query_range_with_nodes`).
#[derive(Debug)]
pub struct RangeHits<'a> {
    /// `(node index, segment)`. Bucket-granular superset, exactly like `Node::query_range`.
    pub segments: Vec<(usize, &'a Segment)>,
    /// Visited nodes, in key order (their bound intersects the range).
    pub nodes: Vec<usize>,
    /// Hops: lookup of the range start + one hop per successor step between visited nodes.
    pub hops: usize,
}

/// Parameters of one rebalancing.
#[derive(Debug, Clone, Copy)]
pub struct MigrationParams {
    /// lower ratio of the SmartNode band (only used by `Neighbors`, like `SmartDirect::finalize`).
    pub low_ratio: f64,
    /// Lhigh = ceil(mean · θhigh).
    pub high_ratio: f64,
    /// A node is a hotspot to treat only if its breach streak (last `ingest`) is >= this value.
    /// 0 = ignore the streak : every node currently over Lhigh is treated.
    pub min_streak: u8,
}

impl KeyBound {
    #[inline]
    pub fn contains(&self, key: u64) -> bool {
        self.lower <= key && key <= self.upper
    }

    /// Intersection of two closed intervals (`None` if disjoint).
    #[inline]
    pub fn intersect(&self, other: &KeyBound) -> Option<KeyBound> {
        let lower = self.lower.max(other.lower);
        let upper = self.upper.min(other.upper);
        (lower <= upper).then_some(KeyBound { lower, upper })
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
