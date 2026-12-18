//! Comparaison des stratégies : une courbe par stratégie, tirée des migrations de chaque run.

use anyhow::{Result, bail};

use crate::{
    migrations::{Aggregate, RoundMigrations},
    plot::{Axes, Axis, Canvas, Color, Corner, Figure, Format, Stroke},
    stats::{positive, rolling_mean},
};

/// Couleurs des stratégies, dans l'ordre (palette "tab10").
const PALETTE: [Color; 10] = [
    Color(0x1f, 0x77, 0xb4),
    Color(0xff, 0x7f, 0x0e),
    Color(0x2c, 0xa0, 0x2c),
    Color(0xd6, 0x27, 0x28),
    Color(0x94, 0x67, 0xbd),
    Color(0x8c, 0x56, 0x4b),
    Color(0xe3, 0x77, 0xc2),
    Color(0x7f, 0x7f, 0x7f),
    Color(0xbc, 0xbd, 0x22),
    Color(0x17, 0xbe, 0xcf),
];

/// Options communes aux graphiques par round.
#[derive(Debug, Clone, Copy)]
pub struct MigrationPlot {
    /// Si > 1, ajoute une moyenne glissante (la courbe brute reste en fond).
    pub window: usize,
    /// Échelle logarithmique en ordonnée : les rounds à 0 deviennent des trous.
    pub log_y: bool,
    /// Nombre de rounds simulés, pour prolonger l'axe au-delà de la dernière migration. Par
    /// défaut : dernier round présent dans les fichiers.
    pub n_rounds: Option<usize>,
}

/// Nombre de migrations (lignes du CSV) à chaque round.
pub fn migrations_per_round(
    strategies: &[(String, Aggregate)],
    options: MigrationPlot,
) -> Result<Canvas> {
    per_round(
        strategies,
        options,
        |round| round.migrations,
        "Migrations par round",
        "Nombre de migrations par round",
    )
}

/// Somme de la colonne `cost` à chaque round.
pub fn migration_cost_per_round(
    strategies: &[(String, Aggregate)],
    options: MigrationPlot,
) -> Result<Canvas> {
    per_round(
        strategies,
        options,
        |round| round.cost,
        "Nombre d'objets migrés par round",
        "Coût des migrations par round",
    )
}

fn per_round(
    strategies: &[(String, Aggregate)],
    MigrationPlot {
        window,
        log_y,
        n_rounds,
    }: MigrationPlot,
    value: fn(&RoundMigrations) -> u64,
    label: &str,
    title: &str,
) -> Result<Canvas> {
    let last_round = strategies
        .iter()
        .filter_map(|(_, rounds)| rounds.last_key_value())
        .map(|(&round, _)| round as usize)
        .max();
    let Some(last) = n_rounds.map(|n| n - 1).or(last_round) else {
        bail!("les fichiers de migrations ne contiennent aucune migration");
    };

    let mut title = title.to_string();
    if window > 1 {
        title += &format!(" — moyenne glissante sur {window} rounds");
    }
    let x_axis = Axis::new("round").limits(0.0, last.max(1) as f64);
    let mut y_axis = Axis::new(label).format(Format::Human);
    if log_y {
        y_axis = y_axis.log();
        y_axis.label += " (échelle log)";
    }
    let mut axes = Axes::new(title, x_axis, y_axis);

    let xs: Vec<f64> = (0..=last).map(|round| round as f64).collect();
    for (i, (name, rounds)) in strategies.iter().enumerate() {
        let color = PALETTE[i % PALETTE.len()];
        // Axe commun : un round absent du fichier n'a aucune migration
        let mut ys = vec![0.0; last + 1];
        for (&round, totals) in rounds {
            if let Some(y) = ys.get_mut(round as usize) {
                *y = value(totals) as f64;
            }
        }
        if log_y {
            ys = positive(&ys);
        }

        if window > 1 {
            let smooth = rolling_mean(&ys, window);
            axes.y
                .unlabelled_line(&xs, ys, Stroke::new(color, 0.6).alpha(0.2));
            axes.y.line(&xs, smooth, Stroke::new(color, 1.8), name);
        } else {
            axes.y.line(&xs, ys, Stroke::new(color, 1.2), name);
        }
    }
    axes.titled_legend(Corner::UpperLeft, "Stratégie");

    Ok(Figure::new((12.0, 5.5), 1, vec![axes]).draw())
}
