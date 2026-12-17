//! Petit moteur de tracé : des repères (`Axes`) disposés dans une `Figure`, dessinés en SVG sur un
//! `Canvas`, puis convertis en PNG, PDF ou SVG. Les longueurs sont en points (1/72 pouce).

mod axes;
mod axis;
mod canvas;
mod figure;

pub use axes::{Axes, Corner, Fill, Handle, Layer, Legend, TextBox};
pub use axis::{Axis, Format, Scale, linear_ticks};
pub use canvas::{Align, Canvas, Color, ImageFormat, Stroke, text_width, viridis};
pub use figure::{ColorBar, Figure, Rect, draw_colorbar, draw_legend};
