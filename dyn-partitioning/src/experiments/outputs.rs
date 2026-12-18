//! Parquet files written round by round: `migrations.parquet` and `node_distribution.parquet`.
//!
//! - `migrations.parquet`: one row per moved cut and round (hop by hop), as `DynSmart` logs them;
//!   `key_lower > key_upper` when the moved keys straddle key 0. Row groups of
//!   `MIGRATIONS_ROW_GROUP` rows, whatever the rounds.
//! - `node_distribution.parquet`: the load of every node at the end of every round (after the
//!   rebalancing). It is partitioned by round: row group `r` holds round `r` and only it, rows sorted
//!   by `pnode_idx`, so one round is read without decoding the others.
//!
//! Integers are delta encoded (no dictionary) and compressed with zstd: rounds and node indexes are
//! runs or sequences, keys grow with `pnode_idx`.

use std::{fs::File, path::Path, sync::Arc};

use arrow::{
    array::{ArrayRef, RecordBatch, UInt32Array, UInt64Array},
    datatypes::{DataType, Field, Schema, SchemaRef},
};
use parquet::{
    arrow::ArrowWriter,
    basic::{Compression, Encoding, ZstdLevel},
    file::properties::WriterProperties,
};
use smartnode::placement::Placement;

use crate::smart_wrapper::core::DynSmart;

pub(super) const MIGRATIONS_FILE: &str = "migrations.parquet";
pub(super) const DISTRIBUTION_FILE: &str = "node_distribution.parquet";

/// Rows per row group of `migrations.parquet` (several rounds share one).
const MIGRATIONS_ROW_GROUP: usize = 1 << 20;

/// The two files of a run, open from its first round to `close`.
pub(super) struct RoundFiles {
    migrations: Table,
    distribution: Table,
}

/// One Parquet file being written.
struct Table {
    name: &'static str,
    schema: SchemaRef,
    writer: ArrowWriter<File>,
}

impl RoundFiles {
    pub(super) fn create(run_dir: &Path) -> Self {
        let migrations_schema = schema(&[
            ("round", DataType::UInt32, false),
            ("from", DataType::UInt32, false),
            ("to", DataType::UInt32, false),
            ("cost", DataType::UInt64, false),
            ("key_lower", DataType::UInt64, false),
            ("key_upper", DataType::UInt64, false),
        ]);
        let distribution_schema = schema(&[
            ("round", DataType::UInt32, false),
            ("pnode_idx", DataType::UInt32, false),
            ("node_id", DataType::UInt64, false),
            ("total_count", DataType::UInt64, false),
            ("min_key", DataType::UInt64, true),
            ("max_key", DataType::UInt64, true),
        ]);
        Self {
            migrations: Table::create(
                run_dir,
                MIGRATIONS_FILE,
                migrations_schema,
                MIGRATIONS_ROW_GROUP,
            ),
            // a round is cut by `flush` only: never split it
            distribution: Table::create(
                run_dir,
                DISTRIBUTION_FILE,
                distribution_schema,
                usize::MAX,
            ),
        }
    }

    /// Append `round`, once `net` rebalanced it: its migrations, then the load of every node.
    pub(super) fn write_round(&mut self, round: usize, net: &DynSmart) {
        let round_value = u32::try_from(round).expect("round number fits in u32");
        let migrations = net
            .migration_log()
            .get(round)
            .map_or(&[][..], Vec::as_slice);
        if !migrations.is_empty() {
            let rounds = UInt32Array::from(vec![round_value; migrations.len()]);
            let from = UInt32Array::from_iter_values(migrations.iter().map(|m| node_index(m.from)));
            let to = UInt32Array::from_iter_values(migrations.iter().map(|m| node_index(m.to)));
            let cost = UInt64Array::from_iter_values(migrations.iter().map(|m| m.cost));
            let lower = UInt64Array::from_iter_values(migrations.iter().map(|m| m.bound.lower));
            let upper = UInt64Array::from_iter_values(migrations.iter().map(|m| m.bound.upper));
            self.migrations.write(vec![
                Arc::new(rounds),
                Arc::new(from),
                Arc::new(to),
                Arc::new(cost),
                Arc::new(lower),
                Arc::new(upper),
            ]);
        }

        // `get_loads` is the count of `node_stats`, kept up to date without walking the storages
        let loads = net.get_loads();
        let nodes = loads.len();
        let extents: Vec<(Option<u64>, Option<u64>)> =
            (0..nodes).map(|index| net.node_key_extent(index)).collect();
        let columns: Vec<ArrayRef> = vec![
            Arc::new(UInt32Array::from(vec![round_value; nodes])),
            Arc::new(UInt32Array::from_iter_values((0..nodes).map(node_index))),
            Arc::new(UInt64Array::from_iter_values(
                (0..nodes).map(|index| net.node_id(index)),
            )),
            Arc::new(UInt64Array::from(loads)),
            Arc::new(UInt64Array::from_iter(extents.iter().map(|e| e.0))),
            Arc::new(UInt64Array::from_iter(extents.iter().map(|e| e.1))),
        ];
        self.distribution.write(columns);
        self.distribution.flush();
    }

    /// Write the footers: until then the files cannot be read.
    pub(super) fn close(self) {
        self.migrations.close();
        self.distribution.close();
    }
}

fn schema(fields: &[(&str, DataType, bool)]) -> SchemaRef {
    Arc::new(Schema::new(
        fields
            .iter()
            .map(|(name, data_type, nullable)| Field::new(*name, data_type.clone(), *nullable))
            .collect::<Vec<_>>(),
    ))
}

impl Table {
    fn create(run_dir: &Path, name: &'static str, schema: SchemaRef, row_group: usize) -> Self {
        let properties = WriterProperties::builder()
            .set_compression(Compression::ZSTD(ZstdLevel::default()))
            .set_dictionary_enabled(false)
            .set_encoding(Encoding::DELTA_BINARY_PACKED)
            .set_max_row_group_row_count(Some(row_group))
            .build();
        let file =
            File::create(run_dir.join(name)).unwrap_or_else(|e| panic!("create {name}: {e}"));
        let writer = ArrowWriter::try_new(file, schema.clone(), Some(properties))
            .unwrap_or_else(|e| panic!("create {name}: {e}"));
        Self {
            name,
            schema,
            writer,
        }
    }

    fn write(&mut self, columns: Vec<ArrayRef>) {
        let name = self.name;
        let batch = RecordBatch::try_new(self.schema.clone(), columns)
            .unwrap_or_else(|e| panic!("write {name}: {e}"));
        self.writer
            .write(&batch)
            .unwrap_or_else(|e| panic!("write {name}: {e}"));
    }

    /// Close the row group in progress.
    fn flush(&mut self) {
        let name = self.name;
        self.writer
            .flush()
            .unwrap_or_else(|e| panic!("write {name}: {e}"));
    }

    fn close(self) {
        let name = self.name;
        self.writer
            .close()
            .unwrap_or_else(|e| panic!("close {name}: {e}"));
    }
}

fn node_index(index: usize) -> u32 {
    u32::try_from(index).expect("node index fits in u32")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use arrow::array::{Array, AsArray};
    use arrow::datatypes::{UInt32Type, UInt64Type};
    use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
    use smartnode::node::Segment;

    use super::*;
    use crate::smart_wrapper::models::{MigrationParams, SmartStrategy};

    fn segment(key: u64) -> Segment {
        Segment {
            user: String::new(),
            traj_id: key,
            segment_id: 0,
            sfc_key: key,
            payload: String::new(),
            lat: 0.0,
            lon: 0.0,
            ts: 0,
        }
    }

    /// Rows of `path`, or of its row group `group` only.
    fn read(path: &Path, group: Option<usize>) -> Vec<RecordBatch> {
        let builder = ParquetRecordBatchReaderBuilder::try_new(File::open(path).unwrap()).unwrap();
        let builder = match group {
            Some(group) => builder.with_row_groups(vec![group]),
            None => builder,
        };
        builder.build().unwrap().collect::<Result<_, _>>().unwrap()
    }

    /// Every round gives one row group of the distribution (with the loads after the
    /// rebalancing), and the migrations file holds the whole log.
    #[test]
    fn rounds_are_written_as_they_end() {
        let dir = std::env::temp_dir().join(format!("round_files_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let mut net = DynSmart::new(4, 8, 0, SmartStrategy::SuccessorOnly);
        let mut files = RoundFiles::create(&dir);
        let rounds: [Vec<u64>; 3] = [vec![], (0..40).map(|k| 250 - k % 3).collect(), vec![5, 70]];
        for (round, keys) in rounds.iter().enumerate() {
            net.ingest(1.05, keys.iter().copied().map(segment).collect());
            net.rebalance(MigrationParams::default());
            files.write_round(round, &net);
        }
        let loads = net.get_loads();
        files.close();

        let metadata = ParquetRecordBatchReaderBuilder::try_new(
            File::open(dir.join(DISTRIBUTION_FILE)).unwrap(),
        )
        .unwrap()
        .metadata()
        .clone();
        assert_eq!(metadata.num_row_groups(), rounds.len());
        assert!(
            metadata
                .row_groups()
                .iter()
                .all(|group| group.num_rows() == 4)
        );

        let distribution = read(&dir.join(DISTRIBUTION_FILE), Some(rounds.len() - 1));
        let [last] = &distribution[..] else {
            panic!("one batch per round")
        };
        let column = |name: &str| last.column_by_name(name).unwrap().clone();
        assert!(
            column("round")
                .as_primitive::<UInt32Type>()
                .values()
                .iter()
                .all(|&r| r == 2)
        );
        assert_eq!(
            column("total_count").as_primitive::<UInt64Type>().values(),
            &loads[..]
        );
        assert_eq!(
            column("min_key").null_count(),
            loads.iter().filter(|&&l| l == 0).count()
        );

        let migrations = read(&dir.join(MIGRATIONS_FILE), None);
        let logged: usize = net.migration_log().iter().map(Vec::len).sum();
        assert!(logged > 0);
        assert_eq!(
            migrations.iter().map(RecordBatch::num_rows).sum::<usize>(),
            logged
        );
        let rounds_seen: BTreeSet<u32> = migrations
            .iter()
            .flat_map(|batch| {
                let rounds = batch
                    .column_by_name("round")
                    .unwrap()
                    .as_primitive::<UInt32Type>();
                rounds.values().to_vec()
            })
            .collect();
        let rounds_logged: BTreeSet<u32> = (0..net.migration_log().len())
            .filter(|&r| !net.migration_log()[r].is_empty())
            .map(|r| r as u32)
            .collect();
        assert_eq!(rounds_seen, rounds_logged);

        std::fs::remove_dir_all(&dir).ok();
    }
}
