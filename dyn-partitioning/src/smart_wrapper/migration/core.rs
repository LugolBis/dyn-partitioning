use super::flows::Applied;
use crate::smart_wrapper::{
    core::DynSmart,
    models::{MigrationParams, SmartStrategy},
};

#[derive(Debug, Clone, Default)]
pub struct MigrationReport {
    /// False when nothing had to move (no hotspot, or hotspots that cannot spill).
    pub triggered: bool,
    /// Number of `Migration` records appended to this round.
    pub migrations: usize,
    /// Number of distinct cuts that moved.
    pub cuts_moved: usize,
    /// Sum of `Migration::cost`, hop by hop: an object that crosses several cuts is counted at each.
    pub objects_moved: u64,
    /// Distinct objects that changed node (<= `objects_moved`).
    pub objects_relocated: u64,
    pub loads_before: Vec<u64>,
    pub loads_after: Vec<u64>,
    /// Nodes still over Lhigh after the migration (e.g. a successor that received too much).
    pub unresolved: Vec<usize>,
}

impl DynSmart {
    /// Migrate the data of the hotspots following `self.strategy`, then update `bounds`, the objects
    /// stored by the nodes, the Chord ring (ids = upper bounds, fingers) and the last round of `meta`
    /// (the loads). The migrations are appended to the slot of the current round (`self.migrations`).
    ///
    /// Every cut can move, the cut `n-1 -> 0` included (except with `SuccessorOnly` and `Neighbors`): a
    /// node may end up owning keys on both sides of key 0 (wrapped bound).
    ///  - `SuccessorOnly`: as soon as one hotspot exists, the layout of `SmartDirect::finalize` on all
    ///    the stored objects (global mean T/N, band `[Llow, Lhigh]`): the nodes are filled in key
    ///    order from node 0, so nothing goes round the ring and the last node keeps what is left.
    ///  - `Global`: as soon as one hotspot exists, the objects are redistributed with the ideal
    ///    equi-depth bounds (T/N objects per node, remainder spread), placed on the ring so that the
    ///    fewest objects move. Needs the key distribution of all the nodes (global statistics):
    ///    O(T log T), all the objects go through one `Vec`.
    ///  - `Neighbors(k)`: the same sweep as `SuccessorOnly`, but the mean (hence Llow / Lhigh) of each
    ///    node is the one of its window (its `k` ring-predecessors, itself and its `k` ring-successors)
    ///    and the band is placed around the cumulated means (see `plan_neighbors`).
    ///  - `SuccessorPredecessor`: each hotspot gives shares of its excess to both ring neighbors.
    ///  - `Waves`: each hotspot sends its excess over the mean both ways, the nodes crossed absorb what
    ///    they can hold under the mean. Nothing moves without a hotspot, and a node under Llow only
    ///    absorbs (see `waves`).
    pub fn rebalance(&mut self, params: MigrationParams) -> MigrationReport {
        self.align_migration_slots();
        let loads_before = self.get_loads();
        if self.observed.is_none() {
            return MigrationReport {
                loads_after: loads_before.clone(),
                loads_before,
                ..Default::default()
            };
        }

        let mut loads = loads_before.clone();
        let strategy = self.strategy;
        let (applied, neighs) = match strategy {
            SmartStrategy::SuccessorOnly => match self.plan_successor_only(&loads, &params) {
                Some(flows) => (self.apply_flows(&mut loads, &flows), None),
                None => (Applied::default(), None),
            },
            SmartStrategy::Global => match self.plan_global(&loads, &params) {
                Some(flows) => (self.apply_flows(&mut loads, &flows), None),
                None => (Applied::default(), None),
            },
            SmartStrategy::OP => (Applied::default(), None),
            SmartStrategy::Neighbors(neighs) => {
                match self.plan_neighbors(&loads, &params, neighs) {
                    Some(flows) => (self.apply_flows(&mut loads, &flows), Some(neighs)),
                    None => (Applied::default(), Some(neighs)),
                }
            }
            SmartStrategy::SuccessorPredecessor(percent_succ, percent_pred) => (
                self.migrate_both(&mut loads, percent_succ, percent_pred, &params),
                None,
            ),
            SmartStrategy::Waves => {
                let flows = self.plan_waves(&loads, &params);
                (self.apply_flows(&mut loads, &flows), None)
            }
        };

        self.finish_rebalance(&params, loads_before, loads, applied, neighs)
    }

    /// $M_n(t)$: objects that crossed the lower or the upper bound of `node` during `round`.
    pub fn node_migration_cost(&self, round: usize, node: usize) -> u64 {
        self.migrations.get(round).map_or(0, |round| {
            round
                .iter()
                .filter(|migration| migration.from == node || migration.to == node)
                .map(|migration| migration.cost)
                .sum()
        })
    }
}

#[cfg(test)]
pub(in crate::smart_wrapper) mod test_utils {
    use std::collections::HashMap;

    use smartnode::node::Segment;

    use crate::smart_wrapper::{core::DynSmart, models::SmartStrategy};

    /// Tiny deterministic generator (no extra dependency).
    pub struct Lcg(pub u64);
    impl Lcg {
        pub fn next(&mut self, modulo: u64) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 33) % modulo
        }
    }

    pub fn seg(key: u64, id: u32) -> Segment {
        Segment::new("u".to_string(), 0, id, key, 0.0, 0.0, 0, "")
    }

    /// `(first_key, last_key, count)` groups -> segments with unique `segment_id`s.
    pub fn batch(rng: &mut Lcg, groups: &[(u64, u64, usize)], next_id: &mut u32) -> Vec<Segment> {
        let mut out = Vec::new();
        for &(lo, hi, count) in groups {
            for _ in 0..count {
                out.push(seg(lo + rng.next(hi - lo + 1), *next_id));
                *next_id += 1;
            }
        }
        out
    }

    /// Node of every object, by `segment_id`.
    pub fn owners(d: &DynSmart) -> HashMap<u32, usize> {
        let mut map = HashMap::new();
        for (index, node) in d.net.nodes.iter().enumerate() {
            for segment in node.iter_segments() {
                map.insert(segment.segment_id, index);
            }
        }
        map
    }

    /// Bounds, ring, loads (from `meta`) and stored objects all agree.
    pub fn assert_consistent(d: &DynSmart) {
        assert!(d.bounds_are_valid(), "{:?}", d.bounds);
        assert!(!d.fingers_stale, "fingers are stale");
        let n = d.bounds.len();
        let loads = d.get_loads();
        for (index, bound) in d.bounds.iter().enumerate() {
            let node = &d.net.nodes[index];
            assert_eq!(node.node_id, bound.upper, "node {index}: id vs bound");
            assert_eq!(
                d.net.node_ids[index], bound.upper,
                "node {index}: node_ids vs bound"
            );
            assert_eq!(
                d.net.fingers[index][0],
                (index + 1) % n,
                "node {index}: fingers[0]"
            );
            assert_eq!(
                node.data_len() as u64,
                loads[index],
                "node {index}: loads vs storage"
            );
            for segment in node.iter_segments() {
                assert!(
                    bound.contains(segment.sfc_key),
                    "node {index}: key {} outside {bound:?}",
                    segment.sfc_key
                );
            }
        }
    }

    /// Chord lookup agrees with the bounds for every entry node and every key (key space [0, 255]).
    pub fn assert_routing_is_right(d: &DynSmart) {
        for key in 0..=255u64 {
            for entry in 0..d.bounds.len() {
                assert_eq!(
                    Some(d.lookup(entry, key).0),
                    d.candidates(key).next(),
                    "entry {entry} key {key}"
                );
            }
        }
    }

    /// `from` and `to` are neighbours on the ring of `n` nodes.
    pub fn ring_adjacent(n: usize, from: usize, to: usize) -> bool {
        (from + 1) % n == to || (to + 1) % n == from
    }

    /// 8 nodes of 32 keys: 300 objects on node 0, 20 on each other node. T = 440, Lhigh = 58.
    pub fn front_hotspot(strategy: SmartStrategy) -> DynSmart {
        let mut rng = Lcg(5);
        let mut id = 0;
        let mut groups = vec![(0u64, 31u64, 300usize)];
        groups.extend((1..8u64).map(|k| (32 * k, 32 * k + 31, 20usize)));
        let mut d = DynSmart::new(8, 8, 2, strategy);
        d.ingest(1.05, batch(&mut rng, &groups, &mut id));
        d
    }
}

#[cfg(test)]
mod tests {
    use super::test_utils::*;
    use super::*;

    #[test]
    fn successor_only_fills_the_nodes_in_key_order() {
        let mut d = front_hotspot(SmartStrategy::SuccessorOnly);
        let before = owners(&d);

        let report = d.rebalance(MigrationParams::default());
        assert!(report.triggered);
        // as `SmartDirect`: Llow = 54, Lhigh = 58, a node closes on a run of equal keys
        assert_eq!(d.get_loads(), vec![58, 58, 58, 58, 58, 55, 56, 39]);
        assert!(report.unresolved.is_empty());
        assert_eq!(report.loads_before[0], 300);

        // 7 adjacent migrations, hop by hop, all towards the successor
        assert_eq!(d.migrations.len(), 1);
        let costs: Vec<u64> = d.migrations[0].iter().map(|m| m.cost).collect();
        assert_eq!(costs, vec![242, 204, 166, 128, 90, 55, 19]);
        assert!(
            d.migrations[0]
                .iter()
                .enumerate()
                .all(|(i, m)| m.from == i && m.to == i + 1)
        );
        assert_eq!(report.objects_moved, 904);
        assert_eq!(report.cuts_moved, 7);
        assert_eq!(d.epoch, 1);

        // distinct objects that changed node < hop-by-hop cost (transit objects count at each cut)
        let after = owners(&d);
        let changed = before
            .iter()
            .filter(|(id, node)| after[id] != **node)
            .count() as u64;
        assert_eq!(report.objects_relocated, changed);
        assert!(
            changed < report.objects_moved,
            "{changed} vs {}",
            report.objects_moved
        );

        assert_consistent(&d);
        assert_routing_is_right(&d);

        // the round is closed again in its final state: no breach left, counts = loads
        for (i, meta) in d.meta.iter().enumerate() {
            assert_eq!(meta.objects_count.len(), 1);
            assert_eq!(*meta.objects_count.last().unwrap(), d.get_loads()[i]);
            assert_eq!(*meta.breach_streak.last().unwrap(), None);
        }
        assert_eq!(d.node_migration_cost(0, 0), 242);
        assert_eq!(d.node_migration_cost(0, 3), 166 + 128);
    }

    #[test]
    fn single_hop_migration_counts_exactly_the_objects_that_changed_owner() {
        // T = 108, Llow = 26, Lhigh = 29, one object per key: every node ends with 27, so only the
        // cut 0 -> 1 moves and nothing is in transit
        let mut d = DynSmart::new(4, 8, 2, SmartStrategy::SuccessorOnly);
        let keys = (0..40u64).chain(64..78).chain(128..155).chain(192..219);
        d.ingest(1.05, keys.zip(0..).map(|(key, id)| seg(key, id)).collect());
        let before = owners(&d);

        let report = d.rebalance(MigrationParams::default());
        let after = owners(&d);
        let changed = before
            .iter()
            .filter(|(id, node)| after[id] != **node)
            .count() as u64;
        assert_eq!(d.get_loads(), vec![27; 4]);
        assert_eq!(changed, 13);
        assert_eq!(report.objects_moved, changed);
        assert_eq!(report.objects_relocated, changed);
        assert_eq!(report.migrations, 1);
        assert_consistent(&d);
    }

    #[test]
    fn successor_only_never_moves_the_wrap_cut() {
        let mut rng = Lcg(2);
        let mut id = 0;
        let mut d = DynSmart::new(8, 8, 2, SmartStrategy::SuccessorOnly);
        d.ingest(
            1.05,
            batch(&mut rng, &[(0, 223, 70), (224, 255, 300)], &mut id),
        );
        let report = d.rebalance(MigrationParams::default());
        assert!(report.triggered);

        // the hotspot is at the end of the key ring: like `SmartDirect`, nothing goes on to node 0,
        // the nodes before it (under Llow) take its objects
        assert!(d.migrations[0].iter().any(|m| (m.from, m.to) == (7, 6)));
        assert!(d.migrations[0].iter().all(|m| m.from.abs_diff(m.to) == 1));
        assert_eq!(d.origin, 0);
        assert!(
            d.bounds.iter().all(|bound| !bound.is_wrapped()),
            "{:?}",
            d.bounds
        );
        assert_eq!((d.bounds[0].lower, d.bounds[7].upper), (0, 255));
        assert_consistent(&d);
        assert_routing_is_right(&d);

        // the next keys are routed with the new bounds
        d.ingest(1.05, vec![seg(255, 10_000), seg(0, 10_001)]);
        assert_consistent(&d);
        assert_eq!(d.query_range_with_nodes(3, (255, 255)).nodes, vec![7]);
    }

    #[test]
    fn global_moves_the_fewest_objects_round_the_ring() {
        let mut d = front_hotspot(SmartStrategy::Global);
        let report = d.rebalance(MigrationParams::default());
        assert!(report.triggered);
        assert_eq!(d.get_loads(), vec![55; 8]);
        // flows 140, 105, 70, 35, 0, -35, -70, -105: node 0 also spills backwards, to node 7
        assert_eq!(report.objects_moved, 560);
        assert_eq!(report.cuts_moved, 7);
        assert!(
            d.migrations[0]
                .iter()
                .any(|m| (m.from, m.to) == (0, 7) && m.cost == 105)
        );
        // node 7 took the head of node 0 (keys from 0 up) and gave its old keys to node 6, which
        // now owns keys on both sides of key 0
        assert!(d.bounds[6].is_wrapped(), "{:?}", d.bounds);
        assert!(d.bounds[6].contains(255) && d.bounds[6].contains(0));
        assert!(d.bounds[7].upper < 32, "{:?}", d.bounds);
        assert_eq!(d.origin, 6);
        assert_consistent(&d);
        assert_routing_is_right(&d);
    }

    #[test]
    fn successor_predecessor_with_every_cut_moving() {
        // hotspots on every other node: every cut has a flow, the cut 3 -> 0 included, so the whole
        // ring is rebuilt at once (both signs of the flow across the cut 3 -> 0)
        for hot in [[0usize, 2], [1, 3]] {
            let mut rng = Lcg(8);
            let mut id = 0;
            let mut d = DynSmart::new(4, 8, 2, SmartStrategy::SuccessorPredecessor(0.75, 0.25));
            let groups: Vec<(u64, u64, usize)> = (0..4u64)
                .map(|node| {
                    let count = if hot.contains(&(node as usize)) {
                        100
                    } else {
                        10
                    };
                    (64 * node, 64 * node + 63, count)
                })
                .collect();
            d.ingest(1.05, batch(&mut rng, &groups, &mut id));
            let before = owners(&d);

            let report = d.rebalance(MigrationParams::default());
            assert!(report.triggered);
            assert_eq!(report.cuts_moved, 4, "{hot:?}");
            // excess 45: 33 to the successor, 11 to the predecessor
            for &h in &hot {
                assert_eq!(d.get_loads()[h], 100 - 33 - 11, "{hot:?}");
            }
            assert!(
                d.migrations[0]
                    .iter()
                    .any(|m| ring_adjacent(4, m.from, m.to)
                        && (m.from == 3 && m.to == 0 || m.from == 0 && m.to == 3)),
                "{hot:?}: nothing crossed the cut 3 -> 0"
            );
            let after = owners(&d);
            let changed = before
                .iter()
                .filter(|(id, node)| after[id] != **node)
                .count();
            assert_eq!(report.objects_relocated, changed as u64, "{hot:?}");
            assert!(
                d.bounds.iter().any(|bound| bound.is_wrapped()),
                "{hot:?} {:?}",
                d.bounds
            );
            assert_consistent(&d);
            assert_routing_is_right(&d);
        }
    }

    #[test]
    fn global_gives_every_node_the_ideal_count() {
        let mut d = front_hotspot(SmartStrategy::Global);
        let report = d.rebalance(MigrationParams::default());
        assert!(report.triggered);
        assert_eq!(d.get_loads(), vec![55; 8]);
        assert!(report.unresolved.is_empty());
        assert_consistent(&d);
        assert_routing_is_right(&d);

        // not triggered when nothing is over Lhigh
        assert!(!d.rebalance(MigrationParams::default()).triggered);
    }

    #[test]
    fn global_splits_a_giant_run_with_shared_keys() {
        let mut rng = Lcg(4);
        let mut id = 0;
        let mut d = DynSmart::new(8, 8, 2, SmartStrategy::Global);
        let mut objects = batch(&mut rng, &[(0, 9, 10)], &mut id);
        objects.extend((0..300).map(|i| seg(100, 1000 + i)));
        d.ingest(1.05, objects);

        let report = d.rebalance(MigrationParams::default());
        assert!(report.triggered);
        let loads = d.get_loads();
        assert!(
            loads.iter().max().unwrap() - loads.iter().min().unwrap() <= 1,
            "{loads:?}"
        );

        assert!(
            d.candidates(100).len() > 1,
            "the run of key 100 must be shared: {:?}",
            d.bounds
        );
        assert!(d.bounds.windows(2).any(|w| w[1].lower == w[0].upper));
        assert_consistent(&d);
        assert_routing_is_right(&d);
        assert!(d.query_range_with_nodes(0, (100, 100)).segments.len() >= 300);

        // later objects of the same key are spread over the candidates
        d.ingest(1.05, (0..40).map(|i| seg(100, 2000 + i)).collect());
        assert_consistent(&d);
        assert_eq!(d.get_loads().iter().sum::<u64>(), 350);
    }

    #[test]
    fn neighbors_spreads_a_hotspot_towards_its_local_means() {
        let mut d = front_hotspot(SmartStrategy::Neighbors(1));
        let report = d.rebalance(MigrationParams::default());
        assert!(report.triggered);
        assert_consistent(&d);
        assert_routing_is_right(&d);
        // adjacent nodes only, one move per cut
        assert!(
            d.migrations[0]
                .iter()
                .all(|m| ring_adjacent(8, m.from, m.to))
        );
        assert_eq!(report.migrations, report.cuts_moved);
        // the windows of the nodes 7, 0 and 1 hold the hotspot: their mean is 113, the others' is 20
        let loads = d.get_loads();
        assert!(
            loads[0] >= 112 && loads[0] <= 119 && loads[1] >= 112 && loads[1] <= 119,
            "{loads:?}"
        );
        assert_eq!(d.get_loads().iter().sum::<u64>(), 440);
    }

    #[test]
    fn min_streak_waits_for_the_hotspot_to_last() {
        let mut rng = Lcg(1);
        let mut id = 0;
        let mut d = DynSmart::new(4, 8, 2, SmartStrategy::SuccessorOnly);
        let patient = MigrationParams {
            min_streak: 2,
            ..Default::default()
        };

        d.ingest(
            1.05,
            batch(&mut rng, &[(0, 63, 100), (64, 255, 30)], &mut id),
        );
        assert!(!d.rebalance(patient).triggered, "streak is 1");

        d.ingest(1.05, batch(&mut rng, &[(0, 63, 100)], &mut id));
        assert_eq!(*d.meta[0].breach_streak.last().unwrap(), Some(2));
        assert!(d.rebalance(patient).triggered, "streak is 2");
        assert_eq!(*d.meta[0].breach_streak.last().unwrap(), None); // mitigated: streak restarts
        assert_consistent(&d);
    }

    #[test]
    fn successor_predecessor_does_nothing_without_hotspot() {
        // one object on 4 nodes: mean 0.25, Lhigh = 1, nobody is over it
        let mut d = DynSmart::new(4, 8, 2, SmartStrategy::SuccessorPredecessor(0.5, 0.5));
        d.ingest(1.05, vec![seg(1, 0)]);
        let report = d.rebalance(MigrationParams::default());
        assert!(!report.triggered && report.unresolved.is_empty());
        assert_eq!(d.get_loads().iter().sum::<u64>(), 1);
    }

    #[test]
    fn set_loads_replaces_the_last_round() {
        let mut d = front_hotspot(SmartStrategy::SuccessorOnly);
        assert_eq!(d.get_loads()[0], 300);
        let mut loads = d.get_loads();
        loads[0] -= 100;
        loads[1] += 100;

        d.set_loads(1.05, loads.clone());
        assert_eq!(d.get_loads(), loads);
        assert!(d.meta.iter().all(|meta| meta.objects_count.len() == 1)); // replaced, not appended
        assert!(
            d.meta
                .iter()
                .all(|meta| meta.l_imb.len() == 1 && meta.breach_streak.len() == 1)
        );
        assert_eq!(d.meta[1].l_imb[0], 120.0 - 55.0);

        // before any round it opens one
        let mut fresh = DynSmart::new(4, 8, 2, SmartStrategy::Global);
        fresh.set_loads(1.05, vec![1, 2, 3, 4]);
        assert_eq!(fresh.get_loads(), vec![1, 2, 3, 4]);
    }

    #[test]
    fn migrations_have_one_slot_per_round_whatever_ingest_does() {
        let mut rng = Lcg(6);
        let mut id = 0;
        let mut d = DynSmart::new(8, 8, 2, SmartStrategy::SuccessorOnly);
        d.ingest(1.05, batch(&mut rng, &[(0, 255, 80)], &mut id));
        d.ingest(1.05, batch(&mut rng, &[(0, 255, 80)], &mut id));
        d.ingest(1.05, batch(&mut rng, &[(0, 31, 400)], &mut id)); // round 2: hotspot on node 0
        assert!(d.migrations.is_empty());

        assert!(d.rebalance(MigrationParams::default()).triggered);
        assert_eq!(d.migrations.len(), 3);
        assert!(d.migrations[0].is_empty() && d.migrations[1].is_empty());
        assert!(!d.migrations[2].is_empty());
        assert_eq!(d.node_migration_cost(2, 0), d.migrations[2][0].cost);
        assert_eq!(d.node_migration_cost(0, 0), 0);
    }

    #[test]
    fn rebalancing_keeps_every_invariant_over_several_rounds() {
        let mut rng = Lcg(31337);
        let mut wrapped_cases = 0;
        for case in 0..300 {
            let n = [2usize, 4, 8, 16][rng.next(4) as usize];
            let strategy = match rng.next(5) {
                0 => SmartStrategy::SuccessorOnly,
                1 => SmartStrategy::Global,
                2 => SmartStrategy::SuccessorPredecessor(
                    rng.next(11) as f64 / 10.0,
                    rng.next(11) as f64 / 10.0,
                ),
                3 => SmartStrategy::Waves,
                _ => SmartStrategy::Neighbors(rng.next(4) as usize),
            };
            let mut d = DynSmart::new(n, 8, 2, strategy);
            let mut id = 0;
            let mut total = 0;
            for round in 0..4 {
                let hot_lo = rng.next(200);
                let groups = [
                    (0, 255, rng.next(80) as usize),
                    (hot_lo, hot_lo + rng.next(40), rng.next(250) as usize),
                    (100, 100, rng.next(100) as usize), // duplicates
                    // hotspot on both sides of key 0, and duplicates on the ring end
                    (240, 255, rng.next(150) as usize),
                    (0, 10, rng.next(150) as usize),
                    (255, 255, rng.next(40) as usize),
                ];
                let all = batch(&mut rng, &groups, &mut id);
                total += all.len() as u64;
                d.ingest(1.05, all);
                let placed = owners(&d); // owners after the ingest, before the migration
                let params = MigrationParams {
                    low_ratio: 0.99,
                    high_ratio: 1.05,
                    min_streak: rng.next(2) as u8,
                };
                let report = d.rebalance(params);
                let after = owners(&d);
                let changed = placed
                    .iter()
                    .filter(|(id, node)| after[id] != **node)
                    .count() as u64;

                assert_consistent(&d);
                assert_eq!(
                    d.get_loads().iter().sum::<u64>(),
                    total,
                    "case {case} round {round} {strategy:?}"
                );
                assert_eq!(report.loads_after, d.get_loads());
                assert_eq!(
                    report.objects_relocated, changed,
                    "case {case} round {round} {strategy:?}"
                );
                assert_eq!(
                    report.migrations, report.cuts_moved,
                    "case {case} round {round} {strategy:?}"
                );
                assert!(report.objects_relocated <= report.objects_moved);
                for meta in &d.meta {
                    assert_eq!(meta.objects_count.len(), round + 1);
                }
                assert_eq!(d.migrations.len(), round + 1);
                // every migration is between adjacent nodes on the ring
                for m in d.migrations.iter().flatten() {
                    assert!(ring_adjacent(n, m.from, m.to), "{m:?}");
                }
            }
            assert_routing_is_right(&d);
            wrapped_cases += usize::from(d.bounds.iter().any(|bound| bound.is_wrapped()));
        }
        assert!(
            wrapped_cases > 50,
            "only {wrapped_cases} cases ended with a wrapped bound"
        );
    }
}
