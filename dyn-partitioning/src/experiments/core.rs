//! Experiment runner for `DynSmart` (SmartNode with batched ingestion and dynamic rebalancing).
//!
//! Flow: parquet -> rounds of `placement.rebalance_window` seconds -> for each round, every config
//! `ingest`s then `rebalance`s its own `DynSmart` (strategy and ratios from `placement`) -> CSV
//! exports -> sanity probe -> query windows.
//!
//! Several configs can run together: the parquet is read once, every round is handed to all the
//! `DynSmart` (one per config) and they consume it in parallel, each one writing its own run
//! directory. All the configs must therefore read the same segments (see `check_cfg_consistency`).

use super::{
    helpers::{
        batch_rows, check_cfg_consistency, create_csv, make_run_dir, opt, run_stamp, sanity_probe,
        std_dev,
    },
    reader::{IngestStats, ingest_parquet},
};

use crate::{
    config::Config,
    experiments::{adapters::legacy_config, helpers::run_label, reader::ingest_fast_parquet},
    smart_wrapper::{core::DynSmart, models::MigrationParams},
};

use rayon::prelude::*;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use smartnode::config as sn;
use smartnode::node::Segment;
use smartnode::placement::Placement;
use smartnode::planner::{PlanResult, plan_window};
use smartnode::query::QueryExecutor;
use smartnode::sfc::build_sfc_params;

type IngestFn =
    fn(&Vec<Config>, &smartnode::sfc::SfcParams, u64, &mut dyn FnMut(Vec<Segment>)) -> IngestStats;

/// One config of the experiment: its `DynSmart`, its output and its counters.
struct Run<'a> {
    cfg: &'a Config,
    /// `smartnode` (sfc / planner / query) still takes its own `Config`.
    legacy: sn::Config,
    /// Tag of the lines it prints, e.g. `02_SuccessorOnly_z3`.
    label: String,
    run_dir: PathBuf,
    dyn_smart: DynSmart,
    params: MigrationParams,
    rounds_csv: BufWriter<File>,
    round: usize,
    total_rebalance_ms: u128,
}

impl<'a> Run<'a> {
    fn new(index: usize, total: usize, cfg: &'a Config, stamp: &str, ring_m: usize) -> Self {
        let label = run_label(index, cfg);

        // 1) output directory (one per config: they all start in the same second)
        let run_dir = make_run_dir(cfg, stamp, (total > 1).then_some(label.as_str()));
        println!("[{label}] Output dir = {}", run_dir.display());

        // 2) DynSmart: the strategy comes from `placement.strategy`
        let num_nodes = cfg.network.num_nodes.max(1);
        let tail_bits = cfg.experiment.stop_tail_bits;
        let dyn_smart = DynSmart::new(num_nodes, ring_m, tail_bits, cfg.placement.strategy);
        let params = MigrationParams {
            low_ratio: cfg.placement.low_ratio,
            high_ratio: cfg.placement.high_ratio,
            min_streak: 0,
        };
        println!(
            "[{label}] DynSmart: strategy={:?} nodes={num_nodes} low_ratio={:.3} high_ratio={:.3}",
            cfg.placement.strategy, params.low_ratio, params.high_ratio
        );

        // 3) one line per round
        let mut rounds_csv =
            BufWriter::new(File::create(run_dir.join("rounds.csv")).expect("create rounds.csv"));
        writeln!(
            rounds_csv,
            "round,rows,total_objects,ingest_ms,rebalance_ms,triggered,migrations,cuts_moved,\
             objects_moved,objects_relocated,unresolved,max_load_before,max_load_after,std_before,std_after"
        )
        .ok();

        Self {
            cfg,
            legacy: legacy_config(cfg),
            label,
            run_dir,
            dyn_smart,
            params,
            rounds_csv,
            round: 0,
            total_rebalance_ms: 0,
        }
    }

    /// One round: `ingest` the segments, then `rebalance`.
    fn on_round(&mut self, segments: Vec<Segment>) {
        let rows = segments.len();
        let round = self.round;

        let t = Instant::now();
        self.dyn_smart.ingest(self.params.high_ratio, segments);
        let ingest_ms = t.elapsed().as_millis();

        let t = Instant::now();
        let report = self.dyn_smart.rebalance(self.params);
        let rebalance_ms = t.elapsed().as_millis();
        self.total_rebalance_ms += rebalance_ms;

        let total: u64 = report.loads_after.iter().sum();
        let max_before = report.loads_before.iter().max().copied().unwrap_or(0);
        let max_after = report.loads_after.iter().max().copied().unwrap_or(0);
        let (std_before, std_after) = (std_dev(&report.loads_before), std_dev(&report.loads_after));
        writeln!(
            self.rounds_csv,
            "{round},{rows},{total},{ingest_ms},{rebalance_ms},{},{},{},{},{},{},{max_before},{max_after},{std_before:.2},{std_after:.2}",
            report.triggered,
            report.migrations,
            report.cuts_moved,
            report.objects_moved,
            report.objects_relocated,
            report.unresolved.len(),
        )
        .ok();
        self.rounds_csv.flush().ok();
        println!(
            "[{} round {round}] +{rows} rows (total {total}) | rebalance: triggered={} cuts={} moved={} relocated={} | \
             max load {max_before} -> {max_after} | unresolved={} | {rebalance_ms} ms",
            self.label,
            report.triggered,
            report.cuts_moved,
            report.objects_moved,
            report.objects_relocated,
            report.unresolved.len()
        );
        self.round += 1;
    }

    /// Everything after the last round: timings, CSV exports, summary, sanity probe, query windows.
    fn finish(&self, stats: &IngestStats, ingest_and_rebalance_ms: u128, configs: usize) {
        let (run_dir, cfg, dyn_smart, label) =
            (&self.run_dir, self.cfg, &self.dyn_smart, &self.label);

        {
            let mut tf = OpenOptions::new()
                .create(true)
                .append(true)
                .open(run_dir.join("timings.txt"))
                .expect("open timings.txt");
            // the reading and the rounds are shared by the `configs` runs: it is the time of all of them
            writeln!(tf, "ingest_and_rebalance_ms={ingest_and_rebalance_ms}").ok();
            writeln!(tf, "rebalance_ms_total={}", self.total_rebalance_ms).ok();
            writeln!(tf, "configs_run_together={configs}").ok();
        }

        // 5) CSV exports (pnode level)
        export_csvs(run_dir, dyn_smart);

        // 6) ingest_summary.txt and params.txt
        {
            let mut f = BufWriter::new(
                File::create(run_dir.join("ingest_summary.txt"))
                    .expect("create ingest_summary.txt"),
            );
            writeln!(f, "lat_min = {}", stats.lat_min).ok();
            writeln!(f, "lat_max = {}", stats.lat_max).ok();
            writeln!(f, "lon_min = {}", stats.lon_min).ok();
            writeln!(f, "lon_max = {}", stats.lon_max).ok();
            writeln!(f, "ts_min  = {}", stats.ts_min).ok();
            writeln!(f, "ts_max  = {}", stats.ts_max).ok();
            writeln!(f, "rounds  = {}", self.round).ok();
            writeln!(f, "epochs  = {}", dyn_smart.epoch()).ok();
        }
        write_params_snapshot(run_dir, cfg, &self.legacy);

        // 7) routing sanity check
        sanity_probe(dyn_smart, &stats.sample_keys, label);

        // 8) query windows
        let executor = QueryExecutor::new(dyn_smart, run_dir.clone(), &self.legacy);
        for (qi, q) in cfg.experiment.queries.iter().enumerate() {
            let name = q
                .name
                .clone()
                .unwrap_or_else(|| format!("window_{:02}", qi));
            let plan: PlanResult = plan_window(&self.legacy, q);
            let t_q = Instant::now();

            if let Err(e) = executor.run_one_window(
                qi,
                &name,
                q,
                &plan.ranges_merged,
                plan.ranges_raw.len(),
                plan.t_start_s,
                plan.t_end_s,
            ) {
                eprintln!("[{label}] Query window {} failed: {}", name, e);
            }

            let mut tf = OpenOptions::new()
                .create(true)
                .append(true)
                .open(run_dir.join("timings.txt"))
                .expect("open timings.txt");
            writeln!(tf, "query[{}]_ms={}", name, t_q.elapsed().as_millis()).ok();
        }

        println!("[{label}] All queries finished. Results at {:?}", run_dir);
    }
}

/// Run every config of `cfgs` on the same segments. The parquet is read once (all the configs must
/// read the same one, see `check_cfg_consistency`), and each round goes to every `DynSmart`, in parallel.
/// With `memory_optimization` the whole dataset is loaded in memory first (see `ingest_fast_parquet`):
/// it needs one more copy of it for each config.
pub fn run_experiment(cfgs: &Vec<Config>, memory_optimization: bool) {
    let reference = check_cfg_consistency(cfgs);

    // SFC parameters, the same for all the configs
    let sfc_params = build_sfc_params(&legacy_config(reference));

    // one DynSmart per config
    let stamp = run_stamp();
    let total = cfgs.len();
    let mut runs: Vec<Run> = cfgs
        .par_iter()
        .enumerate()
        .map(|(index, cfg)| Run::new(index, total, cfg, &stamp, sfc_params.ring_m))
        .collect();
    println!(
        "{total} config(s) on {} threads",
        rayon::current_num_threads()
    );

    // Ingest the parquet by rounds: every DynSmart ingests, then rebalances
    let t_ingest = Instant::now();
    let mut fn_round = |segments: Vec<Segment>| {
        let mut copies: Vec<Vec<Segment>> = (1..runs.len())
            .into_par_iter()
            .map(|_| segments.clone())
            .collect();
        copies.push(segments);

        runs.par_iter_mut()
            .zip(copies)
            .for_each(|(run, segments)| run.on_round(segments));
    };

    let (fn_ingest, name): (IngestFn, &str) = if memory_optimization {
        (ingest_fast_parquet, "ingest_fast_parquet")
    } else {
        (ingest_parquet, "ingest_parquet")
    };
    println!("Ingest function used : {name}");

    let stats = fn_ingest(
        cfgs,
        &sfc_params,
        reference.placement.rebalance_window,
        &mut fn_round,
    );

    let ingest_and_rebalance_ms = t_ingest.elapsed().as_millis();
    println!(
        "Inserted {} records in {} rounds ({:.1}s for all the configs).",
        stats.count,
        runs.first().map_or(0, |run| run.round),
        ingest_and_rebalance_ms as f64 / 1000.0
    );

    // exports and queries: the runs do not share anything anymore
    runs.par_iter()
        .for_each(|run| run.finish(&stats, ingest_and_rebalance_ms, total));

    println!(
        "All the configs finished. Results at {:?}",
        runs.iter().map(|run| &run.run_dir).collect::<Vec<_>>()
    );
}

fn write_params_snapshot(run_dir: &Path, cfg: &Config, legacy: &sn::Config) {
    let params_path = run_dir.join("params.txt");
    let file = match File::create(&params_path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("create params.txt failed: {e}");
            return;
        }
    };
    let mut f = BufWriter::new(file);
    let sfc_params = build_sfc_params(legacy);

    _ = writeln!(f, "[Global Config]");
    _ = writeln!(f, "data.parquet_path={}", cfg.data.parquet_path);
    _ = writeln!(f, "data.max_ingest={:?}", cfg.data.max_ingest);
    _ = writeln!(f, "rows_per_round={}", batch_rows());

    _ = writeln!(f, "\n[SFC Config]");
    _ = writeln!(f, "algorithm={}", cfg.sfc.algorithm);
    _ = writeln!(f, "center_lat={}", cfg.sfc.center_lat);
    _ = writeln!(f, "time_bucket_s={:?}", cfg.sfc.time_bucket_s);
    _ = writeln!(f, "max_ranges={:?}", cfg.sfc.max_ranges);
    _ = writeln!(f, "max_depth={:?}", cfg.sfc.max_depth);
    _ = writeln!(f, "max_nodes={:?}", cfg.sfc.max_nodes);
    _ = writeln!(f, "tail_bits_guard={:?}", cfg.sfc.tail_bits_guard);

    _ = writeln!(f, "\n[Network Config]");
    _ = writeln!(f, "num_nodes={}", cfg.network.num_nodes);

    _ = writeln!(f, "\n[Placement Config]");
    _ = writeln!(f, "strategy={:?}", cfg.placement.strategy);
    _ = writeln!(f, "low_ratio={}", cfg.placement.low_ratio);
    _ = writeln!(f, "high_ratio={}", cfg.placement.high_ratio);

    _ = writeln!(
        f,
        "derived_bits: lx={} ly={} lt={} ring_m={}",
        sfc_params.bits.lx, sfc_params.bits.ly, sfc_params.bits.lt, sfc_params.ring_m
    );
    _ = writeln!(
        f,
        "global_lat=[{}, {}] global_lon=[{}, {}] global_time=[{}, {}]",
        sfc_params.glat.0,
        sfc_params.glat.1,
        sfc_params.glon.0,
        sfc_params.glon.1,
        sfc_params.gtime.0,
        sfc_params.gtime.1
    );

    _ = writeln!(f, "\n[Experiment Config]");
    _ = writeln!(f, "stop_tail_bits={}", cfg.experiment.stop_tail_bits);
    _ = writeln!(f, "print_first={:?}", cfg.experiment.print_first);
    _ = writeln!(f, "debug={:?}", cfg.experiment.debug);
    _ = writeln!(f, "prefix_bits={:?}", cfg.experiment.prefix_bits);

    _ = writeln!(f, "\n[Metrics]");
    _ = writeln!(f, "precise_hits={:?}", cfg.experiment.metrics.precise_hits);
    _ = writeln!(
        f,
        "save_with_nodes={:?}",
        cfg.experiment.metrics.save_with_nodes
    );

    _ = writeln!(f, "\n[Queries] total={}", cfg.experiment.queries.len());
    for (i, q) in cfg.experiment.queries.iter().enumerate() {
        _ = writeln!(
            f,
            "Q{:02}: name={:?}, lat=[{},{}], lon=[{},{}], time=[{},{}]",
            i, q.name, q.lat_min, q.lat_max, q.lon_min, q.lon_max, q.t_start, q.t_end
        );
    }
}

/// Same files and columns as the other placements (pnode level), plus the DynSmart ones:
/// `node_bounds.csv`, `migrations.csv`, `node_history.csv`.
fn export_csvs(run_dir: &Path, net: &DynSmart) {
    // node_distribution.csv
    let mut f = create_csv(run_dir, "node_distribution.csv");
    writeln!(f, "pnode_idx,node_id,total_count,min_key,max_key").ok();
    for (idx, id, total, mn, mx) in net.node_distribution_rows() {
        writeln!(f, "{},{},{},{},{}", idx, id, total, opt(mn), opt(mx)).ok();
    }

    // node_ranges.csv (responsibility = bound clamped to the ingested keys, like SmartDirect)
    let ranges = net.export_node_ranges();
    let mut f = create_csv(run_dir, "node_ranges.csv");
    writeln!(
        f,
        "pnode_idx,node_id,resp_start,resp_end,wrapped,stored_total,stored_min,stored_max"
    )
    .ok();
    for (i, id, rs, re, wrapped, total, mn, mx) in ranges.iter().copied() {
        writeln!(
            f,
            "{},{},{},{},{},{},{},{}",
            i,
            id,
            rs,
            re,
            wrapped,
            total,
            opt(mn),
            opt(mx)
        )
        .ok();
    }

    // node_bounds.csv: owned arc (tiles the ring [0, key_max]) and the same arc clamped to the
    // ingested keys; `wrapped` (lower > upper) means [lower, key_max] ∪ [0, upper]
    let mut f = create_csv(run_dir, "node_bounds.csv");
    writeln!(
        f,
        "pnode_idx,node_id,lower,upper,effective_lower,effective_upper,wrapped"
    )
    .ok();
    for (i, bound) in net.bounds().iter().enumerate() {
        let eff = net.effective_bound(i);
        writeln!(
            f,
            "{},{},{},{},{},{},{}",
            i,
            bound.upper,
            bound.lower,
            bound.upper,
            opt(eff.map(|b| b.lower)),
            opt(eff.map(|b| b.upper)),
            bound.is_wrapped()
        )
        .ok();
    }

    // migrations.csv: one line per moved cut and round (hop by hop); key_lower > key_upper when the
    // moved keys straddle key 0
    let mut f = create_csv(run_dir, "migrations.csv");
    writeln!(f, "round,from,to,cost,key_lower,key_upper").ok();
    for (round, migrations) in net.migration_log().iter().enumerate() {
        for m in migrations {
            writeln!(
                f,
                "{},{},{},{},{},{}",
                round, m.from, m.to, m.cost, m.bound.lower, m.bound.upper
            )
            .ok();
        }
    }
}
