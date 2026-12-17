//! Lecture de `rounds.csv` (une ligne par round) et colonnes dérivées.

use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::stats::ratio;

const REQUIRED: [&str; 9] = [
    "round",
    "rows",
    "total_objects",
    "triggered",
    "migrations",
    "objects_moved",
    "objects_relocated",
    "max_load_before",
    "max_load_after",
];

/// Les ratios "charge max / charge idéale" n'ont de sens que lorsqu'il y a nettement plus d'objets
/// que de nodes ; en dessous, la charge idéale est ~1 objet par node et les ratios explosent
/// artificiellement.
pub const MIN_IDEAL_LOAD: f64 = 50.0;

/// Un round. Les compteurs sont des `f64`, exacts jusqu'à 2^53.
#[derive(Debug, Clone)]
pub struct Round {
    pub round: f64,
    pub rows: f64,
    pub total_objects: f64,
    pub triggered: bool,
    pub migrations: f64,
    pub objects_moved: f64,
    pub objects_relocated: f64,
    pub max_load_before: f64,
    pub max_load_after: f64,
    // Colonnes facultatives : présentes pour tous les rounds ou pour aucun
    pub ingest_ms: Option<f64>,
    pub rebalance_ms: Option<f64>,
    pub cuts_moved: Option<f64>,
    pub unresolved: Option<f64>,
    // Colonnes dérivées
    /// ⌈total_objects / N⌉, au moins 1.
    pub ideal_load: f64,
    pub imb_before: f64,
    pub imb_after: f64,
    /// Part des N-1 bornes modifiées.
    pub cuts_frac: f64,
    /// Part du jeu de données relocalisée (`NaN` si le DHT est vide).
    pub reloc_frac: f64,
    /// Nombre moyen de hops par objet relocalisé (`NaN` si aucun ne l'est).
    pub hops_per_obj: f64,
    /// Réduction de la charge maximale.
    pub load_gain: f64,
}

impl Round {
    /// Le round a-t-il assez d'objets pour que les ratios de charge aient un sens ?
    pub fn is_steady(&self) -> bool {
        self.ideal_load >= MIN_IDEAL_LOAD
    }

    /// Objets relocalisés par objet de charge maximale retiré (`NaN` sans réduction).
    pub fn cost_per_gain(&self) -> f64 {
        ratio(self.objects_relocated, self.load_gain)
    }
}

/// Extrait une colonne.
pub fn column<'a>(
    rounds: impl IntoIterator<Item = &'a Round>,
    get: impl Fn(&Round) -> f64,
) -> Vec<f64> {
    rounds.into_iter().map(get).collect()
}

/// Extrait une colonne facultative, `None` si elle est absente du fichier.
pub fn optional_column<'a>(
    rounds: impl IntoIterator<Item = &'a Round>,
    get: impl Fn(&Round) -> Option<f64>,
) -> Option<Vec<f64>> {
    rounds.into_iter().map(get).collect()
}

/// Lit `rounds.csv`, trié par round.
pub fn load(path: &Path, n_nodes: usize) -> Result<Vec<Round>> {
    let mut reader = csv::ReaderBuilder::new()
        .trim(csv::Trim::All)
        .from_path(path)
        .with_context(|| format!("lecture de {}", path.display()))?;
    let header = reader.headers()?.clone();
    let position = |name: &str| header.iter().position(|column| column == name);

    let missing: Vec<&str> = REQUIRED
        .into_iter()
        .filter(|name| position(name).is_none())
        .collect();
    if !missing.is_empty() {
        bail!(
            "colonnes manquantes dans {} : {}",
            path.display(),
            missing.join(", ")
        );
    }

    let n_cuts = (n_nodes - 1).max(1) as f64;
    let mut rounds = Vec::new();
    for (i, record) in reader.records().enumerate() {
        let record = record.with_context(|| format!("lecture de {}", path.display()))?;
        let optional = |name: &str| -> Result<Option<f64>> {
            let Some(value) = position(name).map(|column| &record[column]) else {
                return Ok(None);
            };
            let value = value.parse().with_context(|| {
                format!(
                    "{}, ligne {} : {name} = '{value}'",
                    path.display(),
                    i + 2 // en-tête comprise
                )
            })?;
            Ok(Some(value))
        };
        let number = |name: &str| optional(name).map(|value| value.expect("colonne vérifiée"));
        let triggered = &record[position("triggered").expect("colonne vérifiée")];

        let total_objects = number("total_objects")?;
        let migrations = number("migrations")?;
        let objects_moved = number("objects_moved")?;
        let objects_relocated = number("objects_relocated")?;
        let max_load_before = number("max_load_before")?;
        let max_load_after = number("max_load_after")?;
        let ideal_load = (total_objects / n_nodes as f64).ceil().max(1.0);

        rounds.push(Round {
            round: number("round")?,
            rows: number("rows")?,
            total_objects,
            triggered: triggered.eq_ignore_ascii_case("true") || triggered == "1",
            migrations,
            objects_moved,
            objects_relocated,
            max_load_before,
            max_load_after,
            ingest_ms: optional("ingest_ms")?,
            rebalance_ms: optional("rebalance_ms")?,
            cuts_moved: optional("cuts_moved")?,
            unresolved: optional("unresolved")?,
            ideal_load,
            imb_before: max_load_before / ideal_load,
            imb_after: max_load_after / ideal_load,
            cuts_frac: migrations / n_cuts,
            reloc_frac: ratio(objects_relocated, total_objects),
            hops_per_obj: ratio(objects_moved, objects_relocated),
            load_gain: max_load_before - max_load_after,
        });
    }
    if rounds.is_empty() {
        bail!("aucun round dans {}", path.display());
    }

    rounds.sort_by(|a, b| a.round.total_cmp(&b.round));
    Ok(rounds)
}
