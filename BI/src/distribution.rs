//! Lecture de la charge des nodes : `node_distribution.parquet`, un row group par round, ou
//! `node_distribution.csv` des anciens runs (état final seulement).

use std::{fs, path::Path};

use anyhow::{Context, Result, anyhow, bail};

use crate::columnar::{ParquetFile, optional_u64_column, u64_column};

pub const PARQUET_FILE: &str = "node_distribution.parquet";
pub const CSV_FILE: &str = "node_distribution.csv";

/// Objets stockés par un node physique.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NodeLoad {
    pub pnode_idx: u64,
    pub total_count: f64,
    /// Clés de l'arc qui va, dans le sens du ring, de la première à la dernière clé stockée par le
    /// node : `max_key − min_key + 1`, à travers la clé 0 s'il le faut. 0 s'il ne stocke rien.
    pub stored_keys: u64,
}

/// Une ligne du fichier, avant le calcul de `stored_keys`.
#[derive(Debug, Clone, Copy)]
struct Row {
    pnode_idx: u64,
    node_id: Option<u64>,
    total_count: u64,
    min_key: Option<u64>,
    max_key: Option<u64>,
}

/// Ce qu'il faut savoir du ring pour compter les clés d'un arc.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyRing {
    /// Plus grande clé du ring (`2^ring_m − 1`) ; à défaut, la plus grande clé stockée du round.
    pub key_max: Option<u64>,
    /// `min_key` / `max_key` lus dans le sens du ring, `min_key > max_key` quand ils encadrent la
    /// clé 0 (fichiers écrits avec la métadonnée `key_order = ring`). Sinon ce sont les extrêmes
    /// numériques (Parquet plus anciens, CSV).
    pub ring_order: bool,
}

impl KeyRing {
    /// Ring d'un fichier sans métadonnées : extrêmes numériques, `key_max` lu dans `params.txt`.
    pub fn of_run(run: &Path) -> Self {
        Self {
            key_max: key_max_from_params(run),
            ring_order: false,
        }
    }
}

/// `2^ring_m − 1`, `ring_m` étant lu dans le `params.txt` du run.
fn key_max_from_params(run: &Path) -> Option<u64> {
    let text = fs::read_to_string(run.join("params.txt")).ok()?;
    let bits: u32 = text
        .split_whitespace()
        .find_map(|word| word.strip_prefix("ring_m="))?
        .parse()
        .ok()?;
    Some(if bits >= 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    })
}

/// Nombre de clés de l'arc `[from, to]` lu dans le sens du ring `[0, key_max]`.
fn arc_keys(from: u64, to: u64, key_max: u64) -> u64 {
    if from <= to {
        (to - from).saturating_add(1)
    } else {
        let keys = (u128::from(key_max.max(from)) - u128::from(from) + 1) + u128::from(to) + 1;
        u64::try_from(keys).unwrap_or(u64::MAX)
    }
}

/// Charge des nodes de `rows`, triées par `pnode_idx`.
fn with_stored_keys(rows: &[Row], ring: KeyRing) -> Vec<NodeLoad> {
    let key_max = ring
        .key_max
        .unwrap_or_else(|| rows.iter().filter_map(|row| row.max_key).max().unwrap_or(0));
    let n = rows.len();
    rows.iter()
        .enumerate()
        .map(|(i, row)| {
            let stored_keys = match (row.min_key, row.max_key) {
                (Some(min), Some(max)) if ring.ring_order => arc_keys(min, max, key_max),
                (Some(min), Some(max)) => {
                    // Extrêmes numériques : le node dont l'arc passe par la clé 0 (borne haute du
                    // précédent plus grande que la sienne) peut stocker des clés des deux côtés de
                    // 0, et `max − min` couvrirait alors presque tout le ring. Son arc stocké
                    // n'étant pas connu, on prend l'arc qu'il possède, qui le contient : de la borne
                    // haute du précédent à la sienne.
                    let previous = rows[(i + n - 1) % n].node_id;
                    match (previous, row.node_id) {
                        (Some(previous), Some(upper))
                            if previous > upper && min <= upper && max > upper =>
                        {
                            arc_keys(previous, upper, key_max)
                        }
                        _ => arc_keys(min, max, key_max),
                    }
                }
                _ => 0,
            };
            NodeLoad {
                pnode_idx: row.pnode_idx,
                total_count: row.total_count as f64,
                stored_keys,
            }
        })
        .collect()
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
    ring: KeyRing,
}

impl Distribution {
    const COLUMNS: [&str; 6] = [
        "round",
        "pnode_idx",
        "node_id",
        "total_count",
        "min_key",
        "max_key",
    ];

    /// Ouvre `path` ; s'il n'indique pas `key_max`, il est lu dans le `params.txt` de son dossier.
    pub fn open(path: &Path) -> Result<Self> {
        let file = ParquetFile::open(path, &Self::COLUMNS)?;
        let run = path.parent().unwrap_or(Path::new("."));
        let ring = KeyRing {
            key_max: file
                .key_value("key_max")
                .and_then(|value| value.parse().ok())
                .or_else(|| key_max_from_params(run)),
            ring_order: file.key_value("key_order") == Some("ring"),
        };
        Ok(Self { file, ring })
    }

    pub fn ring(&self) -> KeyRing {
        self.ring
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
        let (mut round, mut rows) = (None, Vec::new());
        for batch in self.file.read(index, &Self::COLUMNS)? {
            let batch = batch?;
            let rounds = u64_column(&batch, "round")?;
            let indexes = u64_column(&batch, "pnode_idx")?;
            let ids = u64_column(&batch, "node_id")?;
            let counts = u64_column(&batch, "total_count")?;
            let mins = optional_u64_column(&batch, "min_key")?;
            let maxs = optional_u64_column(&batch, "max_key")?;
            for row in 0..batch.num_rows() {
                let current = rounds.value(row);
                let first = *round.get_or_insert(current);
                if first != current {
                    bail!("plusieurs rounds dans un même row group ({first} et {current})");
                }
                rows.push(Row {
                    pnode_idx: indexes.value(row),
                    node_id: Some(ids.value(row)),
                    total_count: counts.value(row),
                    min_key: mins[row],
                    max_key: maxs[row],
                });
            }
        }
        let Some(round) = round else {
            bail!("aucun node");
        };
        rows.sort_by_key(|row| row.pnode_idx);
        Ok(RoundLoads {
            round,
            nodes: with_stored_keys(&rows, self.ring),
        })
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
    Ok((None, load_csv(&run.join(CSV_FILE), KeyRing::of_run(run))?))
}

/// Lit `node_distribution.csv`, trié par `pnode_idx`. Sans les colonnes `node_id`, `min_key` et
/// `max_key`, `stored_keys` vaut 0.
pub fn load_csv(path: &Path, ring: KeyRing) -> Result<Vec<NodeLoad>> {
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
    let (id, min, max) = (
        position("node_id").ok(),
        position("min_key").ok(),
        position("max_key").ok(),
    );
    // Champ entier facultatif : vide ou colonne absente
    let optional = |record: &csv::StringRecord, column: Option<usize>| -> Result<Option<u64>> {
        match column.map(|column| record[column].trim()) {
            None | Some("") => Ok(None),
            Some(value) => Ok(Some(value.parse()?)),
        }
    };

    let mut rows = Vec::new();
    for record in reader.records() {
        let record = record.with_context(context)?;
        rows.push(Row {
            pnode_idx: record[idx].parse().with_context(context)?,
            node_id: optional(&record, id).with_context(context)?,
            total_count: record[count].parse().with_context(context)?,
            min_key: optional(&record, min).with_context(context)?,
            max_key: optional(&record, max).with_context(context)?,
        });
    }
    if rows.is_empty() {
        bail!("aucun node dans {}", path.display());
    }
    rows.sort_by_key(|row| row.pnode_idx);
    Ok(with_stored_keys(&rows, ring))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(node_id: u64, min_key: Option<u64>, max_key: Option<u64>) -> Row {
        Row {
            pnode_idx: 0,
            node_id: Some(node_id),
            total_count: 1,
            min_key,
            max_key,
        }
    }

    fn keys(rows: &[Row], ring: KeyRing) -> Vec<u64> {
        with_stored_keys(rows, ring)
            .iter()
            .map(|node| node.stored_keys)
            .collect()
    }

    /// Ring [0, 255] : le node 3 possède [192, 255] ∪ [0, 10].
    #[test]
    fn stored_keys_count_the_arc_through_key_0() {
        let ring = KeyRing {
            key_max: Some(255),
            ring_order: true,
        };
        let rows = [
            row(63, Some(20), Some(40)),
            row(127, None, None),
            row(191, Some(150), Some(150)),
            row(10, Some(200), Some(9)),
        ];
        // 200..=255 puis 0..=9
        assert_eq!(keys(&rows, ring), [21, 0, 1, 56 + 10]);
    }

    #[test]
    fn numeric_extremes_take_the_owned_arc_of_the_wrapped_node() {
        let ring = KeyRing {
            key_max: Some(255),
            ring_order: false,
        };
        // Le node 3 a des clés des deux côtés de 0 : de 191 (borne du node 2) à 10
        let rows = [
            row(63, Some(20), Some(40)),
            row(127, None, None),
            row(191, Some(150), Some(150)),
            row(10, Some(3), Some(250)),
        ];
        assert_eq!(keys(&rows, ring), [21, 0, 1, 65 + 11]);

        // D'un seul côté de 0, ses extrêmes numériques suffisent
        let one_side = [row(63, Some(20), Some(40)), row(10, Some(200), Some(250))];
        assert_eq!(keys(&one_side, ring), [21, 51]);

        // Sans key_max, la plus grande clé stockée en tient lieu
        let unknown = KeyRing {
            key_max: None,
            ring_order: false,
        };
        assert_eq!(keys(&rows, unknown), [21, 0, 1, 60 + 11]);
    }
}
