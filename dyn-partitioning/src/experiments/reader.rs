use std::collections::HashMap;
use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use arrow::array::{Array, ArrayRef, AsArray, Datum, RecordBatch};
use arrow::compute::cast;
use arrow::compute::kernels::cmp::{gt, lt_eq};
use arrow::datatypes::{DataType, Float64Type, Int64Type, Schema, TimeUnit};
use chrono::{DateTime, Utc};
use parquet::arrow::ProjectionMask;
use parquet::arrow::arrow_reader::{
    ArrowPredicate, ArrowPredicateFn, ParquetRecordBatchReader, ParquetRecordBatchReaderBuilder,
    RowFilter,
};
use rayon::prelude::*;

use smartnode::node::Segment;
use smartnode::sfc::{SfcParams, encode_point};

use crate::config::Config;
use crate::experiments::helpers::{
    check_cfg_consistency, get_parquets_from, parse_time, stable_u64_from_str, u64_to_ts_datum,
};

const COLUMN_TS_NAME: &str = "ts";

/// Segments are logged every `SAMPLE_EVERY` rows (keys for `sanity_probe`).
const SAMPLE_EVERY: usize = 50_000;

/// The ingestion progress is printed every `PROGRESS_EVERY` rows.
const PROGRESS_EVERY: usize = 400_000;

struct Ctx<'a> {
    sfc_params: &'a SfcParams,
    seg_counter: &'a mut HashMap<u64, u32>,
    stats: &'a mut IngestStats,
    round: &'a mut Vec<Segment>,
}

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

/// Column indices in the parquet schema (same names as the CSV had).
pub(super) struct Cols {
    pub(super) user: Option<usize>,
    pub(super) traj: Option<usize>,
    pub(super) lat: usize,
    pub(super) lon: usize,
    pub(super) datetime: usize,
}

/// Segments of a file (their `segment_id` is not set yet), each with the key of its trajectory counter.
struct FileChunk {
    segments: Vec<Segment>,
    traj_keys: Vec<u64>,
}

impl IngestStats {
    /// Account one more row, in reading order.
    fn record(&mut self, segment: &Segment) {
        self.count += 1;
        if self.count % SAMPLE_EVERY == 0 {
            self.sample_keys.push(segment.sfc_key);
        }
        self.lat_min = self.lat_min.min(segment.lat);
        self.lat_max = self.lat_max.max(segment.lat);
        self.lon_min = self.lon_min.min(segment.lon);
        self.lon_max = self.lon_max.max(segment.lon);
        self.ts_min = self.ts_min.min(segment.ts);
        self.ts_max = self.ts_max.max(segment.ts);
    }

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

/// Read the parquet and hand the segments to `fn_round` every `rebalance_window` seconds (one round
/// each), the files being read again for each round. Slow but light on memory, see
/// `ingest_fast_parquet`. The first config tells what to read (`check_cfg_consistency`).
/// Columns of any numeric / string / timestamp type are accepted (arrow casts); a timestamp column is
/// read as UTC. `data.max_ingest`: 0 or `None` means no limit.
pub(super) fn ingest_parquet(
    cfgs: &Vec<Config>,
    sfc_params: &SfcParams,
    rebalance_window: u64,
    fn_round: &mut dyn FnMut(Vec<Segment>),
) -> IngestStats {
    let cfg = check_cfg_consistency(cfgs);
    let path_dir = PathBuf::from(&cfg.data.parquet_path);
    println!(
        "Loading parquet: {} (one round for each {rebalance_window})",
        path_dir.display()
    );

    let parquet_paths = get_parquets_from(path_dir);

    let mut stats = IngestStats::new();
    let mut seg_counter: HashMap<u64, u32> = HashMap::new();

    let (ts_min, ts_max) = cfg
        .dataset
        .time_range
        .ok_or(())
        .expect("Error: cfg.dataset.time_range is required");

    let mut ts_start = ts_min - 1;
    while ts_start < ts_max {
        let mut round: Vec<Segment> = Vec::new();
        let mut context = Ctx {
            sfc_params: &sfc_params,
            seg_counter: &mut seg_counter,
            stats: &mut stats,
            round: &mut round,
        };

        let ts_window = (ts_start + rebalance_window).min(ts_max);

        process_window(
            &parquet_paths,
            ts_start,
            ts_window,
            COLUMN_TS_NAME,
            &mut context,
        );

        // We ingest the segments
        fn_round(round);

        ts_start = ts_window;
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

/// Faster ingestion who load the entire dataset in memory, sort segments by `ts` and execute the window against it.\
/// The files are decoded in parallel (one task per file, the ids of the segments are given afterwards,
/// in the order of the files, so the result does not depend on the number of threads).\
/// /!\ Use it only if you have enough RAM.
///
/// The first config tells what to read (`check_cfg_consistency`). Every round is handed over by value: a
/// caller that feeds several `DynSmart` clones it for all of them but one.
pub(super) fn ingest_fast_parquet(
    cfgs: &Vec<Config>,
    sfc_params: &SfcParams,
    rebalance_window: u64,
    fn_round: &mut dyn FnMut(Vec<Segment>),
) -> IngestStats {
    let cfg = check_cfg_consistency(cfgs);
    let path_dir = PathBuf::from(&cfg.data.parquet_path);
    println!(
        "Loading parquet: {} (one round for each {rebalance_window}, {} threads)",
        path_dir.display(),
        rayon::current_num_threads()
    );

    let (ts_min, ts_max) = cfg
        .dataset
        .time_range
        .ok_or(())
        .expect("Error: cfg.dataset.time_range is required");

    let t_read = std::time::Instant::now();
    let parquet_paths = get_parquets_from(path_dir);
    let read_rows = AtomicUsize::new(0);
    let chunks: Vec<FileChunk> = parquet_paths
        .par_iter()
        .map(|path| decode_file(path, sfc_params, &read_rows))
        .collect();

    // the counters give the id of a segment inside its trajectory: they follow the order of the files
    let mut stats = IngestStats::new();
    let mut seg_counter: HashMap<u64, u32> = HashMap::new();
    let mut buffer: Vec<Segment> =
        Vec::with_capacity(chunks.iter().map(|c| c.segments.len()).sum());

    for chunk in chunks {
        for (mut segment, traj_key) in chunk.segments.into_iter().zip(chunk.traj_keys) {
            let counter = seg_counter.entry(traj_key).or_insert(0);
            segment.segment_id = *counter;
            *counter = counter.saturating_add(1);
            stats.record(&segment);
            buffer.push(segment);
        }
    }
    drop(seg_counter);
    println!(
        "Read {} rows in {:.1}s, sorting by ts...",
        stats.count,
        t_read.elapsed().as_secs_f64()
    );

    // total order, so that the rounds do not depend on how the sort splits the work
    buffer.par_sort_unstable_by_key(|seg| (seg.ts, seg.traj_id, seg.segment_id));

    // Compute the index of the end of each round based on TS and window
    let mut round_ends: Vec<usize> = Vec::new();
    let mut ts_start = ts_min - 1;
    while ts_start < ts_max {
        let ts_window = (ts_start + rebalance_window).min(ts_max);
        round_ends.push(buffer.partition_point(|seg| seg.ts <= ts_window));
        ts_start = ts_window;
    }

    buffer.truncate(round_ends.last().copied().unwrap_or(0));
    buffer.shrink_to_fit();
    let mut rounds: Vec<Vec<Segment>> = Vec::with_capacity(round_ends.len());
    for index in (0..round_ends.len()).rev() {
        let start = if index == 0 { 0 } else { round_ends[index - 1] };
        rounds.push(buffer.split_off(start));
        buffer.shrink_to_fit();
    }
    drop(buffer);

    for round in rounds.into_iter().rev() {
        fn_round(round);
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

/// Decode a whole parquet file, `read_rows` is the shared progress counter.
fn decode_file(path: &PathBuf, sfc_params: &SfcParams, read_rows: &AtomicUsize) -> FileChunk {
    let file = File::open(path)
        .unwrap_or_else(|err| panic!("Error : open parquet '{}': {err}", path.display()));

    let reader = ParquetRecordBatchReaderBuilder::try_new(file)
        .unwrap_or_else(|err| {
            panic!(
                "Error : Failed to instantiate the reader builder for '{}': {err}",
                path.display()
            )
        })
        .build()
        .unwrap_or_else(|err| {
            panic!(
                "Error : Failed to build the reader of the parquet file '{}': {err}",
                path.display()
            )
        });

    let mut chunk = FileChunk {
        segments: Vec::new(),
        traj_keys: Vec::new(),
    };

    for batch_res in reader {
        match batch_res {
            Ok(batch) => {
                let cols = Cols::resolve(&batch.schema());
                let before = chunk.segments.len();
                convert_batch(&batch, &cols, sfc_params, |segment, traj_key| {
                    chunk.segments.push(segment);
                    chunk.traj_keys.push(traj_key);
                });

                let added = chunk.segments.len() - before;
                let total = read_rows.fetch_add(added, Ordering::Relaxed) + added;
                if (total - added) / PROGRESS_EVERY != total / PROGRESS_EVERY {
                    println!("Read {} rows...", total / PROGRESS_EVERY * PROGRESS_EVERY);
                }
            }
            Err(err) => eprintln!(
                "Error : the following error occur while processing a batch of '{}' : {}",
                path.display(),
                err
            ),
        }
    }
    chunk
}

#[inline]
fn process_window(
    parquet_paths: &Vec<PathBuf>,
    ts_start: u64,
    ts_window: u64,
    column_name: &str,
    context: &mut Ctx<'_>,
) {
    for path in parquet_paths {
        let reader = build_reader(path, ts_start, ts_window, column_name);
        process_batches(path, reader, context);
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn process_batches(path: &PathBuf, reader: ParquetRecordBatchReader, context: &mut Ctx<'_>) {
    for batch_res in reader.into_iter() {
        match batch_res {
            Ok(batch) => {
                let cols = Cols::resolve(&batch.schema());
                read_batch(&batch, &cols, context);
            }
            Err(err) => eprintln!(
                "Error : the following error occur while processing a batch of '{}' : {}",
                path.display(),
                err
            ),
        }
    }
}

/// Build a reader keeping only the rows where `ts_start < column_name <= ts_window`.
///
/// # Panics
/// Panics if the file can't be opened or read, if the column doesn't exist or
/// isn't a timestamp, or if a bound doesn't fit in an `i64`.
#[inline]
fn build_reader(
    path: &PathBuf,
    ts_start: u64,
    ts_window: u64,
    column_name: &str,
) -> ParquetRecordBatchReader {
    let file = File::open(&path)
        .unwrap_or_else(|e| panic!("Error : open parquet '{}': {e}", path.display()));

    let builder = ParquetRecordBatchReaderBuilder::try_new(file).unwrap_or_else(|e| {
        panic!(
            "Error : Failed to instantiate the reader builder for '{}': {e}",
            path.display()
        )
    });

    let schema_descr = builder.metadata().file_metadata().schema_descr_ptr();

    let (col_name, unit, tz) = {
        let field = builder
            .schema()
            .fields()
            .iter()
            .find(|f| f.name().eq_ignore_ascii_case(column_name))
            .unwrap_or_else(|| {
                panic!(
                    "Error : The column '{column_name}' isn't in the schema of '{}'",
                    path.display()
                )
            });

        match field.data_type() {
            DataType::Timestamp(unit, tz) => (field.name().clone(), *unit, tz.clone()),
            other => panic!(
                "Error : unexpected type '{other:?}' for the column '{column_name}' in '{}'",
                path.display()
            ),
        }
    };

    // Anticipated validation
    for (name, value) in [("ts_start", ts_start), ("ts_window", ts_window)] {
        u64_to_ts_datum(value, unit, tz.clone()).unwrap_or_else(|e| {
            panic!("Error : Failed to convert {name}={value} as an Arrow Timestamp: {e}")
        });
    }

    let mask = ProjectionMask::columns(&schema_descr, [col_name.as_str()]);

    let tz_min = tz.clone();
    let predicate_ts_min = ArrowPredicateFn::new(mask.clone(), move |batch: RecordBatch| {
        let bound = u64_to_ts_datum(ts_start, unit, tz_min.clone())?;
        let column: &dyn Datum = batch.column(0);
        gt(column, bound.as_ref())
    });

    let tz_max = tz;
    let predicate_ts_max = ArrowPredicateFn::new(mask, move |batch: RecordBatch| {
        let bound = u64_to_ts_datum(ts_window, unit, tz_max.clone())?;
        let column: &dyn Datum = batch.column(0);
        lt_eq(column, bound.as_ref())
    });

    let predicates: Vec<Box<dyn ArrowPredicate>> =
        vec![Box::new(predicate_ts_min), Box::new(predicate_ts_max)];

    builder
        .with_row_filter(RowFilter::new(predicates))
        .build()
        .unwrap_or_else(|e| {
            panic!(
                "Error : Failed to build the reader of the parquet file '{}': {e}",
                path.display()
            )
        })
}

/// Convert one arrow batch into segments, in the order of the rows (a row without a finite lat / lon
/// is skipped). `emit` gets each segment, whose `segment_id` is not set, with the key of its
/// trajectory counter: the hash of the textual trajectory id (empty if the file has none).
fn convert_batch(
    batch: &RecordBatch,
    cols: &Cols,
    sfc_params: &SfcParams,
    mut emit: impl FnMut(Segment, u64),
) {
    let lat_ref = cast(batch.column(cols.lat), &DataType::Float64).expect("lat -> f64");
    let lon_ref = cast(batch.column(cols.lon), &DataType::Float64).expect("lon -> f64");
    let (lat_col, lon_col) = (
        lat_ref.as_primitive::<Float64Type>(),
        lon_ref.as_primitive::<Float64Type>(),
    );

    let fn_text = |index: Option<usize>| -> Option<ArrayRef> {
        index.map(|i| cast(batch.column(i), &DataType::Utf8).expect("column -> utf8"))
    };
    let user_ref = fn_text(cols.user);
    let traj_ref = fn_text(cols.traj);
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

    for index in 0..batch.num_rows() {
        if lat_col.is_null(index) || lon_col.is_null(index) {
            continue;
        }
        let (lat, lon) = (lat_col.value(index), lon_col.value(index));
        if !lat.is_finite() || !lon.is_finite() {
            continue;
        }

        let (ts, dt_str): (u64, String) = match per_second {
            Some(per_second) if !dt_ref.is_null(index) => {
                let secs = dt_ref
                    .as_primitive::<Int64Type>()
                    .value(index)
                    .div_euclid(per_second);
                let text = DateTime::<Utc>::from_timestamp(secs, 0)
                    .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
                    .unwrap_or_else(|| secs.to_string());
                (secs.max(0) as u64, text)
            }
            Some(_) => (0, String::new()),
            None => {
                let text = dt_ref.as_string::<i32>();
                let s = if text.is_null(index) {
                    ""
                } else {
                    text.value(index).trim()
                };
                (parse_time(s), s.to_string())
            }
        };

        let pick = |col: &Option<&arrow::array::StringArray>| -> String {
            col.filter(|a| !a.is_null(index))
                .map_or(String::new(), |a| a.value(index).trim().to_string())
        };
        let user_str = pick(&user_col);
        let traj_str = pick(&traj_col);

        let traj_key = stable_u64_from_str(&traj_str);
        let traj_id: u64 = if traj_str.is_empty() {
            stable_u64_from_str(&format!("{}_{}", user_str, dt_str))
        } else {
            traj_key
        };

        let key = encode_point(sfc_params, lat, lon, ts);
        let segment = Segment {
            user: user_str,
            traj_id,
            segment_id: 0,
            sfc_key: key,
            payload: dt_str,
            lat,
            lon,
            ts,
        };
        emit(segment, traj_key);
    }
}

/// Convert one arrow batch into segments of the current round (`context.round`).
fn read_batch(batch: &RecordBatch, cols: &Cols, context: &mut Ctx<'_>) {
    let Ctx {
        sfc_params,
        seg_counter,
        stats,
        round,
    } = context;

    let fn_emit: Box<dyn FnMut(Segment, u64)> = Box::new(|mut segment, traj_key| {
        let counter = seg_counter.entry(traj_key).or_insert(0);
        segment.segment_id = *counter;
        *counter = counter.saturating_add(1);

        stats.record(&segment);
        if stats.count % PROGRESS_EVERY == 0 {
            println!("Read {} rows...", stats.count);
        }
        round.push(segment);
    });

    convert_batch(batch, cols, sfc_params, fn_emit);
}
