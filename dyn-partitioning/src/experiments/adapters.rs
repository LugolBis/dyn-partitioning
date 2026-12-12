use smartnode::config as sn;

use crate::config::Config;

/// `smartnode`'s `build_sfc_params`, `plan_window` and `QueryExecutor` take `smartnode::config::Config`,
/// which has no strategy and a `csv_path`. Rebuild it from the wrapper's `Config` (the sub-structs are
/// not `Clone`). Delete this if those functions already accept the wrapper's config.
pub(super) fn legacy_config(cfg: &Config) -> sn::Config {
    sn::Config {
        dataset: sn::DatasetConfig {
            lat_range: cfg.dataset.lat_range,
            lon_range: cfg.dataset.lon_range,
            time_range: cfg.dataset.time_range,
        },
        sfc: sn::SfcConfig {
            algorithm: cfg.sfc.algorithm.clone(),
            center_lat: cfg.sfc.center_lat,
            time_bucket_s: cfg.sfc.time_bucket_s,
            max_ranges: cfg.sfc.max_ranges,
            max_depth: cfg.sfc.max_depth,
            max_nodes: cfg.sfc.max_nodes,
            tail_bits_guard: cfg.sfc.tail_bits_guard,
        },
        data: sn::DataConfig {
            csv_path: cfg.data.parquet_path.clone(),
            max_ingest: cfg.data.max_ingest,
        },
        output: sn::OutputConfig {
            result_dir: cfg.output.result_dir.clone(),
        },
        network: sn::NetworkConfig {
            num_nodes: cfg.network.num_nodes,
        },
        experiment: sn::ExperimentConfig {
            print_first: cfg.experiment.print_first,
            stop_tail_bits: cfg.experiment.stop_tail_bits,
            debug: cfg.experiment.debug,
            metrics: sn::MetricsConfig {
                compute_node_cover: cfg.experiment.metrics.compute_node_cover,
                save_with_nodes: cfg.experiment.metrics.save_with_nodes,
                precise_hits: cfg.experiment.metrics.precise_hits,
            },
            queries: cfg.experiment.queries.clone(),
            prefix_bits: cfg.experiment.prefix_bits,
        },
        placement: sn::PlacementConfig {
            mode: "dynsmart".to_string(),
            vnodes_per_node: None,
            vnode_bits: None,
            smart: Some(sn::SmartConfig {
                low_ratio: Some(cfg.placement.low_ratio),
                high_ratio: Some(cfg.placement.high_ratio),
                hot_prefix_top_k: None,
                split_factor_bits: None,
                rebalance_cooldown_s: None,
                co_placement_jaccard: None,
            }),
        },
    }
}
