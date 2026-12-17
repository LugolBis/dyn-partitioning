//! `Waves`: the excess of the hotspots spreads over the ring as damped waves.
//!
//! A wave only carries a number of objects, its amplitude. A node knows the global mean, Llow, Lhigh,
//! its own load, the wave that reaches it and the room its predecessor noted. With `H = ceil(mean)`
//! and `B = floor(mean)`:
//!  - Emission: a hotspot goes down to `H` and sends its excess in two halves, one each way (d'Alembert).
//!    The backward half is limited to the room of the predecessor, once a wave told it.
//!  - Damping: each node crossed keeps what it can hold under `H`, the wave dies at amplitude 0.
//!  - Superposition: a hotspot crossed by a wave adds its own excess to it and will not emit anymore.
//!  - Rarefaction: then each node still under Llow sends the mirror wave, a deficit of `B - load`
//!    objects. The nodes crossed give what they hold over `B`, the ones under Llow add their deficit.
//!
//! The waves add up on the cuts (opposite ones cancel out) and the objects move once, at the end, with
//! the net flows.

use super::{flows::cancel_rotation, strategies::smartnode_band};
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
    ///  - The nodes under Llow emit whether or not there is a hotspot,
    ///  - When `low_ratio <= 1 <= high_ratio` and every hotspot is treated, all the nodes end up in
    ///    `[Llow, Lhigh]` (the only exception is a mean below 1, where Llow = 1 is out of reach).
    pub(super) fn plan_waves(&self, loads: &[u64], params: &MigrationParams) -> Vec<i128> {
        let mean = loads.iter().sum::<u64>() as f64 / loads.len() as f64;
        let (l_low, _) = smartnode_band(mean, params);
        wave_flows(loads, l_low, |index| {
            self.is_hotspot(index, params.min_streak)
        })
    }
}

/// Net flows across the cuts once all the waves died: first the ones of the hotspots, then the ones of
/// the nodes left under `l_low`.
fn wave_flows(loads: &[u64], l_low: u64, is_hotspot: impl Fn(usize) -> bool) -> Vec<i128> {
    let (total, num_nodes) = (loads.iter().sum::<u64>(), loads.len() as u64);
    let ceil = total.div_ceil(num_nodes) as i128;
    let floor = (total / num_nodes) as i128;

    // Surplus: the charge of a node is its excess over `ceil`, or minus the room it has under it
    let mut imbalance: Vec<i128> = loads.iter().map(|&load| load as i128 - ceil).collect();
    let surplus = emit_waves(&mut imbalance, true, |index, charge| {
        charge > 0 && is_hotspot(index)
    });

    // Deficit: the same waves seen upside down, the charge is what the node lacks to reach `floor`
    for charge in imbalance.iter_mut() {
        *charge = floor - (*charge + ceil);
    }
    let tolerated = (floor - l_low as i128).max(0);
    let deficit = emit_waves(&mut imbalance, false, |_, charge| charge > tolerated);

    // a deficit that goes one way pulls objects the other way
    let mut flows: Vec<i128> = surplus
        .iter()
        .zip(&deficit)
        .map(|(surplus, deficit)| surplus - deficit)
        .collect();
    cancel_rotation(&mut flows);
    flows
}

/// Run the waves of every source, in node order, and return their net amplitude across each cut
/// (positive: `j -> j + 1`).
///
/// `imbalance[i]` is what the node `i` has to give away (`> 0`) or minus what it can absorb (`< 0`); it is
/// updated. `emits(i, charge)` tells the sources and must refuse a charge of 0, the one of a source that
/// already emitted. With `capped` the wave half is limited to the perimeter of the predecessor.
///
/// The imbalance must sum to 0 or less: the perimeter left on the ring is then never smaller than the amplitude
/// in transit, so a wave dies before it comes back to its source.
fn emit_waves(
    imbalance: &mut [i128],
    capped: bool,
    emits: impl Fn(usize, i128) -> bool,
) -> Vec<i128> {
    let num_nodes = imbalance.len();
    let mut flows = vec![0i128; num_nodes];
    // Propagated note for each node when a wave leaves it, unlimited as long as none did
    let mut propagated = vec![i128::MAX; num_nodes];

    for index in 0..num_nodes {
        // We check if the node emits a wave
        if !emits(index, imbalance[index]) {
            continue;
        }

        let excess = std::mem::take(&mut imbalance[index]);
        propagated[index] = 0;

        let mut wave = excess / 2;
        if capped {
            wave = wave.min(propagated[(index + num_nodes - 1) % num_nodes]);
        }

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
    use super::*;
    use crate::smart_wrapper::models::{KeyBound, SmartStrategy};

    /// `(new loads, objects moved hop by hop)` with fixed thresholds: hotspot from `l_high` included.
    fn run(loads: &[u64], l_low: u64, l_high: u64) -> (Vec<u64>, u128) {
        let flows = wave_flows(loads, l_low, |index| loads[index] >= l_high);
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
        let flows = wave_flows(&loads, 5, |index| loads[index] >= 15);
        assert_eq!(flows, vec![5, 1, -4, 4, 1, 0, -5, -5]);
        assert_eq!(
            run(&loads, 5, 15),
            (vec![10, 10, 9, 10, 10, 10, 10, 11], 25)
        );
    }

    #[test]
    fn a_wave_takes_the_excess_of_the_hotspots_it_crosses() {
        // the wave of node 0 reaches node 3 with 1 object left and leaves it with 9
        let loads = [32, 6, 4, 18, 2, 5, 5, 8];
        let flows = wave_flows(&loads, 5, |index| loads[index] >= 15);
        assert_eq!(flows, vec![11, 7, 1, 9, 1, -4, -9, -11]);
        assert_eq!(run(&loads, 5, 15), (vec![10; 8], 53));
    }

    #[test]
    fn the_backward_half_is_limited_to_the_room_of_the_predecessor() {
        // node 0 fills node 1 up: node 2 sends everything forward
        let loads = [20, 5, 20, 5, 5, 5];
        assert_eq!(
            wave_flows(&loads, 1, |index| loads[index] == 20),
            vec![5, 0, 10, 5, 0, -5]
        );
        // node 1 still has room for 1 object
        let loads = [18, 5, 20, 5, 5, 7];
        assert_eq!(
            wave_flows(&loads, 1, |index| loads[index] >= 18),
            vec![4, -1, 9, 4, -1, -4]
        );
    }

    #[test]
    fn a_node_under_llow_pulls_objects_from_both_sides() {
        // no hotspot: the deficit 10 - 2 goes 4 each way, each node gives what it holds over 10
        let loads = [11, 11, 13, 2, 12, 12, 11, 11];
        let (after, moved) = run(&loads, 5, 15);
        assert_eq!(after, vec![11, 10, 10, 10, 10, 10, 11, 11]);
        assert_eq!(moved, 4 + 1 + 4 + 2);

        // two of them side by side: the first wave takes the deficit of the second one over
        let loads = [12, 12, 12, 2, 2, 12, 14, 14];
        let flows = wave_flows(&loads, 5, |_| false);
        assert_eq!(flows, vec![0, 2, 4, -4, -12, -10, -6, -2]);
        assert_eq!(DynSmart::counts_after(&loads, &flows), vec![10; 8]);

        // Llow tolerates it
        assert_eq!(run(&loads, 2, 15), (loads.to_vec(), 0));
    }

    #[test]
    fn every_node_ends_up_between_the_thresholds() {
        let mut rng = Lcg(99);
        let (mut hot, mut low_only, mut waves, mut exact) = (0, 0, 0u128, 0u128);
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
            let (l_low, l_high) = smartnode_band(total as f64 / n as f64, &params);

            let flows = wave_flows(&loads, l_low, |index| loads[index] > l_high);
            let after = DynSmart::counts_after(&loads, &flows); // panics on a negative load
            let context = format!("case {case} {loads:?} -> {after:?} [{l_low}, {l_high}]");
            assert_eq!(after.iter().sum::<u64>(), total, "{context}");
            assert!(after.iter().all(|&load| load <= l_high), "{context}");
            if total >= n as u64 {
                assert!(after.iter().all(|&load| load >= l_low), "{context}");
            }

            // nothing to do when all the nodes are already in the band
            let is_hot = loads.iter().any(|&load| load > l_high);
            let is_low = loads.iter().any(|&load| load < l_low) && total >= n as u64;
            assert_eq!(
                flows.iter().any(|&flow| flow != 0),
                is_hot || is_low,
                "{context}"
            );
            // no object goes round the whole ring
            assert!(!flows.iter().all(|&flow| flow > 0), "{context}");
            assert!(!flows.iter().all(|&flow| flow < 0), "{context}");

            hot += usize::from(is_hot);
            low_only += usize::from(is_low && !is_hot);
            waves += cost(&flows);
            let even: Vec<u64> = (0..n as u64)
                .map(|index| total * (index + 1) / n as u64 - total * index / n as u64)
                .collect();
            exact += cost(&cheapest_circulation(&flows_from_counts(&loads, &even)));
        }
        assert!(hot > 20_000 && low_only > 500, "{hot} {low_only}");
        // local decisions cost more hops than the exact balance, but not by much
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
        // mean 100, then 110: node 0 is over Lhigh, no node is under Llow = 50 % of the mean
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
                let (l_low, _) = smartnode_band(f64::from(id) / n as f64, &params);
                assert!(
                    (id as usize) < n || loads.iter().all(|&load| load >= l_low),
                    "{context}"
                );
                every_cut += usize::from(report.cuts_moved == n);
                wrapped += usize::from(d.bounds.iter().any(KeyBound::is_wrapped));
            }
            assert_routing_is_right(&d);
        }
        assert!(every_cut > 50 && wrapped > 500, "{every_cut} {wrapped}");
    }
}
