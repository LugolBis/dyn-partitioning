/// A wrapper developped on top of `smartnode` to extend and simulate
/// the behavior of SmartNode rebalancing
use serde::Deserialize;

use smartnode::network::Network;
use smartnode::node::Segment;
use std::ops::Range;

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
    /// $M_(n)(t) = |O_n^(m_"ub")(t)| + |O_n^(m_"lb")(t)|$
    pub migration_cost: Vec<u64>,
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

#[derive(Debug)]
pub struct DynSmart {
    /// Chord routing + data storage
    net: Network,
    /// The strategy used for SmartNode rebalancing
    strategy: SmartStrategy,
    /// Closed key interval owned by each node, indexed like `net.nodes`, moedelize the ownership.
    /// The `bounds[i].upper` could be equal to `bounds[i+1].lower`, so the bounds are always : `[k_lower, k_upper]`.
    /// More over `sync_ring()` set `net.nodes[i].node_id = bounds[i].upper`.
    bounds: Vec<KeyBound>,
    /// Migrations for each round
    migrations: Vec<Vec<Migration>>,
    /// State of each node, indexed such as `net.nodes`
    meta: Vec<NodeMeta>,
    /// Incremented at each rebalancing (log timestamp)
    epoch: u64,
    /// True if there nodes migrate their bound since the last `net.rebuild_fingers()`
    fingers_stale: bool,
}

impl KeyBound {
    #[inline]
    pub fn contains(&self, key: u64) -> bool {
        self.lower <= key && key <= self.upper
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

impl DynSmart {
    pub fn new(num_nodes: usize, m: usize, tail_bits: u8, strategy: SmartStrategy) -> Self {
        let mut net = Network::new(num_nodes, m, tail_bits);

        for (index, node) in net.nodes.iter_mut().enumerate() {
            let pred_idx = if index == 0 { num_nodes - 1 } else { index - 1 };
            node.predecessor = Some(pred_idx);
        }

        Self {
            net,
            strategy,
            migrations: Vec::new(),
            meta: Vec::new(),
            epoch: 0,
            fingers_stale: false,
        }
    }
}
