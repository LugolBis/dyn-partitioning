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
    /// True if there is nodes who migrate their bound since the last `net.rebuild_fingers()`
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
        let num_nodes = num_nodes.max(2);
        let mut net = Network::new(num_nodes, m, tail_bits);

        for (index, node) in net.nodes.iter_mut().enumerate() {
            let pred_idx = if index == 0 { num_nodes - 1 } else { index - 1 };
            node.predecessor = Some(pred_idx);
        }

        let ring = Self::key_max_of(m) as u128 + 1;
        let step = ring / num_nodes as u128;
        let bounds: Vec<KeyBound> = (0..num_nodes)
            .map(|index| KeyBound {
                lower: (index as u128 * step) as u64,
                upper: ((index + 1) as u128 * step - 1) as u64,
            })
            .collect();

        let mut dyn_smart = Self {
            net,
            strategy,
            bounds,
            migrations: Vec::new(),
            meta: vec![NodeMeta::default(); num_nodes],
            epoch: 0,
            fingers_stale: true,
        };

        dyn_smart.sync_ring();
        debug_assert!(dyn_smart.bounds_are_valid());
        dyn_smart
    }

    /// Write the segments of one batch (= one round) in the network, without any migration.
    ///
    /// Ownership is resolved on `bounds` (not through Chord), so it stays correct even when
    /// `fingers_stale` is true. A key shared by several nodes goes to the least loaded one.
    /// Then the round is closed: per-node load history, imbalance, breach streak.
    pub fn ingest(&mut self, hight_ratio: f64, buffer: Vec<Segment>) {
        // Loads from the last closed round.
        let mut loads: Vec<u64> = self
            .meta
            .iter()
            .map(|meta| meta.objects_count.last().copied().unwrap_or(0))
            .collect();

        for segment in buffer {
            let index = self
                .candidates(segment.sfc_key)
                .min_by_key(|&idx| loads[idx]) // ties -> lowest index
                .expect("candidates() is never empty");

            loads[index] += 1;
            self.net.nodes[index].insert(segment);
            self.net.total_inserts += 1;
        }

        self.update_node_meta(hight_ratio, loads);
    }

    /// Compute `NodeMeta` statistics based on the `strategy`.
    pub fn update_node_meta(&mut self, hight_ratio: f64, loads: Vec<u64>) {
        let num_nodes = self.net.nodes.len();

        match self.strategy {
            SmartStrategy::SuccessorOnly
            | SmartStrategy::Global
            | SmartStrategy::SuccessorPredecessor(_, _) => {
                let total = self.net.total_inserts as u64;
                let mean = total as f64 / num_nodes as f64;
                let l_high = (mean * hight_ratio).ceil() as u64;

                for (index, meta) in self.meta.iter_mut().enumerate() {
                    let obj_loaded = loads[index];
                    meta.update_ingest(obj_loaded, l_high, mean);
                }
            }
            SmartStrategy::Neighbors(neighs) => {
                let neighs = neighs.min(num_nodes - 1);

                for (index, meta) in self.meta.iter_mut().enumerate() {
                    let obj_loaded = loads[index];
                    let (predecessors, successors) =
                        DynSmart::get_neighbors_index(index, num_nodes, neighs);

                    let total = successors
                        .iter()
                        .map(|idx_succ| loads[*idx_succ])
                        .sum::<u64>()
                        + predecessors
                            .iter()
                            .map(|idx_pred| loads[*idx_pred])
                            .sum::<u64>()
                        + obj_loaded;

                    let mean = total as f64 / num_nodes as f64;
                    let l_high = (mean * hight_ratio).ceil() as u64;

                    meta.update_ingest(obj_loaded, l_high, mean);
                }
            }
        }
    }

    /// Indices of the nodes whose bound contains `key`: a non-empty contiguous range,
    /// longer than 1 only when `key` is a shared boundary key. O(log n).
    fn candidates(&self, key: u64) -> Range<usize> {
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

    /// Align the Chord ring on `bounds` (node id = upper bound) and rebuild the fingers.\
    /// /!\ Need to called after any change of `bounds`.
    fn sync_ring(&mut self) {
        for (index, bound) in self.bounds.iter().enumerate() {
            self.net.nodes[index].node_id = bound.upper;
            self.net.node_ids[index] = bound.upper;
        }

        self.net.rebuild_fingers();
        // `rebuild_fingers` computes fingers[i][0] = successor_index(id + 1), which skips the
        // nodes sharing the same id: force the ring successor.
        let num_nodes = self.net.nodes.len();
        for index in 0..num_nodes {
            if let Some(f0) = self.net.fingers[index].first_mut() {
                *f0 = (index + 1) % num_nodes;
            }
        }
        self.fingers_stale = false;
    }

    fn bounds_are_valid(&self) -> bool {
        let num_nodes = self.bounds.len();
        // TODO : check if the first node can have other keys
        self.bounds[0].lower == 0
            && self.bounds[num_nodes - 1].upper == Self::key_max_of(self.net.m)
            && self.bounds.iter().all(|bound| bound.lower <= bound.upper)
            && self.bounds.windows(2).all(|window| {
                window[1].lower == window[0].upper
                    || window[1].lower == window[0].upper.saturating_add(1)
            })
    }

    /// Return the index ranges of both `neighbors_number` node predecessors and `neighbors_number` node successor.\
    /// In that order : (predecessors, successors)
    fn get_neighbors_index(
        node_index: usize,
        num_nodes: usize,
        neighbors_number: usize,
    ) -> (Vec<usize>, Vec<usize>) {
        let successors = (1..=neighbors_number)
            .map(|distance| (node_index + distance) % num_nodes)
            .collect::<Vec<usize>>();

        let predecessors = (1..=neighbors_number)
            .map(|distance| (node_index + num_nodes - distance) % num_nodes)
            .collect::<Vec<usize>>();
        (predecessors, successors)
    }

    fn key_max_of(m: usize) -> u64 {
        if m >= 64 { u64::MAX } else { (1u64 << m) - 1 }
    }
}
