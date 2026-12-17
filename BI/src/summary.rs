//! Résumé textuel d'un run.

use std::path::Path;

use crate::{
    format::{fixed, percent, thousands},
    rounds::{MIN_IDEAL_LOAD, Round, column, optional_column},
    stats::{median, sum},
};

pub fn summary_text(rounds: &[Round], n_nodes: usize, path: &Path) -> String {
    let int = |value: f64| thousands(value, 0, ',');
    let triggered: Vec<&Round> = rounds.iter().filter(|r| r.triggered).collect();
    let steady: Vec<&Round> = triggered
        .iter()
        .copied()
        .filter(|r| r.is_steady())
        .collect();
    let median_of =
        |rows: &[&Round], get: fn(&Round) -> f64| median(&column(rows.iter().copied(), get));

    let (first, last) = (&rounds[0], &rounds[rounds.len() - 1]);
    let n_rounds = rounds.len() as f64;
    let n_triggered = triggered.len() as f64;
    let n_ingesting = rounds.iter().filter(|r| r.rows > 0.0).count() as f64;
    let rows_total = sum(&column(rounds, |r| r.rows));
    let relocated = sum(&column(rounds, |r| r.objects_relocated));
    let hops = sum(&column(rounds, |r| r.objects_moved));

    let mut lines = vec![
        format!("Fichier                       : {}", path.display()),
        format!(
            "Rounds                        : {} (round {} à {})",
            int(n_rounds),
            first.round,
            last.round
        ),
        format!(
            "Nodes N (déduit/forcé)        : {}  -> {} bornes",
            int(n_nodes as f64),
            int(n_nodes as f64 - 1.0)
        ),
        format!(
            "Lignes ingérées / stockées    : {} / {}",
            int(rows_total),
            int(last.total_objects)
        ),
        format!(
            "Rounds avec migration         : {} ({} des rounds, {} des rounds avec ingestion)",
            int(n_triggered),
            percent(n_triggered / n_rounds, 1),
            percent(n_triggered / n_ingesting.max(1.0), 1)
        ),
        format!(
            "Bornes modifiées par migration: médiane {} ({} des bornes)",
            int(median_of(&triggered, |r| r.migrations)),
            percent(median_of(&triggered, |r| r.cuts_frac), 1)
        ),
        format!(
            "Objets relocalisés (total)    : {}  = {} x le jeu de données final",
            int(relocated),
            int(relocated / last.total_objects.max(1.0))
        ),
        format!(
            "Coût total en hops            : {}  (moy. {} hop / objet relocalisé)",
            int(hops),
            fixed(hops / relocated.max(1.0), 2)
        ),
        format!(
            "Amplification d'écriture      : {} objets relocalisés par ligne ingérée",
            int(relocated / rows_total.max(1.0))
        ),
    ];

    if !steady.is_empty() {
        lines.extend([
            format!(
                "Part du dataset relocalisée   : médiane {} par migration (charge idéale ≥ {MIN_IDEAL_LOAD})",
                percent(median_of(&steady, |r| r.reloc_frac), 1)
            ),
            format!(
                "Déséquilibre avant -> après   : médiane {} -> {} (charge max / idéale)",
                fixed(median_of(&steady, |r| r.imb_before), 3),
                fixed(median_of(&steady, |r| r.imb_after), 3)
            ),
            format!(
                "Coût par objet de charge max  : médiane {} objets relocalisés pour 1 objet de charge max retiré",
                int(median_of(&steady, Round::cost_per_gain))
            ),
        ]);
    }

    if let Some(rebalance) = optional_column(rounds, |r| r.rebalance_ms) {
        const MS_PER_HOUR: f64 = 3.6e6;
        let ingest = optional_column(rounds, |r| r.ingest_ms).unwrap_or_default();
        lines.push(format!(
            "Temps de rééquilibrage total  : {} h (ingestion : {} h)",
            thousands(sum(&rebalance) / MS_PER_HOUR, 1, ','),
            thousands(sum(&ingest) / MS_PER_HOUR, 2, ',')
        ));
    }

    let warnings = warnings(rounds);
    lines.push(format!(
        "Contrôles de cohérence        : {}",
        if warnings.is_empty() {
            "OK".to_string()
        } else {
            warnings.join("; ")
        }
    ));
    lines.join("\n")
}

/// Incohérences relevées dans les rounds (triés par numéro).
fn warnings(rounds: &[Round]) -> Vec<String> {
    let mut out = Vec::new();
    if rounds.windows(2).any(|w| w[0].round == w[1].round) {
        out.push("rounds dupliqués".to_string());
    }
    if rounds.iter().any(|r| r.triggered && r.migrations == 0.0) {
        out.push("rounds déclenchés sans bornes modifiées".to_string());
    }
    if rounds.iter().any(|r| !r.triggered && r.migrations > 0.0) {
        out.push("bornes modifiées dans des rounds non déclenchés".to_string());
    }
    if rounds
        .iter()
        .any(|r| r.cuts_moved.is_some_and(|cuts| cuts != r.migrations))
    {
        out.push("cuts_moved != migrations".to_string());
    }
    let unresolved = rounds
        .iter()
        .filter(|r| r.unresolved.is_some_and(|n| n > 0.0))
        .count();
    if unresolved > 0 {
        out.push(format!("{unresolved} rounds avec 'unresolved' > 0"));
    }
    if rounds
        .iter()
        .any(|r| r.triggered && r.max_load_after > r.max_load_before)
    {
        out.push("migration ayant augmenté la charge max".to_string());
    }
    out
}
