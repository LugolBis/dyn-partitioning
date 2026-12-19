//! Contenu d'un repère : les séries tracées, leur légende et leur barre de couleur.

use crate::{
    plot::{Align, Axis, Color, Scale, Stroke, viridis},
    stats::extent,
};

#[derive(Debug, Clone)]
pub enum Fill {
    Solid(Color),
    /// Une valeur par point, de la plus petite à la plus grande dans la palette viridis.
    Mapped(Vec<f64>),
}

impl Fill {
    /// Couleur du i-ème point.
    pub(super) fn color(&self) -> impl Fn(usize) -> Color {
        let range = match self {
            Self::Solid(_) => None,
            Self::Mapped(values) => extent(values.iter().copied()),
        };
        move |i| match (self, range) {
            (Self::Solid(color), _) => *color,
            (Self::Mapped(values), Some((lo, hi))) if hi > lo => {
                viridis((values[i] - lo) / (hi - lo))
            }
            (Self::Mapped(_), _) => viridis(0.0),
        }
    }
}

#[derive(Debug, Clone)]
pub(super) enum Mark {
    Line {
        xs: Vec<f64>,
        ys: Vec<f64>,
        stroke: Stroke,
    },
    /// Aire en escalier entre 0 et `ys`, les marches étant centrées sur `xs`.
    Area {
        xs: Vec<f64>,
        ys: Vec<f64>,
        color: Color,
        alpha: f64,
    },
    Points {
        xs: Vec<f64>,
        ys: Vec<f64>,
        radius: f64,
        fill: Fill,
        alpha: f64,
    },
    /// Barres entre des bords consécutifs.
    Bars {
        edges: Vec<f64>,
        heights: Vec<f64>,
        color: Color,
        alpha: f64,
    },
    Horizontal {
        y: f64,
        stroke: Stroke,
    },
    Vertical {
        x: f64,
        stroke: Stroke,
    },
}

/// Symbole d'une entrée de légende.
#[derive(Debug, Clone, Copy)]
pub enum Handle {
    Line(Stroke),
    Patch(Color, f64),
}

#[derive(Debug, Clone)]
pub(super) struct Series {
    pub mark: Mark,
    pub label: Option<String>,
}

impl Series {
    fn handle(&self) -> Handle {
        match &self.mark {
            Mark::Line { stroke, .. }
            | Mark::Horizontal { stroke, .. }
            | Mark::Vertical { stroke, .. } => Handle::Line(*stroke),
            Mark::Area { color, alpha, .. } | Mark::Bars { color, alpha, .. } => {
                Handle::Patch(*color, *alpha)
            }
            Mark::Points { fill, alpha, .. } => Handle::Patch(fill.color()(0), *alpha),
        }
    }
}

/// Séries partageant un même axe des ordonnées.
#[derive(Debug, Clone)]
pub struct Layer {
    pub axis: Axis,
    pub(super) series: Vec<Series>,
}

impl Layer {
    fn new(axis: Axis) -> Self {
        Self {
            axis,
            series: Vec::new(),
        }
    }

    fn push(&mut self, mark: Mark, label: Option<String>) {
        self.series.push(Series { mark, label });
    }

    pub fn line(&mut self, xs: &[f64], ys: Vec<f64>, stroke: Stroke, label: impl Into<String>) {
        let xs = xs.to_vec();
        self.push(Mark::Line { xs, ys, stroke }, Some(label.into()));
    }

    /// Ligne absente de la légende.
    pub fn unlabelled_line(&mut self, xs: &[f64], ys: Vec<f64>, stroke: Stroke) {
        let xs = xs.to_vec();
        self.push(Mark::Line { xs, ys, stroke }, None);
    }

    pub fn area(&mut self, xs: &[f64], ys: Vec<f64>, color: Color, alpha: f64) {
        let xs = xs.to_vec();
        self.push(
            Mark::Area {
                xs,
                ys,
                color,
                alpha,
            },
            None,
        );
    }

    pub fn points(&mut self, xs: &[f64], ys: Vec<f64>, radius: f64, fill: Fill, alpha: f64) {
        let xs = xs.to_vec();
        self.push(
            Mark::Points {
                xs,
                ys,
                radius,
                fill,
                alpha,
            },
            None,
        );
    }

    /// Barres de hauteurs `heights` entre des bords consécutifs : `edges` a une valeur de plus.
    /// Les barres de hauteur nulle ne sont pas tracées.
    pub fn bars(
        &mut self,
        edges: Vec<f64>,
        heights: Vec<f64>,
        color: Color,
        alpha: f64,
        label: Option<&str>,
    ) {
        debug_assert_eq!(edges.len(), heights.len() + 1);
        self.push(
            Mark::Bars {
                edges,
                heights,
                color,
                alpha,
            },
            label.map(str::to_string),
        );
    }

    /// Histogramme de `values` sur les intervalles délimités par `edges`.
    pub fn histogram(
        &mut self,
        values: &[f64],
        edges: &[f64],
        color: Color,
        alpha: f64,
        label: Option<&str>,
    ) {
        let heights = crate::stats::histogram(values, edges)
            .into_iter()
            .map(|count| count as f64)
            .collect();
        self.push(
            Mark::Bars {
                edges: edges.to_vec(),
                heights,
                color,
                alpha,
            },
            label.map(str::to_string),
        );
    }

    pub fn horizontal(&mut self, y: f64, stroke: Stroke, label: impl Into<String>) {
        self.push(Mark::Horizontal { y, stroke }, Some(label.into()));
    }

    pub fn vertical(&mut self, x: f64, stroke: Stroke, label: impl Into<String>) {
        self.push(Mark::Vertical { x, stroke }, Some(label.into()));
    }

    /// Étendue des données en abscisse puis en ordonnée, limitée aux points traçables.
    fn extents(&self, x_scale: Scale) -> [Option<(f64, f64)>; 2] {
        let y_scale = self.axis.scale;
        let (mut xs, mut ys) = (Vec::new(), Vec::new());
        let mut add_points = |px: &[f64], py: &[f64]| {
            for (&x, &y) in px.iter().zip(py) {
                if x_scale.forward(x).is_finite() && y_scale.forward(y).is_finite() {
                    xs.push(x);
                    ys.push(y);
                }
            }
        };
        let mut baseline = false;
        for series in &self.series {
            match &series.mark {
                Mark::Line { xs, ys, .. } | Mark::Points { xs, ys, .. } => add_points(xs, ys),
                Mark::Area { xs, ys, .. } => {
                    add_points(xs, ys);
                    baseline = true;
                }
                Mark::Bars { edges, heights, .. } => {
                    add_points(edges, heights);
                    add_points(&edges[1..], heights);
                    baseline = true;
                }
                Mark::Horizontal { .. } | Mark::Vertical { .. } => {}
            }
        }
        for series in &self.series {
            match series.mark {
                Mark::Horizontal { y, .. } if y_scale.forward(y).is_finite() => ys.push(y),
                Mark::Vertical { x, .. } if x_scale.forward(x).is_finite() => xs.push(x),
                _ => {}
            }
        }
        if baseline && y_scale == Scale::Linear {
            ys.push(0.0);
        }
        [extent(xs), extent(ys)]
    }

    pub(super) fn x_extent(&self, x_scale: Scale) -> Option<(f64, f64)> {
        self.extents(x_scale)[0]
    }

    pub(super) fn y_limits(&self, x_scale: Scale) -> (f64, f64) {
        let has_bars = self
            .series
            .iter()
            .any(|s| matches!(s.mark, Mark::Bars { .. }));
        self.axis.resolve_limits(self.extents(x_scale)[1], has_bars)
    }
}

/// Coin d'une légende, et coin du repère où elle est placée par défaut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Corner {
    UpperLeft,
    UpperRight,
    LowerLeft,
    LowerRight,
}

impl Corner {
    pub(super) fn is_right(self) -> bool {
        matches!(self, Self::UpperRight | Self::LowerRight)
    }

    pub(super) fn is_lower(self) -> bool {
        matches!(self, Self::LowerLeft | Self::LowerRight)
    }
}

#[derive(Debug, Clone)]
pub struct Legend {
    pub corner: Corner,
    /// Position du coin, en fraction du repère (origine en bas à gauche).
    pub anchor: (f64, f64),
    pub title: Option<String>,
    pub entries: Vec<(Handle, String)>,
    pub framed: bool,
}

/// Texte libre ; `at` est la position du haut du texte, en fraction du repère.
#[derive(Debug, Clone)]
pub struct TextBox {
    pub at: (f64, f64),
    pub align: Align,
    pub lines: Vec<String>,
    pub size: f64,
    pub color: Color,
    pub framed: bool,
}

/// Un repère.
#[derive(Debug, Clone)]
pub struct Axes {
    pub title: String,
    pub x: Axis,
    pub y: Layer,
    /// Second axe des ordonnées, à droite.
    pub y2: Option<Layer>,
    pub texts: Vec<TextBox>,
    pub(super) legend: Option<(Corner, (f64, f64), Option<String>)>,
    pub(super) colorbar: Option<String>,
}

impl Axes {
    pub fn new(title: impl Into<String>, x: Axis, y: Axis) -> Self {
        Self {
            title: title.into(),
            x,
            y: Layer::new(y),
            y2: None,
            texts: Vec::new(),
            legend: None,
            colorbar: None,
        }
    }

    /// Ajoute un second axe des ordonnées à droite.
    pub fn twin(&mut self, axis: Axis) -> &mut Layer {
        self.y2.insert(Layer::new(axis))
    }

    pub fn legend(&mut self, corner: Corner) {
        let x = if corner.is_right() { 1.0 } else { 0.0 };
        let y = if corner.is_lower() { 0.0 } else { 1.0 };
        self.legend_at(corner, (x, y));
    }

    /// Légende dont le coin `corner` est en `anchor` (fraction du repère).
    pub fn legend_at(&mut self, corner: Corner, anchor: (f64, f64)) {
        self.legend = Some((corner, anchor, None));
    }

    pub fn titled_legend(&mut self, corner: Corner, title: &str) {
        self.legend(corner);
        if let Some((_, _, legend_title)) = &mut self.legend {
            *legend_title = Some(title.to_string());
        }
    }

    /// Barre de couleur des points tracés avec `Fill::Mapped`.
    pub fn colorbar(&mut self, label: &str) {
        self.colorbar = Some(label.to_string());
    }

    pub(super) fn layers(&self) -> impl Iterator<Item = &Layer> {
        std::iter::once(&self.y).chain(&self.y2)
    }

    pub(super) fn build_legend(&self) -> Option<Legend> {
        let (corner, anchor, title) = self.legend.clone()?;
        let entries: Vec<_> = self
            .layers()
            .flat_map(|layer| &layer.series)
            .filter_map(|series| Some((series.handle(), series.label.clone()?)))
            .collect();
        (!entries.is_empty()).then_some(Legend {
            corner,
            anchor,
            title,
            entries,
            framed: true,
        })
    }

    /// Étendue des valeurs colorées et opacité des points.
    pub(super) fn color_range(&self) -> Option<((f64, f64), f64)> {
        self.layers()
            .flat_map(|layer| &layer.series)
            .find_map(|series| match &series.mark {
                Mark::Points {
                    fill: Fill::Mapped(values),
                    alpha,
                    ..
                } => Some((extent(values.iter().copied())?, *alpha)),
                _ => None,
            })
    }
}
