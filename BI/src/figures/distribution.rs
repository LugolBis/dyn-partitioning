//! Diagramme circulaire creux de la charge par node, tiré de `node_distribution.csv`.

use std::{
    f64::consts::{FRAC_PI_2, TAU},
    path::Path,
};

use anyhow::{Context, Result, anyhow, bail};

use crate::{
    format::{fixed, human, thousands},
    plot::{
        Align, Canvas, Color, ColorBar, Corner, Format, Handle, Legend, Rect, Stroke,
        draw_colorbar, draw_legend, linear_ticks, viridis,
    },
    stats::{extent, sum},
};

/// Objets stockés par un node physique.
#[derive(Debug, Clone, Copy)]
pub struct NodeLoad {
    pub pnode_idx: u64,
    pub total_count: f64,
}

/// Lit `node_distribution.csv`, trié par `pnode_idx`.
pub fn load_distribution(path: &Path) -> Result<Vec<NodeLoad>> {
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

/// Repère polaire : angle nul en haut, sens horaire, l'origine des rayons étant au bord du trou.
struct Polar {
    center: (f64, f64),
    /// Rayon du trou et rayon extérieur.
    hole: f64,
    outer: f64,
    max_value: f64,
}

impl Polar {
    fn radius(&self, value: f64) -> f64 {
        self.hole + (self.outer - self.hole) * value / self.max_value
    }

    fn at(&self, angle: f64, radius: f64) -> (f64, f64) {
        let (sin, cos) = (angle - FRAC_PI_2).sin_cos();
        (self.center.0 + radius * cos, self.center.1 + radius * sin)
    }

    /// Secteur compris entre le bord du trou et `value`.
    fn sector(&self, canvas: &mut Canvas, from: f64, to: f64, value: f64, color: Color) {
        const MAX_STEP: f64 = TAU / 180.0;
        let steps = ((to - from) / MAX_STEP).ceil().max(1.0) as usize;
        let angle = |i: usize| from + (to - from) * i as f64 / steps as f64;

        let inner = (0..=steps).map(|i| self.at(angle(i), self.hole));
        let outer = (0..=steps)
            .rev()
            .map(|i| self.at(angle(i), self.radius(value)));
        let points: String = inner
            .chain(outer)
            .map(|(x, y)| format!("{x:.3},{y:.3} "))
            .collect();
        canvas.push(format_args!(
            r#"<polygon points="{}" fill="{color}"/>"#,
            points.trim_end()
        ));
    }

    fn circle(&self, canvas: &mut Canvas, radius: f64, stroke: &Stroke) {
        let (x, y) = self.center;
        canvas.push(format_args!(
            r#"<circle cx="{x:.2}" cy="{y:.2}" r="{radius:.2}" {stroke}/>"#
        ));
    }
}

/// Un secteur par node, de même angle. Le bord extérieur s'éloigne du centre proportionnellement au
/// nombre d'objets stockés ; la couleur suit la même valeur. Un cercle pointillé marque la charge
/// moyenne. `nodes` n'est pas vide.
pub fn node_distribution(nodes: &[NodeLoad]) -> Canvas {
    const SIZE: (f64, f64) = (8.5 * 72.0, 8.0 * 72.0);
    /// Rayon du trou, en fraction du rayon total.
    const HOLE: f64 = 0.35;
    const OUTER: f64 = 206.0;
    /// Nombre maximal d'indices affichés autour du cercle.
    const MAX_LABELS: usize = 12;
    const LABEL_GRAY: Color = Color::gray(0x55);

    let counts: Vec<f64> = nodes.iter().map(|node| node.total_count).collect();
    let n = nodes.len();
    let total = sum(&counts);
    let mean = total / n as f64;
    let (min, max) = extent(counts.iter().copied()).unwrap_or((0.0, 0.0));

    let polar = Polar {
        center: (266.0, 288.0),
        hole: HOLE * OUTER,
        outer: OUTER,
        max_value: (max * 1.05).max(f64::MIN_POSITIVE),
    };
    let width = TAU / n as f64;
    let mut canvas = Canvas::new(SIZE.0, SIZE.1);

    // Sans anticrénelage : plusieurs secteurs partagent un pixel et leurs bords se délaveraient.
    // Chaque secteur déborde un peu sur le suivant, qui le recouvre, pour ne pas laisser de trous
    let overlap = (0.15 / OUTER).min(width);
    canvas.push(format_args!(r#"<g shape-rendering="crispEdges">"#));
    for (i, &count) in counts.iter().enumerate() {
        if count > 0.0 {
            let color = viridis(if max > min {
                (count - min) / (max - min)
            } else {
                0.0
            });
            let from = i as f64 * width;
            polar.sector(
                &mut canvas,
                from,
                (from + width + overlap).min(TAU),
                count,
                color,
            );
        }
    }
    canvas.push(format_args!("</g>"));

    // Graduations radiales, entre deux étiquettes d'angle pour ne pas les recouvrir
    let label_angle = TAU / (2 * MAX_LABELS) as f64;
    for value in linear_ticks((0.0, polar.max_value), 9) {
        let radius = polar.radius(value);
        if value > 0.0 {
            let grid = Stroke::new(Color::gray(0xb0), 0.8).alpha(0.3);
            polar.circle(&mut canvas, radius, &grid);
        }
        let (x, y) = polar.at(label_angle, radius);
        canvas.text(
            (x + 2.0, y - 1.0),
            &human(value),
            8.0,
            Align::Middle,
            LABEL_GRAY,
        );
    }
    polar.circle(
        &mut canvas,
        polar.hole,
        &Stroke::new(Color::gray(0x99), 0.8),
    );
    let mean_stroke = Stroke::new(Color::BLACK, 1.0).dashed();
    polar.circle(&mut canvas, polar.radius(mean), &mean_stroke);

    // Indices des nodes, au milieu de leur secteur
    for (i, node) in nodes
        .iter()
        .enumerate()
        .step_by(n.div_ceil(MAX_LABELS).max(1))
    {
        let (x, y) = polar.at((i as f64 + 0.5) * width, OUTER + 18.0);
        canvas.text(
            (x, y + 3.6),
            &node.pnode_idx.to_string(),
            10.0,
            Align::Middle,
            Color::BLACK,
        );
    }

    let summary = [
        format!("{n} nodes"),
        format!("{} objets", thousands(total, 0, ' ')),
        format!("max / moyenne = {}", fixed(max / mean, 2)),
    ];
    for (i, line) in summary.iter().enumerate() {
        let baseline = polar.center.1 + 4.0 + (i as f64 - 1.0) * 13.0;
        canvas.text(
            (polar.center.0, baseline),
            line,
            11.0,
            Align::Middle,
            Color::BLACK,
        );
    }
    for (i, line) in [
        "Objets stockés par node physique",
        "(angle = pnode_idx, épaisseur = total_count)",
    ]
    .iter()
    .enumerate()
    {
        let baseline = 20.0 + i as f64 * 13.5;
        canvas.text(
            (polar.center.0, baseline),
            line,
            11.0,
            Align::Middle,
            Color::BLACK,
        );
    }

    let legend = Legend {
        corner: Corner::LowerLeft,
        anchor: (0.0, 0.0),
        title: None,
        entries: vec![(
            Handle::Line(mean_stroke),
            format!("charge moyenne ({})", thousands(mean, 0, ' ')),
        )],
        framed: false,
    };
    let page = Rect {
        x: 0.0,
        y: 0.0,
        w: SIZE.0,
        h: SIZE.1,
    };
    draw_legend(&mut canvas, &legend, page);

    let colorbar = ColorBar {
        range: (min, max),
        alpha: 1.0,
        label: "objets stockés (total_count)",
        format: Format::Plain,
    };
    let height = 1.85 * OUTER;
    let bar = Rect {
        x: 530.0,
        y: polar.center.1 - height / 2.0,
        w: 19.0,
        h: height,
    };
    draw_colorbar(&mut canvas, &colorbar, bar);
    canvas
}
