//! Histogramme de la charge des nodes à la fin d'un round, tiré de `node_distribution`.

use crate::{
    distribution::NodeLoad,
    format::{fixed, human, thousands},
    plot::{
        Align, Axes, Axis, Canvas, Color, Corner, Figure, Format, Stroke, TextBox, linear_ticks,
    },
};

const BARS: Color = Color(0x4c, 0x72, 0xb0);

/// Une barre par node, dans l'ordre des `pnode_idx` : sa hauteur est le nombre d'objets stockés,
/// sa largeur le nombre de clés de l'arc qu'ils occupent sur le ring (`stored_keys`). Les barres
/// sont jointives : l'abscisse cumule les clés, et chaque graduation est placée au début de la
/// barre du node qu'elle nomme. Un node sans objet n'a pas de barre. `round`, s'il est connu, est
/// rappelé dans le titre ; l'échelle des ordonnées s'adapte au round.
pub fn node_histogram(nodes: &[NodeLoad], round: Option<u64>) -> Canvas {
    let n = nodes.len();
    let mut edges = Vec::with_capacity(n + 1);
    edges.push(0.0);
    for node in nodes {
        edges.push(edges[edges.len() - 1] + node.stored_keys as f64);
    }
    let keys = edges[n];

    // Une seule teinte : la plupart des barres sont plus fines qu'un pixel, deux teintes alternées
    // s'y mélangeraient (et scintilleraient d'une image à l'autre du time lapse)
    let heights: Vec<f64> = nodes
        .iter()
        .map(|node| {
            if node.stored_keys > 0 {
                node.total_count
            } else {
                0.0
            }
        })
        .collect();

    // Graduations : des pnode_idx ronds, au début de leur barre
    let candidates = linear_ticks((0.0, n.saturating_sub(1) as f64), 32);
    let ticks = candidates
        .iter()
        .filter(|&&v| v >= 0.0 && v.fract() == 0.0 && (v as usize) < n)
        .map(|&v| (edges[v as usize], nodes[v as usize].pnode_idx.to_string()))
        .collect();

    let mut axes = Axes::new(
        "",
        Axis::new(
            "pnode_idx  (largeur d'une barre = clés stockées par le node : max_key − min_key + 1)",
        )
        .limits(0.0, keys.max(1.0))
        .fixed_ticks(ticks),
        Axis::new("objets stockés (total_count)").format(Format::Human),
    );
    axes.y
        .bars(edges, heights, BARS, 1.0, Some("objets stockés par node"));

    let total: f64 = nodes.iter().map(|node| node.total_count).sum();
    let mean = total / n.max(1) as f64;
    let max = nodes
        .iter()
        .map(|node| node.total_count)
        .fold(0.0, f64::max);
    if total > 0.0 {
        axes.y.horizontal(
            mean,
            Stroke::new(Color::BLACK, 1.0).dashed(),
            format!("charge moyenne ({})", thousands(mean, 0, ' ')),
        );
    }
    axes.legend(Corner::UpperRight);

    let busy = nodes.iter().filter(|node| node.stored_keys > 0).count();
    axes.texts.push(TextBox {
        at: (0.01, 0.98),
        align: Align::Start,
        lines: vec![
            format!("{busy} nodes sur {n} stockent des objets"),
            format!(
                "{} objets sur {} clés",
                thousands(total, 0, ' '),
                human(keys)
            ),
            if mean > 0.0 {
                format!("max / moyenne = {}", fixed(max / mean, 2))
            } else {
                "max / moyenne : -".to_string()
            },
        ],
        size: 9.0,
        color: Color::BLACK,
        framed: true,
    });

    let title = match round {
        Some(round) => format!("Objets stockés par node, fin du round {round}"),
        None => "Objets stockés par node".to_string(),
    };
    Figure::new((11.0, 6.0), 1, vec![axes]).title(&title).draw()
}
