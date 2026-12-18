//! Lecture de la charge des nodes : `node_distribution.parquet`, un row group par round, ou
//! `node_distribution.csv` des anciens runs (état final seulement).

use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};

use crate::columnar::{ParquetFile, u64_column};

pub const PARQUET_FILE: &str = "node_distribution.parquet";
pub const CSV_FILE: &str = "node_distribution.csv";

/// Objets stockés par un node physique.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NodeLoad {
    pub pnode_idx: u64,
    pub total_count: f64,
}

/// Charge de tous les nodes à la fin d'un round.
#[derive(Debug, Clone, PartialEq)]
pub struct RoundLoads {
    pub round: u64,
    /// Triés par `pnode_idx`, jamais vide.
    pub nodes: Vec<NodeLoad>,
}

/// `node_distribution.parquet` ouvert : seules ses métadonnées sont lues, chaque round l'est à la
/// demande.
pub struct Distribution {
    file: ParquetFile,
}

impl Distribution {
    const COLUMNS: [&str; 3] = ["round", "pnode_idx", "total_count"];

    pub fn open(path: &Path) -> Result<Self> {
        Ok(Self {
            file: ParquetFile::open(path, &Self::COLUMNS)?,
        })
    }

    /// Nombre de rounds, un par row group.
    pub fn rounds(&self) -> usize {
        self.file.row_groups()
    }

    /// Charge des nodes au round d'indice `index` (row group `index`).
    pub fn round(&self, index: usize) -> Result<RoundLoads> {
        self.read_round(index).with_context(|| {
            format!(
                "lecture du round d'indice {index} de {}",
                self.file.path().display()
            )
        })
    }

    fn read_round(&self, index: usize) -> Result<RoundLoads> {
        let (mut round, mut nodes) = (None, Vec::new());
        for batch in self.file.read(index, &Self::COLUMNS)? {
            let batch = batch?;
            let rounds = u64_column(&batch, "round")?;
            let indexes = u64_column(&batch, "pnode_idx")?;
            let counts = u64_column(&batch, "total_count")?;
            for row in 0..batch.num_rows() {
                let current = rounds.value(row);
                let first = *round.get_or_insert(current);
                if first != current {
                    bail!("plusieurs rounds dans un même row group ({first} et {current})");
                }
                nodes.push(NodeLoad {
                    pnode_idx: indexes.value(row),
                    total_count: counts.value(row) as f64,
                });
            }
        }
        let Some(round) = round else {
            bail!("aucun node");
        };
        nodes.sort_by_key(|node| node.pnode_idx);
        Ok(RoundLoads { round, nodes })
    }
}

/// Charge des nodes après le dernier round du run : `node_distribution.parquet`, ou à défaut
/// `node_distribution.csv` (dont le round n'est pas connu).
pub fn load_final(run: &Path) -> Result<(Option<u64>, Vec<NodeLoad>)> {
    let parquet = run.join(PARQUET_FILE);
    if parquet.exists() {
        let distribution = Distribution::open(&parquet)?;
        let Some(last) = distribution.rounds().checked_sub(1) else {
            bail!("aucun round dans {}", parquet.display());
        };
        let RoundLoads { round, nodes } = distribution.round(last)?;
        return Ok((Some(round), nodes));
    }
    Ok((None, load_csv(&run.join(CSV_FILE))?))
}

/// Lit `node_distribution.csv`, trié par `pnode_idx`.
pub fn load_csv(path: &Path) -> Result<Vec<NodeLoad>> {
    let context = || format!("lecture de {}", path.display());
    let mut reader = csv::Reader::from_path(path).with_context(context)?;
    let header = reader.headers().with_context(context)?.clone();
    let position = |name: &str| {
        header
            .iter()
            .position(|column| column == name)
            .ok_or_else(|| anyhow!("colonne '{name}' manquante dans {}", path.display()))
    };
    let (idx, count) = (position("pnode_idx")?, position("total_count")?);

    let mut nodes = Vec::new();
    for record in reader.records() {
        let record = record.with_context(context)?;
        nodes.push(NodeLoad {
            pnode_idx: record[idx].parse().with_context(context)?,
            total_count: record[count].parse().with_context(context)?,
        });
    }
    if nodes.is_empty() {
        bail!("aucun node dans {}", path.display());
    }
    nodes.sort_by_key(|node| node.pnode_idx);
    Ok(nodes)
}
