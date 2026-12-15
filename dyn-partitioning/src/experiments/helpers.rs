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

use smartnode::placement::Placement;

use crate::config::Config;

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
