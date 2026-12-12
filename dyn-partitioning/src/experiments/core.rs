//! Experiment runner for `DynSmart` (SmartNode with batched ingestion and dynamic rebalancing).
//!
//! Flow: parquet -> rounds of `P2PSTA_BATCH_ROWS` rows -> for each round `ingest` then `rebalance`
//! (strategy and ratios from `placement`) -> CSV exports -> sanity probe -> query windows.

use super::{
    helpers::{batch_rows, create_csv, make_run_dir, opt, sanity_probe, std_dev},
    reader::ingest_parquet,
};

use crate::{
    config::Config,
    experiments::adapters::legacy_config,
    smart_wrapper::{
        core::DynSmart,
        models::{MigrationParams, SmartStrategy},
    },
};

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::Path;
use std::time::Instant;

use smartnode::config as sn;
use smartnode::node::Segment;
use smartnode::placement::Placement;
use smartnode::planner::{PlanResult, plan_window};
use smartnode::query::QueryExecutor;
use smartnode::sfc::build_sfc_params;

pub fn run_experiment(cfg: &Config) {
    if matches!(
        cfg.placement.strategy,
        SmartStrategy::SuccessorPredecessor(_, _)
    ) {
        eprintln!("placement.strategy=SuccessorPredecessor: its migration is not implemented yet");
        return;
    }

    // 1) output directory
    let run_dir = make_run_dir(cfg);
    println!("Output dir = {}", run_dir.display());

    // 2) SFC parameters. `smartnode` (sfc / planner / query) still takes its own `Config`.
    let legacy = legacy_config(cfg);
    let sfc_params = build_sfc_params(&legacy);

    // 3) DynSmart: the strategy comes from `placement.strategy`
    let num_nodes = cfg.network.num_nodes.max(1);
    let tail_bits = cfg.experiment.stop_tail_bits;
    let mut dyn_smart = DynSmart::new(
        num_nodes,
        sfc_params.ring_m,
        tail_bits,
        cfg.placement.strategy,
    );
    let params = MigrationParams {
        low_ratio: cfg.placement.low_ratio,
        high_ratio: cfg.placement.high_ratio,
        min_streak: 0,
    };
    println!(
        "DynSmart: strategy={:?} low_ratio={:.3} high_ratio={:.3}",
        cfg.placement.strategy, params.low_ratio, params.high_ratio
    );

    // 4) ingest the parquet by rounds: ingest, then rebalance
    let mut rounds_csv =
        BufWriter::new(File::create(run_dir.join("rounds.csv")).expect("create rounds.csv"));
    writeln!(
        rounds_csv,
        "round,rows,total_objects,ingest_ms,rebalance_ms,triggered,migrations,cuts_moved,\
         objects_moved,objects_relocated,unresolved,max_load_before,max_load_after,std_before,std_after"
    )
    .ok();

    let t_ingest = Instant::now();
    let (mut round, mut total_rebalance_ms) = (0usize, 0u128);
    let mut fn_round = |segments: Vec<Segment>| {
        let rows = segments.len();

        let t = Instant::now();
        dyn_smart.ingest(params.high_ratio, segments);
        let ingest_ms = t.elapsed().as_millis();

        let t = Instant::now();
        let report = dyn_smart.rebalance(params);
        let rebalance_ms = t.elapsed().as_millis();
        total_rebalance_ms += rebalance_ms;

        let total: u64 = report.loads_after.iter().sum();
        let max_before = report.loads_before.iter().max().copied().unwrap_or(0);
        let max_after = report.loads_after.iter().max().copied().unwrap_or(0);
        let (std_before, std_after) = (std_dev(&report.loads_before), std_dev(&report.loads_after));
        writeln!(
            rounds_csv,
            "{round},{rows},{total},{ingest_ms},{rebalance_ms},{},{},{},{},{},{},{max_before},{max_after},{std_before:.2},{std_after:.2}",
            report.triggered,
            report.migrations,
            report.cuts_moved,
            report.objects_moved,
            report.objects_relocated,
            report.unresolved.len(),
        )
        .ok();
        rounds_csv.flush().ok();
        println!(
            "[round {round}] +{rows} rows (total {total}) | rebalance: triggered={} cuts={} moved={} relocated={} | \
             max load {max_before} -> {max_after} | unresolved={}",
            report.triggered,
            report.cuts_moved,
            report.objects_moved,
            report.objects_relocated,
            report.unresolved.len()
        );
        round += 1;
    };
    let stats = ingest_parquet(
        cfg,
        &sfc_params,
        cfg.placement.rebalance_window,
        &mut fn_round,
    );
    println!("Inserted {} records in {} rounds.", stats.count, round);

    {
        let mut tf = OpenOptions::new()
            .create(true)
            .append(true)
            .open(run_dir.join("timings.txt"))
            .expect("open timings.txt");
        writeln!(
            tf,
            "ingest_and_rebalance_ms={}",
            t_ingest.elapsed().as_millis()
        )
        .ok();
        writeln!(tf, "rebalance_ms_total={total_rebalance_ms}").ok();
    }

    // 5) CSV exports (pnode level)
    export_csvs(&run_dir, &dyn_smart);

    // 6) ingest_summary.txt and params.txt
    {
        let mut f = BufWriter::new(
            File::create(run_dir.join("ingest_summary.txt")).expect("create ingest_summary.txt"),
        );
        writeln!(f, "lat_min = {}", stats.lat_min).ok();
        writeln!(f, "lat_max = {}", stats.lat_max).ok();
        writeln!(f, "lon_min = {}", stats.lon_min).ok();
        writeln!(f, "lon_max = {}", stats.lon_max).ok();
        writeln!(f, "ts_min  = {}", stats.ts_min).ok();
        writeln!(f, "ts_max  = {}", stats.ts_max).ok();
        writeln!(f, "rounds  = {round}").ok();
        writeln!(f, "epochs  = {}", dyn_smart.epoch()).ok();
    }
    write_params_snapshot(&run_dir, cfg, &legacy);

    // 7) routing sanity check
    sanity_probe(&dyn_smart, &stats.sample_keys);

    // 8) query windows
    {
        let executor = QueryExecutor::new(&dyn_smart, run_dir.clone(), &legacy);
        for (qi, q) in cfg.experiment.queries.iter().enumerate() {
            let name = q
                .name
                .clone()
                .unwrap_or_else(|| format!("window_{:02}", qi));
            let plan: PlanResult = plan_window(&legacy, q);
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
                eprintln!("Query window {} failed: {}", name, e);
            }

            let mut tf = OpenOptions::new()
                .create(true)
                .append(true)
                .open(run_dir.join("timings.txt"))
                .expect("open timings.txt");
            writeln!(tf, "query[{}]_ms={}", name, t_q.elapsed().as_millis()).ok();
        }
    }

    println!("All queries finished. Results at {:?}", run_dir);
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

    // node_dump.csv
    let mut ndump = create_csv(run_dir, "node_dump.csv");
    writeln!(ndump, "pnode_idx,node_id,key,user,traj_id,lat,lon,datetime").ok();
    for (i, id, ..) in ranges.iter().copied() {
        for seg in net.export_node_data(i) {
            let mut it = seg.payload.split(',');
            let user = it.next().unwrap_or("");
            let datetime = it
                .nth(3)
                .map(|s| s.to_string())
                .unwrap_or_else(|| seg.ts.to_string());
            writeln!(
                ndump,
                "{},{},{},{},{},{},{},{}",
                i, id, seg.sfc_key, user, seg.traj_id, seg.lat, seg.lon, datetime
            )
            .ok();
        }
    }

    // node_bounds.csv: owned bound (tiles [0, key_max]) and the same bound clamped to the ingested keys
    let mut f = create_csv(run_dir, "node_bounds.csv");
    writeln!(
        f,
        "pnode_idx,node_id,lower,upper,effective_lower,effective_upper"
    )
    .ok();
    for (i, bound) in net.bounds().iter().enumerate() {
        let eff = net.effective_bound(i);
        writeln!(
            f,
            "{},{},{},{},{},{}",
            i,
            bound.upper,
            bound.lower,
            bound.upper,
            opt(eff.map(|b| b.lower)),
            opt(eff.map(|b| b.upper))
        )
        .ok();
    }

    // migrations.csv: one line per moved cut and round (hop by hop)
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

    // node_history.csv: per round and node
    let mut f = create_csv(run_dir, "node_history.csv");
    writeln!(f, "round,pnode_idx,objects_count,l_imb,breach_streak").ok();
    for (idx, meta) in net.node_history().iter().enumerate() {
        for round in 0..meta.objects_count.len() {
            let streak = meta.breach_streak[round]
                .map(|s| s.to_string())
                .unwrap_or_default();
            writeln!(
                f,
                "{},{},{},{:.3},{}",
                round, idx, meta.objects_count[round], meta.l_imb[round], streak
            )
            .ok();
        }
    }
}
