use std::{
    fs::{File, create_dir_all},
    io::BufWriter,
    path::{Path, PathBuf},
};

use arrow::array::{
    Scalar, TimestampMicrosecondArray, TimestampMillisecondArray, TimestampNanosecondArray,
    TimestampSecondArray,
};
use arrow::error::ArrowError;
use arrow::{array::Datum, datatypes::TimeUnit};
use chrono::{DateTime, Local, Utc};
use rand::seq::SliceRandom;
use std::sync::Arc;

use smartnode::{placement::Placement, sfc::build_sfc_params};

use crate::{config::Config, experiments::adapters::legacy_config};

const DEFAULT_BATCH_ROWS: usize = 1_000_000;

/// Rows per round : env var `DYN_PARTITIONING_BATCH_ROWS` or fallback to `DEFAULT_BATCH_ROWS`.
pub(super) fn batch_rows() -> usize {
    std::env::var("DYN_PARTITIONING_BATCH_ROWS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_BATCH_ROWS)
}

#[inline]
pub(super) fn opt(value: Option<u64>) -> String {
    value.map(|v| v.to_string()).unwrap_or_default()
}

pub(super) fn std_dev(loads: &[u64]) -> f64 {
    if loads.is_empty() {
        return 0.0;
    }
    let mean = loads.iter().sum::<u64>() as f64 / loads.len() as f64;
    (loads
        .iter()
        .map(|&l| (l as f64 - mean).powi(2))
        .sum::<f64>()
        / loads.len() as f64)
        .sqrt()
}

pub(super) fn create_csv(run_dir: &Path, name: &str) -> BufWriter<File> {
    BufWriter::new(
        File::create(run_dir.join(name)).unwrap_or_else(|e| panic!("create {name}: {e}")),
    )
}

/// Name shared by the output directories of one experiment: `run_<date>_<time>`.
pub(super) fn run_stamp() -> String {
    Local::now().format("run_%Y%m%d_%H%M%S").to_string()
}

/// Return a safe file name as `<index>_<strategy>_<algorithm>`.
pub(super) fn run_label(index: usize, cfg: &Config) -> String {
    let raw = format!(
        "{index:02}_{:?}_{}",
        cfg.placement.strategy, cfg.sfc.algorithm
    );
    let mut label = String::with_capacity(raw.len());
    for c in raw.chars() {
        let c = if c.is_ascii_alphanumeric() || c == '.' {
            c
        } else {
            '_'
        };
        if c != '_' || !label.ends_with('_') {
            label.push(c);
        }
    }
    label.trim_end_matches('_').to_string()
}

/// Make `<result_dir>/<stamp>`, or `<result_dir>/<stamp>_<label>` when several configs run together (they
/// start in the same second and must not share a directory).
pub(super) fn make_run_dir(cfg: &Config, stamp: &str, label: Option<&str>) -> PathBuf {
    let name = match label {
        Some(label) => format!("{stamp}_{label}"),
        None => stamp.to_string(),
    };
    let dir = PathBuf::from(&cfg.output.result_dir).join(name);
    create_dir_all(&dir).expect("create result dir");
    dir
}

#[inline]
pub(super) fn get_parquets_from(directory_path: PathBuf) -> Vec<PathBuf> {
    directory_path
        .read_dir()
        .expect(&format!("Error : cfg.data.parquet_path isn't a directory."))
        .filter_map(|entry_res| {
            if let Ok(entry) = entry_res {
                if entry
                    .file_name()
                    .to_str()
                    .unwrap_or("")
                    .ends_with(".parquet")
                    && entry.file_type().map(|ftype| ftype.is_file()).is_ok()
                {
                    Some(entry.path())
                } else {
                    None
                }
            } else {
                None
            }
        })
        .collect::<Vec<PathBuf>>()
}

/// The configs of one experiment share the same segments (one read of the parquet, one set of rounds)
/// and every `DynSmart` consumes them: all that decides the segments (`dataset`, the SFC parameters
/// they give, `data`) and the rounds (`placement.rebalance_window`) must be the same. The rest (nodes,
/// strategy, ratios, queries, output) is free. Returns the first config, the reference.
///
/// The SFC parameters are compared once derived (`build_sfc_params`), not as written: an algorithm that
/// `smartnode` does not know (e.g. "z2") falls back to Z3 and gives the same keys as "z3".
///
/// # Panics
/// If `cfgs` is empty or if a config reads something else than the first one.
pub(super) fn check_cfg_consistency(cfgs: &[Config]) -> &Config {
    let reference = cfgs.first().expect("Error : no config to run");
    let fn_signature = |cfg: &Config| {
        format!(
            "dataset={:?} sfc_params={:?} data={:?} rebalance_window={}",
            cfg.dataset,
            build_sfc_params(&legacy_config(cfg)),
            cfg.data,
            cfg.placement.rebalance_window
        )
    };

    let signature_expected = fn_signature(reference);
    for (index, cfg) in cfgs.iter().enumerate().skip(1) {
        let signature_found = fn_signature(cfg);
        assert!(
            signature_found == signature_expected,
            "Error : the config #{index} does not read the same segments as the config #0, \
             all the configs of one run must share `dataset`, the SFC parameters, `data` and \
             `placement.rebalance_window`.\n  #0 : {signature_expected}\n  #{index} : {signature_found}"
        );
    }
    reference
}

#[inline]
pub(super) fn stable_u64_from_str(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in s.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub(super) fn parse_time(s: &str) -> u64 {
    // 1) plain seconds
    if let Ok(v) = s.trim().parse::<i64>() {
        return v.max(0) as u64;
    }
    // 2) RFC3339
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return dt.with_timezone(&Utc).timestamp().max(0) as u64;
    }
    // 3) common formats without a zone (parsed as UTC)
    use chrono::NaiveDateTime;
    const FMTS: [&str; 4] = [
        "%Y-%m-%d %H:%M:%S",
        "%Y/%m/%d %H:%M:%S",
        "%Y-%m-%d",
        "%Y/%m/%d",
    ];
    for fmt in FMTS {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(s, fmt) {
            return DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc).timestamp() as u64;
        }
    }
    0
}

/// Convert the `seconds` (epoch UTC) to a Datum based with the same unit as `unit`.
pub(super) fn u64_to_ts_datum(
    seconds: u64,
    unit: TimeUnit,
    tz: Option<Arc<str>>,
) -> Result<Box<dyn Datum>, ArrowError> {
    let factor: i64 = match unit {
        TimeUnit::Second => 1,
        TimeUnit::Millisecond => 1_000,
        TimeUnit::Microsecond => 1_000_000,
        TimeUnit::Nanosecond => 1_000_000_000,
    };

    let v = i64::try_from(seconds)
        .ok()
        .and_then(|s| s.checked_mul(factor))
        .ok_or_else(|| {
            ArrowError::InvalidArgumentError(format!(
                "timestamp {seconds}s does not fit in i64 with unit {unit:?}"
            ))
        })?;

    Ok(match unit {
        TimeUnit::Second => Box::new(Scalar::new(
            TimestampSecondArray::from_value(v, 1).with_timezone_opt(tz),
        )),
        TimeUnit::Millisecond => Box::new(Scalar::new(
            TimestampMillisecondArray::from_value(v, 1).with_timezone_opt(tz),
        )),
        TimeUnit::Microsecond => Box::new(Scalar::new(
            TimestampMicrosecondArray::from_value(v, 1).with_timezone_opt(tz),
        )),
        TimeUnit::Nanosecond => Box::new(Scalar::new(
            TimestampNanosecondArray::from_value(v, 1).with_timezone_opt(tz),
        )),
    })
}

pub(super) fn sanity_probe(net: &dyn Placement, sample_keys: &[u64], label: &str) {
    let mut rng = rand::rng();
    let mut samples = sample_keys.to_vec();
    samples.shuffle(&mut rng);
    samples.truncate(5);

    let mut report = format!(
        "[{label}] Sanity check with {} sampled keys...",
        samples.len()
    );
    let mut ok = 0usize;
    for &key in samples.iter() {
        let (hits, hops) = net.query_range(0, (key, key));
        report.push_str(&format!(
            "\n[{label}]   probe key {} -> hits={}, hops={}",
            key,
            hits.len(),
            hops
        ));
        if !hits.is_empty() {
            ok += 1;
        }
    }
    println!(
        "{report}\n[{label}] Sanity result: {}/{} keys retrievable.",
        ok,
        samples.len().max(1)
    );
}
