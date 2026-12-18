//! Ingest, placement & rebalancing

use smartnode::node::Segment;

use crate::smart_wrapper::models::{KeyBound, SmartStrategy};

use super::core::DynSmart;

impl DynSmart {
    /// Write the segments of one batch (= one round) in the network, without any migration.
    ///
    /// Ownership is resolved on `bounds` (not through Chord), so it stays correct even when
    /// `fingers_stale` is true. A key shared by several nodes goes to the least loaded one
    /// (ties -> the first one in ring order).
    /// Then the round is closed: per-node load history, imbalance, breach streak.
    pub fn ingest(&mut self, high_ratio: f64, buffer: Vec<Segment>) {
        // Loads from the last closed round.
        let mut loads: Vec<u64> = self.get_loads();

        for segment in buffer {
            let key = segment.sfc_key;
            let index = self
                .candidates(key)
                .min_by_key(|&idx| loads[idx]) // ties -> first in ring order
                .expect("candidates() is never empty");

            // Segment insertion in the ring
            loads[index] += 1;
            self.net.nodes[index].insert(segment);
            self.net.total_inserts += 1;

            // Update observed key bounds
            self.update_observed(key);
        }

        self.update_node_meta(high_ratio, loads);
    }

    /// Equivalent of `Network::insert` : route from `entry`, store on the owner, return the hops.
    /// When the key is shared, the segment goes to the least loaded candidate, reached by walking the
    /// successor chain from the first candidate (1 hop per step). Needs fresh fingers.
    pub fn insert_routed(&mut self, entry: usize, segment: Segment, high_ratio: f64) -> usize {
        let (first, hops) = self.lookup(entry, segment.sfc_key);
        debug_assert_eq!(self.candidates(segment.sfc_key).next(), Some(first));
        let index = self.place(segment);

        let mut loads = self.get_loads();
        loads[index] += 1;
        self.update_node_meta(high_ratio, loads);

        // successor steps from the first candidate (the run of candidates may cross `n-1 -> 0`)
        let num_nodes = self.bounds.len();
        hops + (index + num_nodes - first) % num_nodes
    }

    /// Store one segment on its owner and update the live counters. Returns the owner index.\
    /// /!\ Call `.update_node_meta()` after call it.
    fn place(&mut self, segment: Segment) -> usize {
        let key = segment.sfc_key;
        let loads = self.get_loads();

        let index = self
            .candidates(key)
            .min_by_key(|&idx| loads[idx]) // ties -> first in ring order
            .expect("candidates() is never empty");

        self.net.nodes[index].insert(segment);
        self.net.total_inserts += 1;

        self.update_observed(key);
        index
    }

    /// Compute `NodeMeta` statistics based on the `strategy`.
    pub fn update_node_meta(&mut self, high_ratio: f64, loads: Vec<u64>) {
        let num_nodes = self.net.nodes.len();

        match self.strategy {
            SmartStrategy::SuccessorOnly
            | SmartStrategy::Global
            | SmartStrategy::Waves
            | SmartStrategy::OP
            | SmartStrategy::SuccessorPredecessor(_, _) => {
                let total: u64 = loads.iter().sum();
                let mean = total as f64 / num_nodes as f64;
                let l_high = (mean * high_ratio).ceil() as u64;

                for (meta, obj_loaded) in self.meta.iter_mut().zip(&loads) {
                    meta.update_ingest(*obj_loaded, l_high, mean);
                }
            }
            SmartStrategy::Neighbors(neighs) => {
                for index in 0..num_nodes {
                    // local mean over the node and its (distinct) neighbors
                    let window = Self::window_indices(index, num_nodes, neighs);
                    let total: u64 = window.iter().map(|&idx| loads[idx]).sum();
                    let mean = total as f64 / window.len() as f64;
                    let l_high = (mean * high_ratio).ceil() as u64;

                    self.meta[index].update_ingest(loads[index], l_high, mean);
                }
            }
        }
    }

    pub fn update_observed(&mut self, key: u64) {
        self.observed = Some(match self.observed {
            Some(observed_kb) => KeyBound {
                lower: observed_kb.lower.min(key),
                upper: observed_kb.upper.max(key),
            },
            None => KeyBound {
                lower: key,
                upper: key,
            },
        });
    }

    /// Move the cut between node `index` and its ring successor `next = (index + 1) % n`:
    /// `bounds[index].upper = upper`, `bounds[next].lower = upper` (`shared`) or the key after it.
    ///
    /// Every edge can move, the ring edge `n-1 -> 0` included: the cut may cross key 0 / key_max, the
    /// arc of one of the two nodes then wraps. `upper` must stay in the arc formed by the two
    /// nodes, and each of them keeps at least one key.
    /// It does NOT move any data (the caller migrates the objects of the freed keys) and only marks
    /// the fingers stale: call `sync_ring()` once the round is done.
    pub fn set_cut(&mut self, index: usize, upper: u64, shared: bool) -> Result<(), String> {
        let num_nodes = self.bounds.len();
        if index >= num_nodes {
            return Err(format!("no edge {index}: the ring has {num_nodes} nodes"));
        }

        let key_max = self.key_max();
        if upper > key_max {
            return Err(format!("cut {upper} is outside the ring [0, {key_max}]"));
        }

        let index_successor = (index + 1) % num_nodes;
        let (current, successor) = (self.bounds[index], self.bounds[index_successor]);

        // unrolled frame from `current.lower`: the two arcs are [0, end]
        let starts = self.frame_starts(index, 2);
        let end = starts[1] + successor.len(key_max) as i128 - 1;
        let cut = KeyBound::ring_distance(current.lower, upper, key_max) as i128;
        let lower_successor = cut + i128::from(!shared);

        if cut > end {
            return Err(format!(
                "cut {upper} is outside the arc [{}, {}] of nodes {index} and {index_successor}",
                current.lower, successor.upper
            ));
        }
        if lower_successor > end {
            return Err(format!(
                "cut {upper} leaves node {index_successor} empty (upper {})",
                successor.upper
            ));
        }

        self.bounds[index].upper = upper;
        self.bounds[index_successor].lower = self.frame_key(current.lower, lower_successor);
        self.refresh_origin();
        self.fingers_stale = true;
        Ok(())
    }

    /// The bounds tile the ring exactly once: every arc lies in `[0, key_max]`, every edge (the
    /// edge `n-1 -> 0` included) joins on a shared key or on the next key, and the arcs add up to
    /// `2^m` keys (shared keys counted once). Hence at most one arc wraps. `origin` is up to date.
    pub(super) fn bounds_are_valid(&self) -> bool {
        let (num_nodes, key_max) = (self.bounds.len(), self.key_max());
        let mut covered: u128 = 0;

        for index in 0..num_nodes {
            let (current, successor) = (self.bounds[index], self.bounds[(index + 1) % num_nodes]);
            if current.lower > key_max || current.upper > key_max {
                return false;
            }

            let after = if current.upper == key_max {
                0
            } else {
                current.upper + 1
            };

            if successor.lower == current.upper {
                covered += current.len(key_max) - 1;
            } else if successor.lower == after {
                covered += current.len(key_max);
            } else {
                return false;
            }
        }
        covered == key_max as u128 + 1 && self.origin == Self::find_origin(&self.bounds)
    }

    /// The node and its neighbors, without duplicates. When the window covers the ring
    /// (`2 * neighbors_number + 1 >= num_nodes`) it is the whole ring, otherwise predecessors and successors are disjoint.
    fn window_indices(node_index: usize, num_nodes: usize, neighbors_number: usize) -> Vec<usize> {
        if neighbors_number.saturating_mul(2).saturating_add(1) >= num_nodes {
            return (0..num_nodes).collect();
        }

        let (predecessors, successors) =
            Self::get_neighbors_index(node_index, num_nodes, neighbors_number);

        let mut window = Vec::with_capacity(2 * neighbors_number + 1);
        window.push(node_index);
        window.extend(predecessors);
        window.extend(successors);
        window
    }

    pub fn get_loads(&self) -> Vec<u64> {
        self.meta
            .iter()
            .map(|meta| meta.objects_count.last().copied().unwrap_or(0))
            .collect()
    }

    /// Return the index ranges of both `neighbors_number` node predecessors and `neighbors_number` node successor.\
    /// In that order : (predecessors, successors)
    pub fn get_neighbors_index(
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

    /// Neighbors in ring (key) order. The edge `n-1 -> 0` is an ordinary edge whose cut can move.
    pub fn key_pred(&self, index: usize) -> usize {
        let num_nodes = self.bounds.len();
        (index + num_nodes - 1) % num_nodes
    }

    pub fn key_succ(&self, index: usize) -> usize {
        (index + 1) % self.bounds.len()
    }
}
