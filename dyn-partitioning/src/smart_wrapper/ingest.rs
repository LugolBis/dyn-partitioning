//! Ingest, placement & rebalancing

use smartnode::node::Segment;

use crate::smart_wrapper::models::{KeyBound, SmartStrategy};

use super::core::DynSmart;

impl DynSmart {
    /// Write the segments of one batch (= one round) in the network, without any migration.
    ///
    /// Ownership is resolved on `bounds` (not through Chord), so it stays correct even when
    /// `fingers_stale` is true. A key shared by several nodes goes to the least loaded one.
    /// Then the round is closed: per-node load history, imbalance, breach streak.
    pub fn ingest(&mut self, hight_ratio: f64, buffer: Vec<Segment>) {
        // Loads from the last closed round.
        let mut loads: Vec<u64> = self.get_loads();

        for segment in buffer {
            let key = segment.sfc_key;
            let index = self
                .candidates(key)
                .min_by_key(|&idx| loads[idx]) // ties -> lowest index
                .expect("candidates() is never empty");

            // Segment insertion in the ring
            loads[index] += 1;
            self.net.nodes[index].insert(segment);
            self.net.total_inserts += 1;

            // Update observed key bounds
            self.update_observed(key);
        }

        self.update_node_meta(hight_ratio, loads);
    }

    /// Equivalent of `Network::insert` : route from `entry`, store on the owner, return the hops.
    /// When the key is shared, the segment goes to the least loaded candidate, reached by walking the
    /// successor chain from the first candidate (1 hop per step). Needs fresh fingers.
    pub fn insert_routed(&mut self, entry: usize, segment: Segment, hight_ratio: f64) -> usize {
        let (first, hops) = self.lookup(entry, segment.sfc_key);
        let index = self.place(segment);

        let mut loads = self.get_loads();
        loads[index] += 1;
        self.update_node_meta(hight_ratio, loads);
        debug_assert!(
            index >= first,
            "owner {index} is before the first candidate {first}"
        );
        hops + (index - first)
    }

    /// Store one segment on its owner and update the live counters. Returns the owner index.\
    /// /!\ Call `.update_node_meta()` after call it.
    fn place(&mut self, segment: Segment) -> usize {
        let key = segment.sfc_key;
        let loads = self.get_loads();

        let index = self
            .candidates(key)
            .min_by_key(|&idx| loads[idx]) // ties -> lowest index
            .expect("candidates() is never empty");

        self.net.nodes[index].insert(segment);
        self.net.total_inserts += 1;

        self.update_observed(key);
        index
    }

    /// Compute `NodeMeta` statistics based on the `strategy`.
    pub fn update_node_meta(&mut self, hight_ratio: f64, loads: Vec<u64>) {
        let num_nodes = self.net.nodes.len();

        match self.strategy {
            SmartStrategy::SuccessorOnly
            | SmartStrategy::Global
            | SmartStrategy::SuccessorPredecessor(_, _) => {
                let total: u64 = loads.iter().sum();
                let mean = total as f64 / num_nodes as f64;
                let l_high = (mean * hight_ratio).ceil() as u64;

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
                    let l_high = (mean * hight_ratio).ceil() as u64;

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

    /// Move the cut between node `index` and its key successor `index + 1`:
    /// `bounds[index].upper = upper`, `bounds[index+1].lower = upper` (`shared`) or `upper + 1`.
    ///
    /// Only internal edges can move: `bounds[0].lower` stays 0 and `bounds[n-1].upper` stays key_max.
    /// It does NOT move any data (the caller migrates the objects of the freed keys) and only marks
    /// the fingers stale: call `sync_ring()` once the round is done.
    pub fn set_cut(&mut self, index: usize, upper: u64, shared: bool) -> Result<(), String> {
        let num_nodes = self.bounds.len();
        if index + 1 >= num_nodes {
            return Err(format!(
                "edge {index} -> {} is the ring wrap-around: it has no key interval and cannot move",
                (index + 1) % num_nodes
            ));
        }
        let lower_next = if shared {
            upper
        } else {
            upper.checked_add(1).ok_or("upper + 1 overflows")?
        };
        let (current, next) = (self.bounds[index], self.bounds[index + 1]);
        if upper < current.lower {
            return Err(format!(
                "cut {upper} < lower bound {} of node {index}",
                current.lower
            ));
        }
        if lower_next > next.upper {
            return Err(format!(
                "cut {upper} leaves node {} empty (upper {})",
                index + 1,
                next.upper
            ));
        }

        self.bounds[index].upper = upper;
        self.bounds[index + 1].lower = lower_next;
        self.fingers_stale = true;
        Ok(())
    }

    pub(super) fn bounds_are_valid(&self) -> bool {
        let num_nodes = self.bounds.len();
        self.bounds[0].lower == 0
            && self.bounds[num_nodes - 1].upper == Self::key_max_of(self.net.m)
            && self.bounds.iter().all(|bound| bound.lower <= bound.upper)
            && self.bounds.windows(2).all(|window| {
                window[1].lower == window[0].upper
                    || window[1].lower == window[0].upper.saturating_add(1)
            })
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

    /// Neighbours in KEY order: `None` at both ends. The ring edge (n-1 -> 0) is only a routing
    /// wrap-around, so a migration must never cross it.
    pub fn key_pred(&self, index: usize) -> Option<usize> {
        index.checked_sub(1)
    }

    pub fn key_succ(&self, index: usize) -> Option<usize> {
        (index + 1 < self.bounds.len()).then_some(index + 1)
    }
}
