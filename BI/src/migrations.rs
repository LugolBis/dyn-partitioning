//! Agrégation par round de `migrations.csv` (une ligne par migration, plusieurs Go par fichier).

use std::{
    collections::{BTreeMap, HashMap},
    fs::File,
    io::{self, BufRead, BufReader, Read},
    path::Path,
};

use anyhow::{Context, Result, anyhow, bail};
use rayon::iter::{ParallelBridge, ParallelIterator};

/// Migrations d'un round : leur nombre et la somme de leurs coûts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RoundMigrations {
    pub migrations: u64,
    pub cost: u64,
}

impl RoundMigrations {
    fn add(&mut self, other: Self) {
        self.migrations += other.migrations;
        self.cost += other.cost;
    }
}

/// Rounds présents dans le fichier, par numéro croissant.
pub type Aggregate = BTreeMap<u32, RoundMigrations>;

/// Agrège un CSV de migrations par round. Le fichier est lu par blocs de `chunk_lines` lignes,
/// analysés en parallèle : seul un bloc par thread est en mémoire.
pub fn aggregate(path: &Path, chunk_lines: usize) -> Result<Aggregate> {
    let context = || format!("lecture de {}", path.display());
    let mut reader = BufReader::with_capacity(1 << 20, File::open(path).with_context(context)?);

    let mut header = String::new();
    reader.read_line(&mut header).with_context(context)?;
    let columns = Columns::find(&header).with_context(context)?;

    let chunks = Chunks {
        reader,
        chunk_lines,
        next_line: 2,
        pending: Vec::new(),
        done: false,
    };
    let totals = chunks
        .par_bridge()
        .map(|chunk| columns.aggregate(&chunk?))
        .try_reduce(HashMap::new, |a, b| {
            let (mut acc, part) = if a.len() >= b.len() { (a, b) } else { (b, a) };
            for (round, totals) in part {
                acc.entry(round).or_default().add(totals);
            }
            Ok(acc)
        })
        .with_context(context)?;
    Ok(totals.into_iter().collect())
}

/// Position des colonnes utiles.
#[derive(Debug, Clone, Copy)]
struct Columns {
    round: usize,
    cost: usize,
}

impl Columns {
    fn find(header: &str) -> Result<Self> {
        let names: Vec<&str> = header.trim().split(',').map(str::trim).collect();
        let position = |name: &str| {
            names
                .iter()
                .position(|column| *column == name)
                .ok_or_else(|| anyhow!("colonne '{name}' manquante (trouvées : {names:?})"))
        };
        Ok(Self {
            round: position("round")?,
            cost: position("cost")?,
        })
    }

    fn aggregate(self, chunk: &Chunk) -> Result<HashMap<u32, RoundMigrations>> {
        let mut out: HashMap<u32, RoundMigrations> = HashMap::new();
        // Les lignes d'un round se suivent : n'accéder à la table qu'au changement de round
        let mut current: Option<(u32, RoundMigrations)> = None;

        for (i, line) in chunk.data.split(|&b| b == b'\n').enumerate() {
            let line = line.trim_ascii_end();
            if line.is_empty() {
                continue;
            }
            let Some((round, cost)) = self.parse(line) else {
                bail!(
                    "ligne {} invalide : '{}'",
                    chunk.first_line + i,
                    String::from_utf8_lossy(line)
                );
            };
            let one = RoundMigrations {
                migrations: 1,
                cost,
            };
            match &mut current {
                Some((r, totals)) if *r == round => totals.add(one),
                _ => {
                    if let Some((r, totals)) = current.replace((round, one)) {
                        out.entry(r).or_default().add(totals);
                    }
                }
            }
        }
        if let Some((r, totals)) = current {
            out.entry(r).or_default().add(totals);
        }
        Ok(out)
    }

    /// `(round, cost)` d'une ligne.
    fn parse(self, line: &[u8]) -> Option<(u32, u64)> {
        let (mut round, mut cost) = (None, None);
        for (i, field) in line.split(|&b| b == b',').enumerate() {
            if i == self.round {
                round = Some(parse_uint(field)?);
            }
            if i == self.cost {
                cost = Some(parse_uint(field)?);
            }
            if round.is_some() && cost.is_some() {
                break;
            }
        }
        Some((u32::try_from(round?).ok()?, cost?))
    }
}

fn parse_uint(field: &[u8]) -> Option<u64> {
    let field = field.trim_ascii();
    if field.is_empty() {
        return None;
    }
    field.iter().try_fold(0u64, |acc, &b| {
        let digit = b.is_ascii_digit().then(|| u64::from(b - b'0'))?;
        acc.checked_mul(10)?.checked_add(digit)
    })
}

/// Lignes entières consécutives du fichier.
struct Chunk {
    first_line: usize,
    data: Vec<u8>,
}

/// Découpe un fichier en blocs de `chunk_lines` lignes.
struct Chunks<R> {
    reader: R,
    chunk_lines: usize,
    next_line: usize,
    /// Octets lus au-delà du dernier bloc rendu.
    pending: Vec<u8>,
    done: bool,
}

impl<R: Read> Chunks<R> {
    fn read_chunk(&mut self) -> io::Result<Option<Chunk>> {
        const READ_BYTES: u64 = 1 << 18;

        let mut data = std::mem::take(&mut self.pending);
        let (mut scanned, mut lines) = (0, 0);
        loop {
            for pos in memchr::memchr_iter(b'\n', &data[scanned..]) {
                lines += 1;
                if lines == self.chunk_lines {
                    self.pending = data.split_off(scanned + pos + 1);
                    let first_line = self.next_line;
                    self.next_line += lines;
                    return Ok(Some(Chunk { first_line, data }));
                }
            }
            scanned = data.len();
            if self
                .reader
                .by_ref()
                .take(READ_BYTES)
                .read_to_end(&mut data)?
                == 0
            {
                self.done = true;
                let first_line = self.next_line;
                return Ok((!data.is_empty()).then_some(Chunk { first_line, data }));
            }
        }
    }
}

impl<R: Read> Iterator for Chunks<R> {
    type Item = io::Result<Chunk>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let chunk = self.read_chunk();
        self.done |= chunk.is_err();
        chunk.transpose()
    }
}
