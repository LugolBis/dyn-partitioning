//! `Waves`: the excess of the hotspots spreads over the ring as damped waves.
//!
//! A wave only carries a number of objects, its amplitude. A node knows the global mean, its own load,
//! the wave that reaches it and the room its predecessor noted. With `H = ceil(mean)`:
//!  - Emission: a hotspot goes down to `H` and sends its excess in two halves, one each way (d'Alembert).
//!    The backward half is limited to the room of the predecessor, once a wave told it.
//!  - Damping: each node crossed keeps what it can hold under `H`, the wave dies at amplitude 0.
//!  - Superposition: a hotspot crossed by a wave adds its own excess to it and will not emit anymore.
//!
//! There is no rarefaction: a node under Llow emits nothing, it only absorbs the waves that cross it.
//! So nothing moves without a hotspot, and the nodes under Llow are not pulled up.
//!
//! The waves add up on the cuts (opposite ones cancel out) and the objects move once, at the end, with
//! the net flows.

use super::flows::cancel_rotation;
use crate::smart_wrapper::{core::DynSmart, models::MigrationParams};

/// Direction of a wave on the ring.
#[derive(Debug, Clone, Copy)]
enum Way {
    /// From `i` to `i + 1`
    Forward,
    /// From `i` to `i - 1`
    Backward,
}

impl DynSmart {
    /// Flows of the `Waves` strategy, all 0 when there is nothing to do.
    ///  - A hotspot whose breach streak is too short does not emit and lets the waves through,
    ///  - The nodes under Llow do not emit: only a hotspot sets objects moving,
    ///  - When `high_ratio >= 1` and every hotspot is treated, no node ends over Lhigh: a hotspot goes
    ///    down to `H = ceil(mean) <= Lhigh` and the other nodes get at most `H`. Nothing is guaranteed
    ///    for Llow.
    pub(super) fn plan_waves(&self, loads: &[u64], params: &MigrationParams) -> Vec<i128> {
        wave_flows(loads, |index| self.is_hotspot(index, params.min_streak))
    }
}

/// Net flows across the cuts once all the waves died: the ones of the hotspots, which go down to
/// `ceil(mean)`.
fn wave_flows(loads: &[u64], is_hotspot: impl Fn(usize) -> bool) -> Vec<i128> {
    let (total, num_nodes) = (loads.iter().sum::<u64>(), loads.len() as u64);
    let ceil = total.div_ceil(num_nodes) as i128;

    // The charge of a node is its excess over `ceil`, or minus the room it has under it
    let mut imbalance: Vec<i128> = loads.iter().map(|&load| load as i128 - ceil).collect();
    let mut flows = emit_waves(&mut imbalance, |index, charge| {
        charge > 0 && is_hotspot(index)
    });

    cancel_rotation(&mut flows);
    flows
}

/// Run the waves of every source, in node order, and return their net amplitude across each cut
/// (positive: `j -> j + 1`).
///
/// `imbalance[i]` is what the node `i` has to give away (`> 0`) or minus what it can absorb (`< 0`); it is
/// updated. `emits(i, charge)` tells the sources and must refuse a charge of 0, the one of a source that
/// already emitted. The backward half of a wave is limited to the room noted by the predecessor.
///
/// The imbalance must sum to 0 or less: the room left on the ring is then never smaller than the amplitude
/// in transit, so a wave dies before it comes back to its source.
fn emit_waves(imbalance: &mut [i128], emits: impl Fn(usize, i128) -> bool) -> Vec<i128> {
    let num_nodes = imbalance.len();
    let mut flows = vec![0i128; num_nodes];
    // Room noted by each node when a wave leaves it, unlimited as long as none did
    let mut propagated = vec![i128::MAX; num_nodes];

    for index in 0..num_nodes {
        // We check if the node emits a wave
        if !emits(index, imbalance[index]) {
            continue;
        }

        let excess = std::mem::take(&mut imbalance[index]);
        propagated[index] = 0;

        let wave = (excess / 2).min(propagated[(index + num_nodes - 1) % num_nodes]);

        for (way, mut amplitude) in [(Way::Forward, excess - wave), (Way::Backward, wave)] {
            let mut index_node = index;

            for _ in 1..num_nodes {
                if amplitude == 0 {
                    break;
                }

                index_node = match way {
                    Way::Forward => {
                        flows[index_node] += amplitude;
                        (index_node + 1) % num_nodes
                    }
                    Way::Backward => {
                        let previous = (index_node + num_nodes - 1) % num_nodes;
                        flows[previous] -= amplitude;
                        previous
                    }
                };

                if emits(index_node, imbalance[index_node]) {
                    amplitude += std::mem::take(&mut imbalance[index_node]);
                } else {
                    let absorbed = amplitude.min((-imbalance[index_node]).max(0));
                    amplitude -= absorbed;
                    imbalance[index_node] += absorbed;
                }
                propagated[index_node] = (-imbalance[index_node]).max(0);
            }
            debug_assert_eq!(amplitude, 0, "the wave of node {index} was not absorbed");
        }
    }
    flows
}

#[cfg(test)]
mod tests {
    use super::super::core::test_utils::*;
    use super::super::flows::{cheapest_circulation, flows_from_counts};
    use super::super::strategies::smartnode_band;
    use super::*;
    use crate::smart_wrapper::models::{KeyBound, SmartStrategy};

    /// `(new loads, objects moved hop by hop)` with fixed thresholds: hotspot from `l_high` included.
    fn run(loads: &[u64], l_high: u64) -> (Vec<u64>, u128) {
        let flows = wave_flows(loads, |index| loads[index] >= l_high);
        (DynSmart::counts_after(loads, &flows), cost(&flows))
    }

    fn cost(flows: &[i128]) -> u128 {
        flows.iter().map(|flow| flow.unsigned_abs()).sum()
    }

    #[test]
    fn two_hotspots_share_the_room_between_them() {
        // node 0: 5 forward (nodes 1, 2) and 5 backward (node 7 is over the mean, node 6 takes all);
        // node 3: 4 backward because node 2 noted a room of 5, 4 forward (nodes 4, 5)
        let loads = [20, 6, 4, 18, 7, 9, 5, 11];
        let flows = wave_flows(&loads, |index| loads[index] >= 15);
        assert_eq!(flows, vec![5, 1, -4, 4, 1, 0, -5, -5]);
        assert_eq!(run(&loads, 15), (vec![10, 10, 9, 10, 10, 10, 10, 11], 25));
    }

    #[test]
    fn a_wave_takes_the_excess_of_the_hotspots_it_crosses() {
        // the wave of node 0 reaches node 3 with 1 object left and leaves it with 9
        let loads = [32, 6, 4, 18, 2, 5, 5, 8];
        let flows = wave_flows(&loads, |index| loads[index] >= 15);
        assert_eq!(flows, vec![11, 7, 1, 9, 1, -4, -9, -11]);
        assert_eq!(run(&loads, 15), (vec![10; 8], 53));
    }

    #[test]
    fn the_backward_half_is_limited_to_the_room_of_the_predecessor() {
        // node 0 fills node 1 up: node 2 sends everything forward
        let loads = [20, 5, 20, 5, 5, 5];
        assert_eq!(
            wave_flows(&loads, |index| loads[index] == 20),
            vec![5, 0, 10, 5, 0, -5]
        );
        // node 1 still has room for 1 object
        let loads = [18, 5, 20, 5, 5, 7];
        assert_eq!(
            wave_flows(&loads, |index| loads[index] >= 18),
            vec![4, -1, 9, 4, -1, -4]
        );
    }

    #[test]
    fn a_node_under_llow_does_not_set_anything_moving() {
        // no hotspot: a node far under the mean does not pull objects, whatever its deficit
        let loads = [11, 11, 13, 2, 12, 12, 11, 11];
        assert_eq!(run(&loads, 15), (loads.to_vec(), 0));

        // two of them side by side
        let loads = [12, 12, 12, 2, 2, 12, 14, 14];
        assert_eq!(wave_flows(&loads, |_| false), vec![0; 8]);
        assert_eq!(run(&loads, 15), (loads.to_vec(), 0));
    }

    #[test]
    fn a_node_under_llow_only_absorbs_what_the_waves_bring() {
        // mean 13.3, H = 14: node 2 takes 8 objects from the two waves of node 0 and stays under H,
        // the others end at H
        let loads = [30, 12, 2, 12, 12, 12];
        let flows = wave_flows(&loads, |index| loads[index] >= 20);
        assert_eq!(flows, vec![8, 6, -2, -4, -6, -8]);
        assert_eq!(run(&loads, 20), (vec![14, 14, 10, 14, 14, 14], 34));
    }

    #[test]
    fn no_node_ends_up_over_lhigh() {
        let mut rng = Lcg(99);
        let (mut hot, mut waves, mut exact) = (0, 0u128, 0u128);
        for case in 0..50_000 {
            let n = 2 + rng.next(24) as usize;
            let scale = [3, 80, 100_000][rng.next(3) as usize];
            let loads: Vec<u64> = (0..n)
                .map(|_| match rng.next(5) {
                    0 | 1 => 0,
                    2 => rng.next(10 * scale),
                    _ => rng.next(scale),
                })
                .collect();
            let (low_ratio, high_ratio) =
                [(0.99, 1.05), (0.5, 1.5), (1.0, 1.0), (0.0, 3.0)][rng.next(4) as usize];
            let params = MigrationParams {
                low_ratio,
                high_ratio,
                min_streak: 0,
            };
            let total: u64 = loads.iter().sum();
            let (_, l_high) = smartnode_band(total as f64 / n as f64, &params);

            let flows = wave_flows(&loads, |index| loads[index] > l_high);
            let after = DynSmart::counts_after(&loads, &flows); // panics on a negative load
            let context = format!("case {case} {loads:?} -> {after:?} (Lhigh {l_high})");
            assert_eq!(after.iter().sum::<u64>(), total, "{context}");
            assert!(after.iter().all(|&load| load <= l_high), "{context}");

            // a hotspot goes down to the mean, the other nodes never go over it
            let mean = total.div_ceil(n as u64);
            for (&before, &now) in loads.iter().zip(&after) {
                if before > l_high {
                    assert_eq!(now, mean, "{context}");
                } else {
                    assert!(
                        before.min(mean) <= now && now <= before.max(mean),
                        "{context}"
                    );
                }
            }

            // nothing moves unless a node is over Lhigh (the nodes under Llow do not count)
            let is_hot = loads.iter().any(|&load| load > l_high);
            assert_eq!(flows.iter().any(|&flow| flow != 0), is_hot, "{context}");
            // no object goes round the whole ring
            assert!(!flows.iter().all(|&flow| flow > 0), "{context}");
            assert!(!flows.iter().all(|&flow| flow < 0), "{context}");

            if is_hot {
                hot += 1;
                waves += cost(&flows);
                let even: Vec<u64> = (0..n as u64)
                    .map(|index| total * (index + 1) / n as u64 - total * index / n as u64)
                    .collect();
                exact += cost(&cheapest_circulation(&flows_from_counts(&loads, &even)));
            }
        }
        assert!(hot > 20_000, "{hot}");
        // on the cases with a hotspot, local decisions cost more hops than the exact balance, but not
        // by much (about 1.25 times)
        assert!(waves < exact * 3 / 2, "{waves} vs {exact}");
    }

    #[test]
    fn one_hotspot_spreads_both_ways_round_the_ring() {
        let mut d = front_hotspot(SmartStrategy::Waves);
        let report = d.rebalance(MigrationParams::default());
        assert!(report.triggered && report.unresolved.is_empty());
        // the excess 245 leaves as 123 + 122, each node crossed keeps 35
        assert_eq!(d.get_loads(), vec![55; 8]);
        assert_eq!(
            report.objects_moved,
            (123 + 88 + 53 + 18) + (122 + 87 + 52 + 17)
        );
        assert_eq!((report.migrations, report.cuts_moved), (8, 8));
        let moved = |from: usize, to: usize| {
            d.migrations[0]
                .iter()
                .find(|m| (m.from, m.to) == (from, to))
                .map(|m| m.cost)
        };
        assert_eq!((moved(0, 1), moved(0, 7)), (Some(123), Some(122)));
        // the lowest keys of node 0 went backwards, across key 0
        assert!(d.bounds.iter().any(KeyBound::is_wrapped), "{:?}", d.bounds);
        assert_consistent(&d);
        assert_routing_is_right(&d);

        assert!(!d.rebalance(MigrationParams::default()).triggered);
    }

    #[test]
    fn a_young_hotspot_does_not_emit() {
        let objects = |counts: [u32; 4], first: u32| {
            let mut id = first;
            let mut out = Vec::new();
            for (node, count) in counts.into_iter().enumerate() {
                for step in 0..count {
                    out.push(seg(64 * node as u64 + u64::from(step % 64), id));
                    id += 1;
                }
            }
            out
        };
        // mean 100, then 110: node 0 is over Lhigh
        let params = MigrationParams {
            low_ratio: 0.5,
            high_ratio: 1.05,
            min_streak: 2,
        };
        let mut d = DynSmart::new(4, 8, 2, SmartStrategy::Waves);
        d.ingest(1.05, objects([130, 90, 90, 90], 0));
        assert!(!d.rebalance(params).triggered, "streak is 1");
        d.ingest(1.05, objects([10, 10, 10, 10], 1000));
        assert!(d.rebalance(params).triggered, "streak is 2");
        assert_eq!(d.get_loads(), vec![110, 110, 110, 110]);
        assert_consistent(&d);
    }

    #[test]
    fn the_ring_stays_valid_when_few_keys_hold_everything() {
        // long runs of equal keys shared by many nodes, and every cut able to move at once
        let mut rng = Lcg(4242);
        let (mut every_cut, mut wrapped) = (0, 0);
        for case in 0..600 {
            let n = [2usize, 3, 4, 8, 16, 32][rng.next(6) as usize];
            let params = MigrationParams {
                low_ratio: [0.99, 0.5][rng.next(2) as usize],
                high_ratio: [1.05, 1.5][rng.next(2) as usize],
                min_streak: 0,
            };
            let mut d = DynSmart::new(n, 8, 2, SmartStrategy::Waves);
            let keys: Vec<u64> = (0..1 + rng.next(4))
                .map(|_| [0, 255, rng.next(256)][rng.next(3) as usize])
                .collect();
            let mut id = 0;
            for round in 0..6 {
                let mut groups: Vec<(u64, u64, usize)> = keys
                    .iter()
                    .map(|&key| (key, key, rng.next(120) as usize))
                    .collect();
                if rng.next(2) == 0 {
                    groups.push((0, 255, rng.next(60) as usize));
                }
                let objects = batch(&mut rng, &groups, &mut id);
                d.ingest(params.high_ratio, objects);
                let report = d.rebalance(params);

                let loads = d.get_loads();
                let context = format!("case {case} round {round} n={n} keys={keys:?} {loads:?}");
                assert!(d.bounds_are_valid(), "{context} {:?}", d.bounds);
                assert_consistent(&d);
                assert!(report.unresolved.is_empty(), "{context}");
                assert_eq!(loads.iter().sum::<u64>(), u64::from(id), "{context}");
                every_cut += usize::from(report.cuts_moved == n);
                wrapped += usize::from(d.bounds.iter().any(KeyBound::is_wrapped));
            }
            assert_routing_is_right(&d);
        }
        assert!(every_cut > 50 && wrapped > 500, "{every_cut} {wrapped}");
    }
}
