use std::collections::BTreeSet;

use rayon::prelude::*;

use super::fragments::{Seq, Storage};
use crate::smart_wrapper::models::{KeyBound, Migration};

/// Minimum number of nodes (or ranks) handed to one rayon task. A rebalancing can rebuild many small
/// regions: forking a handful of nodes over the cores costs more than the work itself, so only long
/// runs are split.
pub(super) const NODES_PER_TASK: usize = 64;

/// Below this number of objects a rebuild stays on the calling thread: the gain is lost in the
/// fork / join of the tasks.
const PARALLEL_OBJECTS: usize = 50_000;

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

/// A run of consecutive nodes whose storage was taken out of the network.
pub(super) struct Taken {
    pub first: usize,
    pub len: usize,
    pub storages: Vec<Storage>,
}

/// What a run becomes: loads, bounds and the migrations log.
pub(super) struct Layout {
    pub first: usize,
    /// New number of objects of each node of the run.
    pub counts: Vec<u64>,
    /// New arc of each node of the run.
    pub bounds: Vec<KeyBound>,
    pub migrations: Vec<Migration>,
    pub cuts: Vec<usize>,
}

/// The objects of a run and where each stretch of them goes.
pub(super) struct Cutting {
    /// Objects of each node of the run, in ring order.
    pub seqs: Vec<Seq>,
    /// Rank of the first object of each node in the old layout, then the number of objects.
    pub old_prefix: Vec<usize>,
    /// Same in the new layout.
    pub new_prefix: Vec<usize>,
    /// Rank, in the old layout, of the first object of the new layout. 0 unless the cut that
    /// closes the run moves: the objects are then turned, see `plan_region`.
    pub cutpoint: usize,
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

/// If every cut flows the same way, the smallest flow goes round the whole ring for nothing: remove it.
/// The counts do not change. Unlike `cheapest_circulation` it keeps flows of both signs as they are.
pub(super) fn cancel_rotation(flows: &mut [i128]) {
    let lowest = flows.iter().copied().min().unwrap_or(0);
    let highest = flows.iter().copied().max().unwrap_or(0);
    let rotation = if lowest > 0 { lowest } else { highest.min(0) };
    flows.iter_mut().for_each(|flow| *flow -= rotation);
}

/// Minimum length of a rayon task for `work` objects: `1` (split as much as useful) for a big job,
/// `usize::MAX` (never split, run inline) for a small one.
pub(super) fn min_len(work: usize) -> usize {
    if work >= PARALLEL_OBJECTS {
        1
    } else {
        usize::MAX
    }
}

/// `[0, a, a + b, ...]`
pub(super) fn prefix(sizes: impl Iterator<Item = usize>) -> Vec<usize> {
    let mut sums = vec![0];
    let mut total = 0;
    for size in sizes {
        total += size;
        sums.push(total);
    }
    sums
}

impl Cutting {
    /// Cut every node of the run at the ranks of the new cuts and join the pieces to their new node.
    /// Returns the new storage of each node of the run, and the number of objects that changed node.
    pub fn deal(self) -> (Vec<Storage>, u64) {
        let Cutting {
            seqs,
            old_prefix,
            new_prefix,
            cutpoint,
        } = self;
        let len = seqs.len();
        let size = old_prefix.last().copied().unwrap_or(0);
        if size == 0 {
            return ((0..len).map(|_| Storage::new()).collect(), 0);
        }

        // ranks of the old layout where the objects change of node: the new cuts, and the point where
        // the turned stream restarts
        let mut splits: Vec<usize> = new_prefix[1..len]
            .iter()
            .map(|&rank| (rank + cutpoint) % size)
            .chain((0 < cutpoint && cutpoint < size).then_some(cutpoint))
            .filter(|&rank| rank > 0)
            .collect();
        splits.sort_unstable();
        splits.dedup();

        // (rank in the new layout, new node, old node, objects) of each piece, node by node
        let pieces: Vec<Vec<(usize, usize, usize, Seq)>> = seqs
            .into_par_iter()
            .with_min_len(NODES_PER_TASK)
            .enumerate()
            .map(|(step, mut seq)| {
                let (from, to) = (old_prefix[step], old_prefix[step + 1]);
                // the splits strictly inside the node (none when it is empty)
                let first_inner = splits.partition_point(|&rank| rank <= from);
                let end_inner = splits.partition_point(|&rank| rank < to).max(first_inner);
                let inner = &splits[first_inner..end_inner];

                // cut from the back: the ranks in front of a cut do not change
                let mut cut: Vec<(usize, Seq)> = Vec::with_capacity(inner.len() + 1);
                for &rank in inner.iter().rev() {
                    cut.push((rank, seq.split_off(rank - from)));
                }
                cut.push((from, seq));

                cut.into_iter()
                    .rev()
                    .filter(|(_, piece)| piece.len() > 0)
                    .map(|(rank, piece)| {
                        let new_rank = (rank + size - cutpoint) % size;
                        let new_step = new_prefix.partition_point(|&start| start <= new_rank) - 1;
                        (new_rank, new_step, step, piece)
                    })
                    .collect()
            })
            .collect();

        let mut relocated = 0u64;
        let mut by_node: Vec<Vec<(usize, Seq)>> = (0..len).map(|_| Vec::new()).collect();
        for (new_rank, new_step, step, piece) in pieces.into_iter().flatten() {
            relocated += u64::from(new_step != step) * piece.len() as u64;
            by_node[new_step].push((new_rank, piece));
        }

        let storages = by_node
            .into_par_iter()
            .with_min_len(NODES_PER_TASK)
            .map(|mut pieces| {
                pieces.sort_unstable_by_key(|(new_rank, _)| *new_rank);
                let mut seq = Seq::default();
                for (_, piece) in pieces {
                    seq.append(piece);
                }
                seq.into_storage()
            })
            .collect();
        (storages, relocated)
    }
}
