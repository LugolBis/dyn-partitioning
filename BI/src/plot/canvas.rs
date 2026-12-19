//! Primitives de dessin (SVG) et export des images.

use std::{
    fmt::{self, Display, Write as _},
    fs,
    path::Path,
    sync::{Arc, LazyLock},
};

use anyhow::{Context, Result, anyhow};
use clap::ValueEnum;
use resvg::{tiny_skia, usvg};

/// Police de toutes les figures, embarquée pour un rendu identique sur toutes les machines.
static FONT: &[u8] = include_bytes!("../../assets/DejaVuSans.ttf");
const FONT_FAMILY: &str = "DejaVu Sans";

static FACE: LazyLock<ttf_parser::Face<'static>> =
    LazyLock::new(|| ttf_parser::Face::parse(FONT, 0).expect("police embarquée valide"));

static FONT_DB: LazyLock<Arc<usvg::fontdb::Database>> = LazyLock::new(|| {
    let mut db = usvg::fontdb::Database::new();
    db.load_font_data(FONT.to_vec());
    Arc::new(db)
});

/// Largeur d'une ligne de texte.
pub fn text_width(text: &str, size: f64) -> f64 {
    let units: u32 = text
        .chars()
        .filter_map(|c| FACE.glyph_hor_advance(FACE.glyph_index(c)?))
        .map(u32::from)
        .sum();
    f64::from(units) * size / f64::from(FACE.units_per_em())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color(pub u8, pub u8, pub u8);

impl Color {
    pub const BLACK: Self = Self(0, 0, 0);
    pub const WHITE: Self = Self(255, 255, 255);

    pub const fn gray(level: u8) -> Self {
        Self(level, level, level)
    }
}

impl Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{:02x}{:02x}{:02x}", self.0, self.1, self.2)
    }
}

/// Palette viridis, `t` dans `[0, 1]`.
pub fn viridis(t: f64) -> Color {
    let c = colorous::VIRIDIS.eval_continuous(t.clamp(0.0, 1.0));
    Color(c.r, c.g, c.b)
}

#[derive(Debug, Clone, Copy)]
pub struct Stroke {
    pub color: Color,
    pub width: f64,
    pub alpha: f64,
    /// Longueurs du trait et du vide, en épaisseurs de trait.
    pub dash: Option<(f64, f64)>,
}

impl Stroke {
    pub const fn new(color: Color, width: f64) -> Self {
        Self {
            color,
            width,
            alpha: 1.0,
            dash: None,
        }
    }

    pub const fn alpha(mut self, alpha: f64) -> Self {
        self.alpha = alpha;
        self
    }

    pub const fn dashed(mut self) -> Self {
        self.dash = Some((3.7, 1.6));
        self
    }

    pub const fn dotted(mut self) -> Self {
        self.dash = Some((1.0, 1.65));
        self
    }
}

impl Display for Stroke {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            r#"fill="none" stroke="{}" stroke-width="{}" stroke-linejoin="round""#,
            self.color, self.width
        )?;
        if self.alpha < 1.0 {
            write!(f, r#" stroke-opacity="{}""#, self.alpha)?;
        }
        match self.dash {
            Some((on, off)) => write!(
                f,
                r#" stroke-dasharray="{:.2} {:.2}""#,
                on * self.width,
                off * self.width
            ),
            // Comme matplotlib : les traits pleins débordent d'une demi-épaisseur
            None => write!(f, r#" stroke-linecap="square""#),
        }
    }
}

/// Alignement horizontal d'un texte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Start,
    Middle,
    End,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ImageFormat {
    Png,
    Pdf,
    Svg,
}

impl ImageFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Pdf => "pdf",
            Self::Svg => "svg",
        }
    }
}

/// Document SVG en construction, origine en haut à gauche.
pub struct Canvas {
    width: f64,
    height: f64,
    body: String,
    clips: usize,
}

impl Canvas {
    /// Canevas blanc, dimensions en points.
    pub fn new(width: f64, height: f64) -> Self {
        let mut canvas = Self {
            width,
            height,
            body: String::new(),
            clips: 0,
        };
        canvas.rect((0.0, 0.0), (width, height), Color::WHITE, 1.0);
        canvas
    }

    /// Ajoute du SVG brut.
    pub fn push(&mut self, svg: fmt::Arguments) {
        self.body.write_fmt(svg).expect("écriture en mémoire");
        self.body.push('\n');
    }

    pub fn line(&mut self, from: (f64, f64), to: (f64, f64), stroke: &Stroke) {
        self.push(format_args!(
            r#"<path d="M{:.2} {:.2}L{:.2} {:.2}" {stroke}/>"#,
            from.0, from.1, to.0, to.1
        ));
    }

    /// Ligne brisée, interrompue aux points non finis.
    pub fn polyline(&mut self, points: impl IntoIterator<Item = (f64, f64)>, stroke: &Stroke) {
        let mut path = String::new();
        let mut pen_down = false;
        for (x, y) in points {
            if x.is_finite() && y.is_finite() {
                let command = if pen_down { 'L' } else { 'M' };
                write!(path, "{command}{x:.2} {y:.2}").expect("écriture en mémoire");
                pen_down = true;
            } else {
                pen_down = false;
            }
        }
        if !path.is_empty() {
            self.push(format_args!(r#"<path d="{path}" {stroke}/>"#));
        }
    }

    pub fn rect(&mut self, at: (f64, f64), size: (f64, f64), color: Color, alpha: f64) {
        self.push(format_args!(
            r#"<rect x="{:.2}" y="{:.2}" width="{:.2}" height="{:.2}" fill="{color}" fill-opacity="{alpha}"/>"#,
            at.0, at.1, size.0, size.1
        ));
    }

    /// Cadre blanc translucide aux coins arrondis (légendes, encadrés).
    pub fn frame(&mut self, at: (f64, f64), size: (f64, f64), alpha: f64) {
        self.push(format_args!(
            r##"<rect x="{:.2}" y="{:.2}" width="{:.2}" height="{:.2}" rx="2" fill="#ffffff" fill-opacity="{alpha}" stroke="#cccccc" stroke-opacity="{alpha}"/>"##,
            at.0, at.1, size.0, size.1
        ));
    }

    /// Texte sur une ligne ; `at` est sur la ligne de base.
    pub fn text(&mut self, at: (f64, f64), text: &str, size: f64, align: Align, color: Color) {
        self.text_with(at, text, size, align, color, "");
    }

    /// Texte centré sur `at` et lu de bas en haut.
    pub fn vertical_text(&mut self, at: (f64, f64), text: &str, size: f64) {
        let rotation = format!(r#" transform="rotate(-90 {:.2} {:.2})""#, at.0, at.1);
        self.text_with(at, text, size, Align::Middle, Color::BLACK, &rotation);
    }

    fn text_with(
        &mut self,
        at: (f64, f64),
        text: &str,
        size: f64,
        align: Align,
        color: Color,
        attributes: &str,
    ) {
        let anchor = match align {
            Align::Start => "start",
            Align::Middle => "middle",
            Align::End => "end",
        };
        let text = text
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        self.push(format_args!(
            r#"<text x="{:.2}" y="{:.2}" font-family="{FONT_FAMILY}" font-size="{size}" text-anchor="{anchor}" fill="{color}" xml:space="preserve"{attributes}>{text}</text>"#,
            at.0, at.1
        ));
    }

    /// Dessine `content` en le limitant à un rectangle.
    pub fn clipped(&mut self, at: (f64, f64), size: (f64, f64), content: impl FnOnce(&mut Self)) {
        self.clips += 1;
        let id = self.clips;
        self.push(format_args!(
            r##"<clipPath id="clip{id}"><rect x="{:.2}" y="{:.2}" width="{:.2}" height="{:.2}"/></clipPath><g clip-path="url(#clip{id})">"##,
            at.0, at.1, size.0, size.1
        ));
        content(self);
        self.push(format_args!("</g>"));
    }

    pub fn to_svg(&self) -> String {
        let (w, h) = (self.width, self.height);
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">
{}</svg>
"#,
            self.body
        )
    }

    fn tree(&self) -> Result<usvg::Tree> {
        let options = usvg::Options {
            font_family: FONT_FAMILY.to_string(),
            fontdb: FONT_DB.clone(),
            ..Default::default()
        };
        Ok(usvg::Tree::from_str(&self.to_svg(), &options)?)
    }

    /// Pixels de l'image à `dpi`, sur fond blanc opaque (RGBA, l'alpha valant partout 255).
    pub fn rasterize(&self, dpi: u32) -> Result<tiny_skia::Pixmap> {
        self.rasterize_tree(&self.tree()?, dpi)
    }

    fn rasterize_tree(&self, tree: &usvg::Tree, dpi: u32) -> Result<tiny_skia::Pixmap> {
        let scale = dpi as f32 / 72.0;
        let pixels = |length: f64| (length as f32 * scale).round().max(1.0) as u32;
        let mut pixmap = tiny_skia::Pixmap::new(pixels(self.width), pixels(self.height))
            .context("image trop grande")?;
        pixmap.fill(tiny_skia::Color::WHITE);
        let transform = tiny_skia::Transform::from_scale(scale, scale);
        resvg::render(tree, transform, &mut pixmap.as_mut());
        Ok(pixmap)
    }

    /// Encode l'image. `dpi` ne concerne que le PNG, les autres formats étant vectoriels.
    pub fn encode(&self, format: ImageFormat, dpi: u32) -> Result<Vec<u8>> {
        let tree = self.tree()?;
        match format {
            ImageFormat::Png => Ok(self.rasterize_tree(&tree, dpi)?.encode_png()?),
            ImageFormat::Pdf => {
                let page = svg2pdf::PageOptions { dpi: 72.0 };
                svg2pdf::to_pdf(&tree, svg2pdf::ConversionOptions::default(), page)
                    .map_err(|err| anyhow!("conversion en PDF : {err}"))
            }
            // Le texte est converti en tracés : le fichier ne dépend pas des polices installées
            ImageFormat::Svg => Ok(tree.to_string(&usvg::WriteOptions::default()).into_bytes()),
        }
    }

    pub fn save(&self, path: &Path, format: ImageFormat, dpi: u32) -> Result<()> {
        self.encode(format, dpi)
            .and_then(|bytes| Ok(fs::write(path, bytes)?))
            .with_context(|| format!("écriture de {}", path.display()))
    }
}
