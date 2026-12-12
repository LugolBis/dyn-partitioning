use std::collections::HashMap;
use std::fs::File;

use arrow::array::{Array, ArrayRef, AsArray, RecordBatch};
use arrow::compute::cast;
use arrow::datatypes::{DataType, Float64Type, Int64Type, Schema, TimeUnit};
use chrono::{DateTime, Utc};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;

use smartnode::node::Segment;
use smartnode::sfc::{SfcParams, encode_point};

use crate::config::Config;
use crate::experiments::helpers::{parse_time, stable_u64_from_str};

pub(super) struct IngestStats {
    pub(super) count: usize,
    pub(super) lat_min: f64,
    pub(super) lat_max: f64,
    pub(super) lon_min: f64,
    pub(super) lon_max: f64,
    pub(super) ts_min: u64,
    pub(super) ts_max: u64,
    pub(super) sample_keys: Vec<u64>,
}

impl IngestStats {
    pub(super) fn new() -> Self {
        Self {
            count: 0,
            lat_min: f64::INFINITY,
            lat_max: f64::NEG_INFINITY,
            lon_min: f64::INFINITY,
            lon_max: f64::NEG_INFINITY,
            ts_min: u64::MAX,
            ts_max: 0,
            sample_keys: Vec::new(),
        }
    }
}

/// Column indices in the parquet schema (same names as the CSV had).
pub(super) struct Cols {
    pub(super) user: Option<usize>,
    pub(super) traj: Option<usize>,
    pub(super) lat: usize,
    pub(super) lon: usize,
    pub(super) datetime: usize,
}

impl Cols {
    pub(super) fn resolve(schema: &Schema) -> Self {
        let fn_find = |names: &[&str]| {
            schema
                .fields()
                .iter()
                .position(|field| names.contains(&field.name().to_lowercase().as_str()))
        };
        Self {
            user: fn_find(&["userid", "user", "uid", "user_id"]),
            traj: fn_find(&["trajid", "traj_id", "trajectory_id", "tid"]),
            lat: fn_find(&["lat", "latitude"]).expect("lat column"),
            lon: fn_find(&["lon", "lng", "longitude"]).expect("lon column"),
            datetime: fn_find(&["ts", "datetime", "time"]).expect("datetime column"),
        }
    }
}

/// Read the parquet and hand the segments to `on_round` every `batch_rows` rows (one round each).
/// Columns of any numeric / string / timestamp type are accepted (arrow casts); a timestamp column is
/// read as UTC. `data.max_ingest`: 0 or `None` means no limit.
pub(super) fn ingest_parquet(
    cfg: &Config,
    sfc_params: &SfcParams,
    batch_rows: usize,
    on_round: &mut dyn FnMut(Vec<Segment>),
) -> IngestStats {
    let path = &cfg.data.parquet_path;
    println!("Loading parquet: {path} (one round every {batch_rows} rows)");

    let file = File::open(path).unwrap_or_else(|e| panic!("open parquet {path}: {e}"));
    let reader = ParquetRecordBatchReaderBuilder::try_new(file)
        .expect("read parquet metadata")
        .with_batch_size(64 * 1024)
        .build()
        .expect("build parquet reader");

    let limit = match cfg.data.max_ingest {
        Some(n) if n > 0 => n,
        _ => usize::MAX,
    };
    let mut stats = IngestStats::new();
    let mut seg_counter: HashMap<String, u32> = HashMap::new();
    let mut cols: Option<Cols> = None;
    let mut round: Vec<Segment> = Vec::with_capacity(batch_rows.min(limit));

    'batches: for batch in reader {
        let batch = match batch {
            Ok(batch) => batch,
            Err(e) => {
                eprintln!("[warn] skip a parquet batch: {e}");
                continue;
            }
        };
        let cols = cols.get_or_insert_with(|| Cols::resolve(&batch.schema()));
        if !read_batch(
            &batch,
            cols,
            sfc_params,
            &mut seg_counter,
            &mut stats,
            limit,
            batch_rows,
            &mut round,
            on_round,
        ) {
            break 'batches;
        }
    }
    if !round.is_empty() {
        on_round(round);
    }

    if stats.sample_keys.is_empty() && stats.count > 0 {
        let (lat, lon) = (
            (stats.lat_min + stats.lat_max) * 0.5,
            (stats.lon_min + stats.lon_max) * 0.5,
        );
        stats
            .sample_keys
            .push(encode_point(sfc_params, lat, lon, stats.ts_min));
    }
    stats
}

/// Convert one arrow batch into segments. Returns false once `limit` rows are ingested.
#[allow(clippy::too_many_arguments)]
pub(super) fn read_batch(
    batch: &RecordBatch,
    cols: &Cols,
    sfc_params: &SfcParams,
    seg_counter: &mut HashMap<String, u32>,
    stats: &mut IngestStats,
    limit: usize,
    batch_rows: usize,
    round: &mut Vec<Segment>,
    on_round: &mut dyn FnMut(Vec<Segment>),
) -> bool {
    let lat_ref = cast(batch.column(cols.lat), &DataType::Float64).expect("lat -> f64");
    let lon_ref = cast(batch.column(cols.lon), &DataType::Float64).expect("lon -> f64");
    let (lat_col, lon_col) = (
        lat_ref.as_primitive::<Float64Type>(),
        lon_ref.as_primitive::<Float64Type>(),
    );

    let text = |index: Option<usize>| -> Option<ArrayRef> {
        index.map(|i| cast(batch.column(i), &DataType::Utf8).expect("column -> utf8"))
    };
    let user_ref = text(cols.user);
    let traj_ref = text(cols.traj);
    let user_col = user_ref.as_ref().map(|a| a.as_string::<i32>());
    let traj_col = traj_ref.as_ref().map(|a| a.as_string::<i32>());

    // datetime: a timestamp is read as epoch seconds (UTC), anything else as text (`parse_time`)
    let dt_source = batch.column(cols.datetime);
    let (dt_ref, per_second): (ArrayRef, Option<i64>) = match dt_source.data_type() {
        DataType::Timestamp(unit, _) => {
            let per_second = match unit {
                TimeUnit::Second => 1,
                TimeUnit::Millisecond => 1_000,
                TimeUnit::Microsecond => 1_000_000,
                TimeUnit::Nanosecond => 1_000_000_000,
            };
            (
                cast(dt_source, &DataType::Int64).expect("timestamp -> i64"),
                Some(per_second),
            )
        }
        _ => (
            cast(dt_source, &DataType::Utf8).expect("datetime -> utf8"),
            None,
        ),
    };

    for i in 0..batch.num_rows() {
        if stats.count >= limit {
            return false;
        }
        if lat_col.is_null(i) || lon_col.is_null(i) {
            continue;
        }
        let (lat, lon) = (lat_col.value(i), lon_col.value(i));
        if !lat.is_finite() || !lon.is_finite() {
            continue;
        }

        let (ts, dt_str): (u64, String) = match per_second {
            Some(per_second) if !dt_ref.is_null(i) => {
                let secs = dt_ref
                    .as_primitive::<Int64Type>()
                    .value(i)
                    .div_euclid(per_second);
                let text = DateTime::<Utc>::from_timestamp(secs, 0)
                    .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
                    .unwrap_or_else(|| secs.to_string());
                (secs.max(0) as u64, text)
            }
            Some(_) => (0, String::new()),
            None => {
                let text = dt_ref.as_string::<i32>();
                let s = if text.is_null(i) {
                    ""
                } else {
                    text.value(i).trim()
                };
                (parse_time(s), s.to_string())
            }
        };

        let pick = |col: &Option<&arrow::array::StringArray>| -> String {
            col.filter(|a| !a.is_null(i))
                .map_or(String::new(), |a| a.value(i).trim().to_string())
        };
        let user_str = pick(&user_col);
        let traj_str = pick(&traj_col);

        let traj_id: u64 = if traj_str.is_empty() {
            stable_u64_from_str(&format!("{}_{}", user_str, dt_str))
        } else {
            stable_u64_from_str(&traj_str)
        };
        let counter = seg_counter.entry(traj_str.clone()).or_insert(0);
        let segment_id: u32 = *counter;
        *counter = counter.saturating_add(1);

        let key = encode_point(sfc_params, lat, lon, ts);
        let payload = format!("{},{},{},{},{}", user_str, traj_str, lat, lon, dt_str);
        round.push(Segment {
            user: user_str,
            traj_id,
            segment_id,
            sfc_key: key,
            payload,
            lat,
            lon,
            ts,
        });

        stats.count += 1;
        if stats.count % 50_000 == 0 {
            stats.sample_keys.push(key);
        }
        if stats.count % 400_000 == 0 {
            println!("Read {} rows...", stats.count);
        }
        stats.lat_min = stats.lat_min.min(lat);
        stats.lat_max = stats.lat_max.max(lat);
        stats.lon_min = stats.lon_min.min(lon);
        stats.lon_max = stats.lon_max.max(lon);
        stats.ts_min = stats.ts_min.min(ts);
        stats.ts_max = stats.ts_max.max(ts);

        if round.len() >= batch_rows {
            on_round(std::mem::replace(round, Vec::with_capacity(batch_rows)));
        }
    }
    true
}
