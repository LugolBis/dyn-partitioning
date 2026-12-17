//! Figures d'un run, tirées de `rounds.csv`. `window` est la taille des fenêtres glissantes.

use super::{
    AFTER, BEFORE, HOPS, IDEAL, INGEST, NO_MIGRATION, REBALANCE, RELOCATED, ROWS, TOTAL, TRIGGERED,
};
use crate::{
    format::{fixed, percent},
    plot::{
        Align, Axes, Axis, Canvas, Color, Corner, Figure, Fill, Format, Scale, Stroke, TextBox,
    },
    rounds::{MIN_IDEAL_LOAD, Round, column, optional_column},
    stats::{
        cumsum, extent, linspace, median, positive, ratio, rolling_mean, rolling_median,
        rolling_ratio, spearman,
    },
};

/// Épaisseur par défaut des courbes.
const LINE: f64 = 1.5;

fn human(label: &str) -> Axis {
    Axis::new(label).format(Format::Human)
}

fn triggered(rounds: &[Round]) -> Vec<&Round> {
    rounds.iter().filter(|r| r.triggered).collect()
}

/// Colonne d'une sélection de rounds.
fn select(rounds: &[&Round], get: impl Fn(&Round) -> f64) -> Vec<f64> {
    column(rounds.iter().copied(), get)
}

/// Rayon d'un point de surface `area` (en points²).
fn radius(area: f64) -> f64 {
    area.sqrt() / 2.0
}

/// Nuage de points translucide + médiane glissante (en nombre de points).
fn scatter_median(
    axes: &mut Axes,
    xs: &[f64],
    ys: &[f64],
    color: Color,
    label: &str,
    window: usize,
) {
    let ys = match axes.y.axis.scale {
        Scale::Linear => ys.to_vec(),
        Scale::Log => positive(ys),
    };
    let min_count = (window / 5).max(3).min(window);
    let medians = rolling_median(&ys, window, min_count);
    axes.y.points(xs, ys, radius(5.0), Fill::Solid(color), 0.22);
    axes.y.line(xs, medians, Stroke::new(color, 1.8), label);
}

/// Ingestion, fréquence de déclenchement et charge maximale dans le temps.
pub fn overview(rounds: &[Round], window: usize) -> Canvas {
    let x = column(rounds, |r| r.round);

    let mut ingestion = Axes::new("Charge d'ingestion", Axis::new(""), human("lignes / round"));
    let rows = column(rounds, |r| r.rows);
    let mean = rolling_mean(&rows, window);
    ingestion.y.area(&x, rows, ROWS, 0.15);
    ingestion.y.line(
        &x,
        mean,
        Stroke::new(ROWS, LINE),
        format!("lignes ingérées / round (moy. glissante {window})"),
    );
    ingestion.twin(human("objets stockés")).line(
        &x,
        column(rounds, |r| r.total_objects),
        Stroke::new(TOTAL, LINE).dashed(),
        "objets stockés (total)",
    );
    ingestion.legend(Corner::UpperLeft);

    let mut frequency = Axes::new(
        format!("Fréquence de déclenchement (fenêtre glissante de {window} rounds)"),
        Axis::new(""),
        Axis::new("rounds avec migration")
            .format(Format::Percent)
            .limits(0.0, 1.02),
    );
    let rate = rolling_mean(&column(rounds, |r| f64::from(r.triggered)), window);
    frequency
        .y
        .unlabelled_line(&x, rate, Stroke::new(TRIGGERED, LINE));

    let mut load = Axes::new(
        "Charge maximale d'un node",
        Axis::new("round"),
        human("objets sur le node le plus chargé"),
    );
    load.y.line(
        &x,
        column(rounds, |r| r.max_load_before),
        Stroke::new(BEFORE, 0.8).alpha(0.8),
        "charge max avant migration",
    );
    load.y.line(
        &x,
        column(rounds, |r| r.max_load_after),
        Stroke::new(AFTER, 1.0),
        "charge max après migration (fin de round)",
    );
    load.y.line(
        &x,
        column(rounds, |r| r.ideal_load),
        Stroke::new(IDEAL, 1.2).dashed(),
        "charge idéale = ⌈total_objects / N⌉",
    );
    load.legend(Corner::UpperLeft);

    Figure::new((12.0, 10.0), 1, vec![ingestion, frequency, load])
        .share_x()
        .title("Vue d'ensemble : ingestion, déclenchements et équilibrage")
        .draw()
}

/// Coût (objets relocalisés / hops) par migration, puis cumulé.
pub fn cost_per_round(rounds: &[Round], window: usize) -> Canvas {
    let t = triggered(rounds);

    let mut each = Axes::new(
        format!("Coût de chaque migration (points) et médiane glissante sur {window} migrations"),
        Axis::new(""),
        human("par migration (échelle log)").log(),
    );
    let x = select(&t, |r| r.round);
    scatter_median(
        &mut each,
        &x,
        &select(&t, |r| r.objects_relocated),
        RELOCATED,
        "objets relocalisés (changent de node)",
        window,
    );
    scatter_median(
        &mut each,
        &x,
        &select(&t, |r| r.objects_moved),
        HOPS,
        "coût en hops (objects_moved)",
        window,
    );
    each.legend(Corner::UpperLeft);

    let mut total = Axes::new(
        "Coût cumulé de la stratégie comparé au volume ingéré",
        Axis::new("round"),
        human("cumul (échelle log)").log(),
    );
    let x = column(rounds, |r| r.round);
    let cumulated = |get: fn(&Round) -> f64| positive(&cumsum(&column(rounds, get)));
    total.y.line(
        &x,
        cumulated(|r| r.rows),
        Stroke::new(TOTAL, LINE).dashed(),
        "lignes ingérées (cumul)",
    );
    total.y.line(
        &x,
        cumulated(|r| r.objects_relocated),
        Stroke::new(RELOCATED, LINE),
        "objets relocalisés (cumul)",
    );
    total.y.line(
        &x,
        cumulated(|r| r.objects_moved),
        Stroke::new(HOPS, LINE),
        "hops (cumul)",
    );
    total.legend(Corner::UpperLeft);

    Figure::new((12.0, 9.0), 1, vec![each, total])
        .share_x()
        .title("Coût des migrations dans le temps")
        .draw()
}

/// Amplification d'écriture : combien de fois chaque ligne ingérée est déplacée.
pub fn amplification(rounds: &[Round], window: usize) -> Canvas {
    let mut axes = Axes::new(
        "Amplification d'écriture induite par les migrations",
        Axis::new("round"),
        human("facteur d'amplification (échelle log)").log(),
    );
    let x = column(rounds, |r| r.round);
    let rows = column(rounds, |r| r.rows);
    let total_rows = cumsum(&rows);

    for (values, color, name) in [
        (
            column(rounds, |r| r.objects_relocated),
            RELOCATED,
            "objets relocalisés",
        ),
        (column(rounds, |r| r.objects_moved), HOPS, "hops"),
    ] {
        let cumulated: Vec<f64> = cumsum(&values)
            .iter()
            .zip(&total_rows)
            .map(|(&moved, &rows)| ratio(moved, rows))
            .collect();
        axes.y.line(
            &x,
            positive(&rolling_ratio(&values, &rows, window)),
            Stroke::new(color, 1.4),
            format!("{name} / ligne ingérée (fenêtre {window} rounds)"),
        );
        axes.y.line(
            &x,
            positive(&cumulated),
            Stroke::new(color, 1.8).dashed(),
            format!("{name} / ligne ingérée (cumulé)"),
        );
    }
    axes.y.horizontal(
        1.0,
        Stroke::new(IDEAL, 0.9).dotted(),
        "1 déplacement par ligne ingérée",
    );
    axes.legend_at(Corner::LowerRight, (1.0, 0.08));

    Figure::new((12.0, 5.5), 1, vec![axes]).draw()
}

/// Ampleur d'une migration : part du jeu de données, part des bornes, hops, taille du lot.
pub fn magnitude(rounds: &[Round], window: usize) -> Canvas {
    let t = triggered(rounds);
    let x = select(&t, |r| r.round);

    let mut share = Axes::new(
        "Part du jeu de données relocalisée par migration",
        Axis::new("round"),
        Axis::new("objets relocalisés / total_objects")
            .format(Format::Percent)
            .limits(0.0, 1.05),
    );
    scatter_median(
        &mut share,
        &x,
        &select(&t, |r| r.reloc_frac),
        RELOCATED,
        "médiane glissante",
        window,
    );
    share.legend(Corner::UpperRight);

    // Les migrations touchent presque toujours plus de 90 % des bornes : ne tracer que cette zone
    const MIN_CUTS: f64 = 90.0;
    let mut cuts = Axes::new(
        "Part des bornes déplacées à chaque migration",
        Axis::new("% des bornes modifiées  (migrations / (N−1))"),
        Axis::new("nombre de migrations"),
    );
    let percents = select(&t, |r| r.cuts_frac * 100.0);
    cuts.y.histogram(
        &percents,
        &linspace(MIN_CUTS, 100.0, 41),
        TRIGGERED,
        0.85,
        None,
    );
    let median_cuts = median(&percents);
    cuts.y.vertical(
        median_cuts,
        Stroke::new(Color::BLACK, 1.0).dashed(),
        format!("médiane {} %", fixed(median_cuts, 1)),
    );
    let below = percents.iter().filter(|&&v| v < MIN_CUTS).count();
    if below > 0 {
        cuts.texts.push(TextBox {
            at: (0.02, 0.95),
            align: Align::Start,
            lines: vec![format!(
                "{below} migrations < {MIN_CUTS} % (hors graphique)"
            )],
            size: 8.0,
            color: Color::BLACK,
            framed: false,
        });
    }
    cuts.legend_at(Corner::UpperLeft, (0.0, 0.9));

    let mut distance = Axes::new(
        "Distance moyenne parcourue par objet relocalisé",
        Axis::new("round"),
        human("hops par objet relocalisé (log)").log(),
    );
    scatter_median(
        &mut distance,
        &x,
        &select(&t, |r| r.hops_per_obj),
        HOPS,
        "médiane glissante",
        window,
    );
    distance.legend(Corner::UpperRight);

    let mut volume = Axes::new(
        "Coût d'une migration vs volume ingéré",
        human("lignes ingérées pendant le round (log)").log(),
        human("objets relocalisés (log)").log(),
    );
    let moving: Vec<&Round> = t
        .iter()
        .copied()
        .filter(|r| r.rows > 0.0 && r.objects_relocated > 0.0)
        .collect();
    let rows = select(&moving, |r| r.rows);
    volume.y.points(
        &rows,
        select(&moving, |r| r.objects_relocated),
        radius(7.0),
        Fill::Mapped(select(&moving, |r| r.round)),
        0.5,
    );
    if let Some((lo, hi)) = extent(rows.iter().copied()) {
        volume.y.line(
            &[lo, hi],
            vec![lo, hi],
            Stroke::new(IDEAL, 1.0).dashed(),
            "y = x (1 déplacement par ligne)",
        );
    }
    volume.legend(Corner::UpperLeft);
    volume.colorbar("round");

    Figure::new((14.0, 9.0), 2, vec![share, cuts, distance, volume])
        .title("Ampleur des migrations (rounds déclenchés uniquement)")
        .draw()
}

/// Bénéfice (équilibrage) rapporté au coût (objets relocalisés).
pub fn benefit(rounds: &[Round], window: usize) -> Canvas {
    let t = triggered(rounds);
    let steady: Vec<&Round> = t.iter().copied().filter(|r| r.is_steady()).collect();

    let mut x_axis =
        Axis::new("déséquilibre avant migration = charge max / charge idéale (log)").log();
    x_axis.minor_labels = &[1.2, 1.5, 2.0, 3.0, 5.0];
    let mut severity = Axes::new(
        format!("Coût vs gravité du déséquilibre (charge idéale ≥ {MIN_IDEAL_LOAD})"),
        x_axis,
        Axis::new("part du jeu de données relocalisée (log)")
            .log()
            .format(Format::Percent),
    );
    severity.y.points(
        &select(&steady, |r| r.imb_before),
        select(&steady, |r| r.reloc_frac),
        radius(8.0),
        Fill::Mapped(select(&steady, |r| r.round)),
        0.55,
    );
    severity.colorbar("round");

    let mut unit_cost = Axes::new(
        "Coût par unité de réduction de la charge maximale",
        Axis::new("round"),
        human("objets relocalisés par objet de charge max retiré (log)").log(),
    );
    scatter_median(
        &mut unit_cost,
        &select(&t, |r| r.round),
        &select(&t, Round::cost_per_gain),
        RELOCATED,
        "médiane glissante",
        window,
    );
    unit_cost.legend(Corner::UpperLeft);

    // Zone utile ; les valeurs au-delà sont comptées mais pas tracées
    const MAX_IMBALANCE: f64 = 1.5;
    let (with, without): (Vec<&Round>, Vec<&Round>) = rounds
        .iter()
        .filter(|r| r.is_steady() && r.rows > 0.0)
        .partition(|r| r.triggered);
    let edges = linspace(1.0, MAX_IMBALANCE, 76);
    let before = select(&with, |r| r.imb_before);
    let mut imbalance = Axes::new(
        "Déséquilibre avant / après migration",
        Axis::new("charge max / charge idéale").limits(1.0, MAX_IMBALANCE),
        Axis::new("nombre de rounds (log)")
            .log()
            .format(Format::PowerOfTen),
    );
    for (values, color, label) in [
        (
            &select(&without, |r| r.imb_before),
            NO_MIGRATION,
            "sans migration (avant = après)",
        ),
        (&before, BEFORE, "avec migration : avant"),
        (
            &select(&with, |r| r.imb_after),
            AFTER,
            "avec migration : après",
        ),
    ] {
        imbalance
            .y
            .histogram(values, &edges, color, 0.6, Some(label));
    }
    let over = before.iter().filter(|&&v| v > MAX_IMBALANCE).count();
    if over > 0 {
        let share = percent(over as f64 / with.len() as f64, 0);
        imbalance.texts.push(TextBox {
            at: (0.98, 0.67),
            align: Align::End,
            lines: vec![
                format!("{over} migrations sur {} ({share}) partaient", with.len()),
                format!("d'un déséquilibre > {MAX_IMBALANCE} (non tracées)"),
            ],
            size: 8.0,
            color: BEFORE,
            framed: false,
        });
    }
    imbalance.legend(Corner::UpperRight);

    Figure::new((19.0, 5.8), 3, vec![severity, unit_cost, imbalance])
        .title("Bénéfice d'équilibrage rapporté au coût de migration")
        .draw()
}

/// Coût en temps de calcul/exécution de la migration, `None` si `rebalance_ms` n'est pas mesuré.
pub fn time(rounds: &[Round], window: usize) -> Option<Canvas> {
    let rebalance = optional_column(rounds, |r| r.rebalance_ms)?;

    let mut average = Axes::new(
        "Temps de rééquilibrage vs temps d'ingestion",
        Axis::new("round"),
        human(&format!("ms par round (moyenne glissante {window}, log)")).log(),
    );
    let x = column(rounds, |r| r.round);
    average.y.line(
        &x,
        positive(&rolling_mean(&rebalance, window)),
        Stroke::new(REBALANCE, LINE),
        "rebalance_ms",
    );
    if let Some(ingest) = optional_column(rounds, |r| r.ingest_ms) {
        average.y.line(
            &x,
            positive(&rolling_mean(&ingest, window)),
            Stroke::new(INGEST, LINE),
            "ingest_ms",
        );
    }
    average.legend(Corner::UpperLeft);

    let rebalance_ms = |r: &Round| r.rebalance_ms.unwrap_or(f64::NAN);
    let timed: Vec<&Round> = rounds
        .iter()
        .filter(|r| r.triggered && rebalance_ms(r) > 0.0 && r.objects_relocated > 0.0)
        .collect();
    let relocated = select(&timed, |r| r.objects_relocated);
    let durations = select(&timed, rebalance_ms);
    let rho_relocated = spearman(&relocated, &durations);
    let rho_total = spearman(&select(&timed, |r| r.total_objects), &durations);
    let mut duration = Axes::new(
        "Durée d'une migration vs objets relocalisés",
        human("objets relocalisés (log)").log(),
        human("rebalance_ms (log)").log(),
    );
    duration.y.points(
        &relocated,
        durations,
        radius(8.0),
        Fill::Mapped(select(&timed, |r| r.round)),
        0.5,
    );
    duration.texts.push(TextBox {
        at: (0.03, 0.96),
        align: Align::Start,
        lines: vec![
            "Spearman avec rebalance_ms :".to_string(),
            format!("  objets relocalisés : {}", fixed(rho_relocated, 2)),
            format!("  total_objects (taille du DHT) : {}", fixed(rho_total, 2)),
        ],
        size: 9.0,
        color: Color::BLACK,
        framed: true,
    });
    duration.colorbar("round");

    let figure = Figure::new((15.0, 5.8), 2, vec![average, duration]);
    Some(figure.title("Coût en temps des migrations").draw())
}
