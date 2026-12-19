//! Lecture des fichiers Parquet des runs : métadonnées lues une fois, puis un row group à la fois,
//! restreint aux colonnes utiles.

use std::{
    fs::File,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow, bail};
use arrow::{
    array::{Array, AsArray, RecordBatch, UInt64Array},
    compute::cast,
    datatypes::{DataType, UInt64Type},
};
use parquet::arrow::{
    ProjectionMask,
    arrow_reader::{
        ArrowReaderMetadata, ArrowReaderOptions, ParquetRecordBatchReader,
        ParquetRecordBatchReaderBuilder,
    },
};

pub struct ParquetFile {
    path: PathBuf,
    metadata: ArrowReaderMetadata,
}

impl ParquetFile {
    /// Ouvre `path` et vérifie qu'il a les colonnes `required`.
    pub fn open(path: &Path, required: &[&str]) -> Result<Self> {
        let context = || format!("lecture de {}", path.display());
        let file = File::open(path).with_context(context)?;
        let metadata =
            ArrowReaderMetadata::load(&file, ArrowReaderOptions::new()).with_context(context)?;
        for column in required {
            if metadata.schema().field_with_name(column).is_err() {
                bail!("colonne '{column}' manquante dans {}", path.display());
            }
        }
        Ok(Self {
            path: path.to_path_buf(),
            metadata,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Valeur de la clé `key` des métadonnées du fichier.
    pub fn key_value(&self, key: &str) -> Option<&str> {
        self.metadata
            .metadata()
            .file_metadata()
            .key_value_metadata()?
            .iter()
            .find(|kv| kv.key == key)?
            .value
            .as_deref()
    }

    pub fn row_groups(&self) -> usize {
        self.metadata.metadata().num_row_groups()
    }

    /// Lignes du row group `group`, colonnes `columns` seulement, en un seul lot si possible.
    pub fn read(&self, group: usize, columns: &[&str]) -> Result<ParquetRecordBatchReader> {
        let parquet = self.metadata.metadata();
        if group >= parquet.num_row_groups() {
            bail!(
                "row group {group} absent de {} ({} row groups)",
                self.path.display(),
                parquet.num_row_groups()
            );
        }
        let projection = ProjectionMask::columns(
            parquet.file_metadata().schema_descr(),
            columns.iter().copied(),
        );
        let rows = usize::try_from(parquet.row_group(group).num_rows())?;
        let file = File::open(&self.path)
            .with_context(|| format!("lecture de {}", self.path.display()))?;
        Ok(
            ParquetRecordBatchReaderBuilder::new_with_metadata(file, self.metadata.clone())
                .with_row_groups(vec![group])
                .with_projection(projection)
                .with_batch_size(rows.max(1))
                .build()?,
        )
    }
}

/// Colonne d'entiers positifs dont certaines valeurs peuvent manquer.
pub fn optional_u64_column(batch: &RecordBatch, name: &str) -> Result<Vec<Option<u64>>> {
    let array = batch
        .column_by_name(name)
        .ok_or_else(|| anyhow!("colonne '{name}' manquante"))?;
    let converted = cast(array, &DataType::UInt64)
        .with_context(|| format!("colonne '{name}' : entiers positifs attendus"))?;
    // Les valeurs négatives deviennent manquantes à la conversion
    if converted.null_count() != array.null_count() {
        bail!("colonne '{name}' : valeurs négatives");
    }
    Ok(converted.as_primitive::<UInt64Type>().iter().collect())
}

/// Colonne d'entiers positifs sans valeur manquante, convertie en `u64`.
pub fn u64_column(batch: &RecordBatch, name: &str) -> Result<UInt64Array> {
    let array = batch
        .column_by_name(name)
        .ok_or_else(|| anyhow!("colonne '{name}' manquante"))?;
    let array = cast(array, &DataType::UInt64)
        .with_context(|| format!("colonne '{name}' : entiers positifs attendus"))?;
    // Les valeurs négatives deviennent manquantes à la conversion
    if array.null_count() > 0 {
        bail!("colonne '{name}' : valeurs manquantes ou négatives");
    }
    Ok(array.as_primitive::<UInt64Type>().clone())
}
