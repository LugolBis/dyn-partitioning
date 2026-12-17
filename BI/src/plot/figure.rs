//! Disposition des repères dans une figure et dessin.

use crate::{
    plot::{
        Align, Axes, Axis, Canvas, Color, Format, Scale, Stroke,
        axes::{Handle, Layer, Legend, Mark},
        axis::{Ticks, linear_ticks},
        text_width, viridis,
    },
    stats::extent,
};

const TICK_SIZE: f64 = 10.0;
const LABEL_SIZE: f64 = 10.0;
const TITLE_SIZE: f64 = 11.0;
const FIGURE_TITLE_SIZE: f64 = 14.0;
const LEGEND_SIZE: f64 = 9.0;
const LEGEND_TITLE_SIZE: f64 = 10.0;

/// Hauteur d'une ligne de texte et hauteur des chiffres, en fraction du corps.
const LINE_HEIGHT: f64 = 1.17;
const DIGIT_HEIGHT: f64 = 0.73;

const PAD: f64 = 4.0;
const MAJOR_TICK: f64 = 3.5;
const MINOR_TICK: f64 = 2.0;
/// Distance entre le repère et ses étiquettes.
const TICK_OFFSET: f64 = 2.0 * MAJOR_TICK;
const COLORBAR_GAP: f64 = 16.0;

const SPINE: Stroke = Stroke::new(Color::BLACK, 0.8);
const MINOR_SPINE: Stroke = Stroke::new(Color::BLACK, 0.6);
const GRID: Stroke = Stroke::new(Color::gray(0xb0), 0.8).alpha(0.3);

/// Rectangle du canevas, `(x, y)` étant le coin supérieur gauche.
#[derive(Debug, Clone, Copy)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    fn right(&self) -> f64 {
        self.x + self.w
    }

    fn bottom(&self) -> f64 {
        self.y + self.h
    }

    /// Point en fraction du rectangle, origine en bas à gauche.
    fn at(&self, (fx, fy): (f64, f64)) -> (f64, f64) {
        (self.x + fx * self.w, self.bottom() - fy * self.h)
    }
}

/// Place réservée autour d'un repère.
#[derive(Debug, Clone, Copy, Default)]
struct Margins {
    left: f64,
    right: f64,
    top: f64,
    bottom: f64,
}

/// Projection d'un axe sur un segment du canevas.
#[derive(Debug, Clone, Copy)]
struct Projection {
    scale: Scale,
    lo: f64,
    hi: f64,
    from: f64,
    to: f64,
}

impl Projection {
    fn new(scale: Scale, (lo, hi): (f64, f64), from: f64, to: f64) -> Self {
        Self {
            scale,
            lo: scale.forward(lo),
            hi: scale.forward(hi),
            from,
            to,
        }
    }

    fn map(&self, v: f64) -> f64 {
        let t = (self.scale.forward(v) - self.lo) / (self.hi - self.lo);
        self.from + t * (self.to - self.from)
    }

    /// Comme `map`, mais une valeur <= 0 en échelle log est rejetée sous le repère.
    fn map_base(&self, v: f64) -> f64 {
        let mapped = self.map(v);
        if mapped.is_nan() {
            self.from + (self.from - self.to).signum() * 10.0
        } else {
            mapped
        }
    }
}

/// Nombre maximal d'intervalles entre graduations sur `length` points.
fn max_intervals(axis: &Axis, length: f64, spacing: f64) -> usize {
    let fitting = (length / spacing).floor().max(1.0) as usize;
    match axis.scale {
        Scale::Linear => fitting.min(9),
        Scale::Log => fitting,
    }
}

fn widest(ticks: &Ticks) -> f64 {
    ticks
        .major
        .iter()
        .chain(&ticks.minor)
        .map(|(_, label)| text_width(label, TICK_SIZE))
        .fold(0.0, f64::max)
}

/// Limites et graduations d'un repère pour une taille donnée.
struct Resolved {
    x: ((f64, f64), Ticks),
    /// Un élément par axe des ordonnées.
    ys: Vec<((f64, f64), Ticks)>,
    margins: Margins,
}

/// Grille de repères de même taille.
pub struct Figure {
    /// Largeur et hauteur en pouces.
    size: (f64, f64),
    columns: usize,
    title: Option<String>,
    /// Les repères d'une colonne partagent leur axe des abscisses, étiqueté en bas seulement.
    share_x: bool,
    axes: Vec<Axes>,
}

impl Figure {
    /// `axes` est donné ligne par ligne.
    pub fn new(size: (f64, f64), columns: usize, axes: Vec<Axes>) -> Self {
        assert!(!axes.is_empty() && axes.len().is_multiple_of(columns));
        Self {
            size,
            columns,
            title: None,
            share_x: false,
            axes,
        }
    }

    pub fn title(mut self, title: &str) -> Self {
        self.title = Some(title.to_string());
        self
    }

    pub fn share_x(mut self) -> Self {
        self.share_x = true;
        self
    }

    fn is_last_row(&self, index: usize) -> bool {
        index + self.columns >= self.axes.len()
    }

    fn x_limits(&self, index: usize) -> (f64, f64) {
        let axes = &self.axes[index];
        let sharing = self.axes.iter().enumerate().filter(|(i, _)| {
            *i == index || (self.share_x && i % self.columns == index % self.columns)
        });
        let extents = sharing
            .flat_map(|(_, other)| other.layers())
            .filter_map(|layer| layer.x_extent(axes.x.scale));
        let merged = extent(extents.flat_map(|(lo, hi)| [lo, hi]));
        axes.x.resolve_limits(merged, false)
    }

    /// Graduations et marges du repère `index` si sa zone de tracé mesure `w` × `h`.
    fn resolve(&self, index: usize, w: f64, h: f64) -> Resolved {
        let axes = &self.axes[index];
        let x_limits = self.x_limits(index);
        let x_ticks = axes
            .x
            .ticks(x_limits, max_intervals(&axes.x, w, 3.0 * TICK_SIZE));
        let ys: Vec<_> = axes
            .layers()
            .map(|layer| {
                let limits = layer.y_limits(axes.x.scale);
                let intervals = max_intervals(&layer.axis, h, 2.0 * TICK_SIZE);
                (limits, layer.axis.ticks(limits, intervals))
            })
            .collect();

        let label_space = PAD + LABEL_SIZE * LINE_HEIGHT;
        let left = TICK_OFFSET + widest(&ys[0].1) + label_space;
        let right = if let Some((_, ticks)) = ys.get(1) {
            TICK_OFFSET + widest(ticks) + label_space
        } else if let (Some(_), Some((range, _))) = (&axes.colorbar, axes.color_range()) {
            let ticks = colorbar_ticks(range, h, Format::Plain);
            COLORBAR_GAP + colorbar_width(h) + TICK_OFFSET + widest(&ticks) + label_space
        } else {
            widest(&x_ticks) / 2.0
        };
        let top = if axes.title.is_empty() {
            0.0
        } else {
            6.0 + TITLE_SIZE * LINE_HEIGHT
        };
        let bottom = if self.share_x && !self.is_last_row(index) {
            TICK_OFFSET
        } else {
            TICK_OFFSET + TICK_SIZE * LINE_HEIGHT + label_space
        };
        Resolved {
            x: (x_limits, x_ticks),
            ys,
            margins: Margins {
                left: left + PAD,
                right: right + PAD,
                top: top + PAD,
                bottom: bottom + PAD,
            },
        }
    }

    pub fn draw(&self) -> Canvas {
        let (width, height) = (self.size.0 * 72.0, self.size.1 * 72.0);
        let rows = self.axes.len() / self.columns;
        let header = match self.title {
            Some(_) => FIGURE_TITLE_SIZE * LINE_HEIGHT + 2.0 * PAD,
            None => 0.0,
        };

        // Les marges dépendent des graduations, qui dépendent de la place laissée par les marges :
        // quelques passes suffisent
        let mut w = 0.8 * width / self.columns as f64;
        let mut h = 0.8 * (height - header) / rows as f64;
        let mut columns = vec![Margins::default(); self.columns];
        let mut lines = vec![Margins::default(); rows];
        let mut resolved = Vec::new();
        for _ in 0..3 {
            resolved = (0..self.axes.len())
                .map(|i| self.resolve(i, w, h))
                .collect();
            columns.fill(Margins::default());
            lines.fill(Margins::default());
            for (i, Resolved { margins, .. }) in resolved.iter().enumerate() {
                let column = &mut columns[i % self.columns];
                column.left = column.left.max(margins.left);
                column.right = column.right.max(margins.right);
                let line = &mut lines[i / self.columns];
                line.top = line.top.max(margins.top);
                line.bottom = line.bottom.max(margins.bottom);
            }
            let used_w: f64 = columns.iter().map(|m| m.left + m.right).sum();
            let used_h: f64 = lines.iter().map(|m| m.top + m.bottom).sum();
            w = ((width - used_w) / self.columns as f64).max(1.0);
            h = ((height - header - used_h) / rows as f64).max(1.0);
        }

        let mut canvas = Canvas::new(width, height);
        if let Some(title) = &self.title {
            let baseline = 2.0 * PAD + FIGURE_TITLE_SIZE * DIGIT_HEIGHT;
            canvas.text(
                (width / 2.0, baseline),
                title,
                FIGURE_TITLE_SIZE,
                Align::Middle,
                Color::BLACK,
            );
        }
        for (i, (axes, resolved)) in self.axes.iter().zip(&resolved).enumerate() {
            let (line, column) = (i / self.columns, i % self.columns);
            let before: f64 = columns[..column].iter().map(|m| m.left + m.right + w).sum();
            let above: f64 = lines[..line].iter().map(|m| m.top + m.bottom + h).sum();
            let rect = Rect {
                x: before + columns[column].left,
                y: header + above + lines[line].top,
                w,
                h,
            };
            let labelled_x = !self.share_x || self.is_last_row(i);
            draw_axes(&mut canvas, axes, resolved, rect, labelled_x);
        }
        canvas
    }
}

fn draw_axes(canvas: &mut Canvas, axes: &Axes, resolved: &Resolved, rect: Rect, labelled_x: bool) {
    let (x_limits, x_ticks) = &resolved.x;
    let x = Projection::new(axes.x.scale, *x_limits, rect.x, rect.right());
    let ys: Vec<Projection> = axes
        .layers()
        .zip(&resolved.ys)
        .map(|(layer, (limits, _))| {
            Projection::new(layer.axis.scale, *limits, rect.bottom(), rect.y)
        })
        .collect();

    // Grille, puis séries
    for (v, _) in &x_ticks.major {
        let px = x.map(*v);
        canvas.line((px, rect.y), (px, rect.bottom()), &GRID);
    }
    for (v, _) in &resolved.ys[0].1.major {
        let py = ys[0].map(*v);
        canvas.line((rect.x, py), (rect.right(), py), &GRID);
    }
    canvas.clipped((rect.x, rect.y), (rect.w, rect.h), |canvas| {
        for (layer, y) in axes.layers().zip(&ys) {
            draw_layer(canvas, layer, &x, y, rect);
        }
    });

    // Axes et graduations
    canvas.line((rect.x, rect.y), (rect.x, rect.bottom()), &SPINE);
    canvas.line(
        (rect.x, rect.bottom()),
        (rect.right(), rect.bottom()),
        &SPINE,
    );
    draw_x_ticks(canvas, &x, x_ticks, rect.bottom(), labelled_x);
    draw_y_ticks(canvas, &ys[0], &resolved.ys[0].1, rect.x, -1.0);
    let middle = rect.y + rect.h / 2.0;
    let offset = TICK_OFFSET + widest(&resolved.ys[0].1) + PAD + 0.2 * LABEL_SIZE;
    canvas.vertical_text((rect.x - offset, middle), &axes.y.axis.label, LABEL_SIZE);
    if let (Some(layer), Some((_, ticks))) = (&axes.y2, resolved.ys.get(1)) {
        draw_y_ticks(canvas, &ys[1], ticks, rect.right(), 1.0);
        let offset = TICK_OFFSET + widest(ticks) + PAD + 0.9 * LABEL_SIZE;
        canvas.vertical_text(
            (rect.right() + offset, middle),
            &layer.axis.label,
            LABEL_SIZE,
        );
    }
    if labelled_x {
        let baseline =
            rect.bottom() + TICK_OFFSET + TICK_SIZE * LINE_HEIGHT + PAD + LABEL_SIZE * DIGIT_HEIGHT;
        canvas.text(
            (rect.x + rect.w / 2.0, baseline),
            &axes.x.label,
            LABEL_SIZE,
            Align::Middle,
            Color::BLACK,
        );
    }
    canvas.text(
        (rect.x + rect.w / 2.0, rect.y - 6.0),
        &axes.title,
        TITLE_SIZE,
        Align::Middle,
        Color::BLACK,
    );

    if let (Some(label), Some((range, alpha))) = (&axes.colorbar, axes.color_range()) {
        let bar = Rect {
            x: rect.right() + COLORBAR_GAP,
            y: rect.y,
            w: colorbar_width(rect.h),
            h: rect.h,
        };
        let colorbar = ColorBar {
            range,
            alpha,
            label,
            format: Format::Plain,
        };
        draw_colorbar(canvas, &colorbar, bar);
    }
    if let Some(legend) = axes.build_legend() {
        draw_legend(canvas, &legend, rect);
    }
    for text in &axes.texts {
        let (tx, ty) = rect.at(text.at);
        let line_height = text.size * LINE_HEIGHT;
        if text.framed {
            let pad = 0.4 * text.size;
            let width = text
                .lines
                .iter()
                .map(|line| text_width(line, text.size))
                .fold(0.0, f64::max);
            let height = text.lines.len() as f64 * line_height;
            canvas.frame(
                (tx - pad, ty - pad),
                (width + 2.0 * pad, height + 2.0 * pad),
                1.0,
            );
        }
        for (i, line) in text.lines.iter().enumerate() {
            let baseline = ty + i as f64 * line_height + 0.9 * text.size;
            canvas.text((tx, baseline), line, text.size, text.align, text.color);
        }
    }
}

fn draw_x_ticks(canvas: &mut Canvas, x: &Projection, ticks: &Ticks, bottom: f64, labelled: bool) {
    for (minor, ticks) in [(false, &ticks.major), (true, &ticks.minor)] {
        let (length, stroke) = if minor {
            (MINOR_TICK, MINOR_SPINE)
        } else {
            (MAJOR_TICK, SPINE)
        };
        for (v, label) in ticks {
            let px = x.map(*v);
            canvas.line((px, bottom), (px, bottom + length), &stroke);
            if labelled && !label.is_empty() {
                let baseline = bottom + TICK_OFFSET + TICK_SIZE * DIGIT_HEIGHT;
                canvas.text(
                    (px, baseline),
                    label,
                    TICK_SIZE,
                    Align::Middle,
                    Color::BLACK,
                );
            }
        }
    }
}

/// Graduations d'un axe vertical, vers la gauche (`side` = -1) ou la droite (`side` = 1).
fn draw_y_ticks(canvas: &mut Canvas, y: &Projection, ticks: &Ticks, at: f64, side: f64) {
    let align = if side < 0.0 { Align::End } else { Align::Start };
    for (minor, ticks) in [(false, &ticks.major), (true, &ticks.minor)] {
        let (length, stroke) = if minor {
            (MINOR_TICK, MINOR_SPINE)
        } else {
            (MAJOR_TICK, SPINE)
        };
        for (v, label) in ticks {
            let py = y.map(*v);
            canvas.line((at, py), (at + side * length, py), &stroke);
            if !label.is_empty() {
                let position = (at + side * TICK_OFFSET, py + TICK_SIZE * DIGIT_HEIGHT / 2.0);
                canvas.text(position, label, TICK_SIZE, align, Color::BLACK);
            }
        }
    }
}

fn draw_layer(canvas: &mut Canvas, layer: &Layer, x: &Projection, y: &Projection, rect: Rect) {
    for series in &layer.series {
        match &series.mark {
            Mark::Line { xs, ys, stroke } => {
                let points = xs.iter().zip(ys).map(|(&px, &py)| (x.map(px), y.map(py)));
                canvas.polyline(points, stroke);
            }
            Mark::Area {
                xs,
                ys,
                color,
                alpha,
            } => {
                let (Some(&first), Some(&last)) = (xs.first(), xs.last()) else {
                    continue;
                };
                let base = y.map_base(0.0);
                let mut path = format!("M{:.2} {base:.2}", x.map(first));
                for (i, &value) in ys.iter().enumerate() {
                    let end = xs.get(i + 1).map_or(last, |next| (xs[i] + next) / 2.0);
                    path.push_str(&format!("V{:.2}H{:.2}", y.map_base(value), x.map(end)));
                }
                canvas.push(format_args!(
                    r#"<path d="{path}V{base:.2}Z" fill="{color}" fill-opacity="{alpha}"/>"#
                ));
            }
            Mark::Points {
                xs,
                ys,
                radius,
                fill,
                alpha,
            } => {
                let color = fill.color();
                canvas.push(format_args!(r#"<g fill-opacity="{alpha}">"#));
                for (i, (&px, &py)) in xs.iter().zip(ys).enumerate() {
                    let (cx, cy) = (x.map(px), y.map(py));
                    if cx.is_finite() && cy.is_finite() {
                        canvas.push(format_args!(
                            r#"<circle cx="{cx:.2}" cy="{cy:.2}" r="{radius:.2}" fill="{}"/>"#,
                            color(i)
                        ));
                    }
                }
                canvas.push(format_args!("</g>"));
            }
            Mark::Bars {
                edges,
                heights,
                color,
                alpha,
            } => {
                // Un seul tracé : les barres voisines ne se superposent pas sur leur bord commun
                let base = y.map_base(0.0);
                let mut path = String::new();
                for (edge, &height) in edges.windows(2).zip(heights) {
                    if height > 0.0 {
                        path.push_str(&format!(
                            "M{:.2} {base:.2}V{:.2}H{:.2}V{base:.2}Z",
                            x.map(edge[0]),
                            y.map(height),
                            x.map(edge[1])
                        ));
                    }
                }
                if !path.is_empty() {
                    canvas.push(format_args!(
                        r#"<path d="{path}" fill="{color}" fill-opacity="{alpha}"/>"#
                    ));
                }
            }
            Mark::Horizontal { y: value, stroke } => {
                let py = y.map(*value);
                canvas.line((rect.x, py), (rect.right(), py), stroke);
            }
            Mark::Vertical { x: value, stroke } => {
                let px = x.map(*value);
                canvas.line((px, rect.bottom()), (px, rect.y), stroke);
            }
        }
    }
}

fn colorbar_width(height: f64) -> f64 {
    (height / 20.0).clamp(8.0, 20.0)
}

fn colorbar_ticks(range: (f64, f64), height: f64, format: Format) -> Ticks {
    let intervals = (height / (2.0 * TICK_SIZE)).floor().clamp(1.0, 9.0) as usize;
    let values = linear_ticks(range, intervals);
    let labels = format.labels(&values);
    Ticks {
        major: values.into_iter().zip(labels).collect(),
        minor: Vec::new(),
    }
}

/// Barre de couleur viridis verticale.
pub struct ColorBar<'a> {
    pub range: (f64, f64),
    pub alpha: f64,
    pub label: &'a str,
    pub format: Format,
}

pub fn draw_colorbar(canvas: &mut Canvas, colorbar: &ColorBar, rect: Rect) {
    const STOPS: usize = 32;
    let Rect { x, y, w, h } = rect;
    let stops: String = (0..=STOPS)
        .map(|i| {
            let t = i as f64 / STOPS as f64;
            format!(r#"<stop offset="{t}" stop-color="{}"/>"#, viridis(t))
        })
        .collect();
    // Les coordonnées rendent l'identifiant unique dans la figure
    let id = format!("viridis{x:.0}-{y:.0}");
    canvas.push(format_args!(
        r##"<linearGradient id="{id}" x1="0" y1="1" x2="0" y2="0">{stops}</linearGradient><rect x="{x:.2}" y="{y:.2}" width="{w:.2}" height="{h:.2}" fill="url(#{id})" fill-opacity="{}"/><rect x="{x:.2}" y="{y:.2}" width="{w:.2}" height="{h:.2}" {SPINE}/>"##,
        colorbar.alpha
    ));

    let ticks = colorbar_ticks(colorbar.range, h, colorbar.format);
    let (lo, hi) = colorbar.range;
    let hi = if hi > lo { hi } else { lo + 1.0 };
    let projection = Projection::new(Scale::Linear, (lo, hi), rect.bottom(), y);
    draw_y_ticks(canvas, &projection, &ticks, rect.right(), 1.0);
    let offset = TICK_OFFSET + widest(&ticks) + PAD + 0.9 * LABEL_SIZE;
    canvas.vertical_text(
        (rect.right() + offset, y + h / 2.0),
        colorbar.label,
        LABEL_SIZE,
    );
}

/// Dessine une légende dans (ou autour de) `rect`.
pub fn draw_legend(canvas: &mut Canvas, legend: &Legend, rect: Rect) {
    const HANDLE: f64 = 2.0 * LEGEND_SIZE;
    const HANDLE_GAP: f64 = 0.8 * LEGEND_SIZE;
    const INSET: f64 = 0.5 * LEGEND_SIZE;
    const ROW: f64 = 1.6 * LEGEND_SIZE;
    const ROW_PAD: f64 = 0.3 * LEGEND_SIZE;

    let title_width = legend
        .title
        .as_deref()
        .map_or(0.0, |title| text_width(title, LEGEND_TITLE_SIZE));
    let text = legend
        .entries
        .iter()
        .map(|(_, label)| text_width(label, LEGEND_SIZE))
        .fold(0.0, f64::max);
    let title_rows = usize::from(legend.title.is_some());
    let w = (HANDLE + HANDLE_GAP + text).max(title_width) + 2.0 * INSET;
    let h = (legend.entries.len() + title_rows) as f64 * ROW + 2.0 * ROW_PAD;

    let (ax, ay) = rect.at(legend.anchor);
    let x = if legend.corner.is_right() {
        ax - INSET - w
    } else {
        ax + INSET
    };
    let y = if legend.corner.is_lower() {
        ay - INSET - h
    } else {
        ay + INSET
    };

    if legend.framed {
        canvas.frame((x, y), (w, h), 0.9);
    }
    let baseline = |row: usize| y + ROW_PAD + (row as f64 + 0.5) * ROW + 0.36 * LEGEND_SIZE;
    if let Some(title) = &legend.title {
        canvas.text(
            (x + w / 2.0, baseline(0)),
            title,
            LEGEND_TITLE_SIZE,
            Align::Middle,
            Color::BLACK,
        );
    }
    for (i, (handle, label)) in legend.entries.iter().enumerate() {
        let row = i + title_rows;
        let middle = y + ROW_PAD + (row as f64 + 0.5) * ROW;
        let left = x + INSET;
        match handle {
            Handle::Line(stroke) => canvas.line((left, middle), (left + HANDLE, middle), stroke),
            Handle::Patch(color, alpha) => {
                let height = 0.7 * LEGEND_SIZE;
                let at = (left, middle - height / 2.0);
                canvas.rect(at, (HANDLE, height), *color, *alpha);
            }
        }
        let at = (left + HANDLE + HANDLE_GAP, baseline(row));
        canvas.text(at, label, LEGEND_SIZE, Align::Start, Color::BLACK);
    }
}
