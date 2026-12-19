//! Échelles, limites et graduations d'un axe.

use crate::format::{human, significant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scale {
    Linear,
    Log,
}

impl Scale {
    /// Vers l'espace où l'axe est régulier ; `NaN` pour une valeur <= 0 en échelle log.
    pub fn forward(self, v: f64) -> f64 {
        match self {
            Self::Linear => v,
            Self::Log if v > 0.0 => v.log10(),
            Self::Log => f64::NAN,
        }
    }

    fn inverse(self, v: f64) -> f64 {
        match self {
            Self::Linear => v,
            Self::Log => 10f64.powf(v),
        }
    }
}

/// Écriture des graduations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Autant de décimales que le pas l'exige.
    Plain,
    /// `12.3k`, `4M`…
    Human,
    /// Fraction affichée en pourcentage.
    Percent,
    /// `10⁴`
    PowerOfTen,
}

impl Format {
    pub fn labels(self, ticks: &[f64]) -> Vec<String> {
        match self {
            Self::Plain => {
                let decimals = (0..6)
                    .find(|&d| {
                        let unit = 10f64.powi(d);
                        ticks
                            .iter()
                            .all(|t| ((t * unit).round() - t * unit).abs() < 1e-6 * unit.max(1.0))
                    })
                    .unwrap_or(6) as usize;
                ticks.iter().map(|t| format!("{t:.decimals$}")).collect()
            }
            Self::Human => ticks.iter().copied().map(human).collect(),
            Self::Percent => ticks
                .iter()
                .map(|t| format!("{}%", significant(t * 100.0, 4)))
                .collect(),
            Self::PowerOfTen => ticks.iter().map(|t| power_of_ten(*t)).collect(),
        }
    }
}

fn power_of_ten(v: f64) -> String {
    let exponent = (v.log10().round() as i32).to_string();
    let superscript = exponent.chars().map(|c| match c {
        '-' => '⁻',
        '1' => '¹',
        '2' => '²',
        '3' => '³',
        digit => char::from_u32('⁰' as u32 + digit as u32 - '0' as u32).unwrap_or(digit),
    });
    format!("10{}", superscript.collect::<String>())
}

/// Graduations visibles d'un axe.
#[derive(Debug, Clone, Default)]
pub struct Ticks {
    pub major: Vec<(f64, String)>,
    pub minor: Vec<(f64, String)>,
}

#[derive(Debug, Clone)]
pub struct Axis {
    pub label: String,
    pub scale: Scale,
    pub format: Format,
    /// Limites imposées ; sinon elles sont déduites des données.
    pub limits: Option<(f64, f64)>,
    /// Graduations mineures à étiqueter (échelle log).
    pub minor_labels: &'static [f64],
    /// Graduations imposées `(position, étiquette)`, par position croissante, à la place de celles
    /// déduites de l'échelle (voir `fixed_ticks`).
    pub fixed: Option<Vec<(f64, String)>>,
}

impl Axis {
    pub fn new(label: &str) -> Self {
        Self {
            label: label.to_string(),
            scale: Scale::Linear,
            format: Format::Plain,
            limits: None,
            minor_labels: &[],
            fixed: None,
        }
    }

    /// Graduations imposées, par position croissante. Leurs positions pouvant être irrégulières,
    /// seules sont gardées celles assez éloignées de la précédente pour que les étiquettes ne se
    /// chevauchent pas.
    pub fn fixed_ticks(mut self, ticks: Vec<(f64, String)>) -> Self {
        self.fixed = Some(ticks);
        self
    }

    pub fn log(mut self) -> Self {
        self.scale = Scale::Log;
        self
    }

    pub fn format(mut self, format: Format) -> Self {
        self.format = format;
        self
    }

    pub fn limits(mut self, lo: f64, hi: f64) -> Self {
        self.limits = Some((lo, hi));
        self
    }

    /// Limites de l'axe pour des données d'étendue `extent` : 5 % de marge de chaque côté, sauf
    /// en bas si les données sont posées sur 0 (`sticky_zero`).
    pub fn resolve_limits(&self, extent: Option<(f64, f64)>, sticky_zero: bool) -> (f64, f64) {
        if let Some(limits) = self.limits {
            return limits;
        }
        let default = match self.scale {
            Scale::Linear => (0.0, 1.0),
            Scale::Log => (1.0, 10.0),
        };
        let (lo, hi) = extent.unwrap_or(default);
        let (a, b) = (self.scale.forward(lo), self.scale.forward(hi));
        // Une seule valeur : lui donner une étendue
        let margin = if b > a {
            0.05 * (b - a)
        } else {
            match self.scale {
                Scale::Linear => (0.05 * a.abs()).max(0.05),
                Scale::Log => 0.5,
            }
        };
        let bottom = if sticky_zero && lo == 0.0 {
            lo
        } else {
            self.scale.inverse(a - margin)
        };
        (bottom, self.scale.inverse(b + margin))
    }

    /// Graduations dans `limits` ; `max_intervals` borne le nombre d'intervalles.
    pub fn ticks(&self, limits: (f64, f64), max_intervals: usize) -> Ticks {
        if let Some(fixed) = &self.fixed {
            return fixed_ticks(fixed, limits, max_intervals);
        }
        match self.scale {
            Scale::Linear => {
                let major = linear_ticks(limits, max_intervals);
                let labels = self.format.labels(&major);
                Ticks {
                    major: major.into_iter().zip(labels).collect(),
                    minor: Vec::new(),
                }
            }
            Scale::Log => self.log_ticks(limits, max_intervals),
        }
    }

    fn log_ticks(&self, (lo, hi): (f64, f64), max_intervals: usize) -> Ticks {
        const MAX_DECADES_WITH_MINOR: i32 = 10;
        let visible = |v: &f64| (lo..=hi).contains(v);
        let (first, last) = (lo.log10().floor() as i32, hi.log10().ceil() as i32);

        // Une graduation par décade, ou toutes les 2, 3… si la place manque
        let decades = (last - first).max(1);
        let every = (decades as usize).div_ceil(max_intervals.max(1)) as i32;
        let major: Vec<f64> = (first..=last)
            .filter(|exponent| exponent.rem_euclid(every) == 0)
            .map(|exponent| 10f64.powi(exponent))
            .filter(visible)
            .collect();

        let minor: Vec<f64> = if every > 1 || decades > MAX_DECADES_WITH_MINOR {
            Vec::new()
        } else {
            // Les étiquettes fractionnaires (1.2, 1.5…) n'ont la place que sur moins d'une décade
            let fractional = self
                .minor_labels
                .iter()
                .copied()
                .filter(|v| hi < 10.0 * lo && v.fract() != 0.0);
            (first..=last)
                .flat_map(|exponent| (2..10).map(move |m| f64::from(m) * 10f64.powi(exponent)))
                .chain(fractional)
                .filter(visible)
                .collect()
        };

        // Avec moins de deux étiquettes l'axe serait illisible : étiqueter aussi 2 et 5, ou à défaut
        // graduer comme un axe linéaire
        let requested = |v: f64| self.minor_labels.contains(&v);
        let two_or_five = |v: f64| {
            let mantissa = (v / 10f64.powf(v.log10().floor())).round();
            requested(v) || mantissa == 2.0 || mantissa == 5.0
        };
        let readable = |labelled: &dyn Fn(f64) -> bool| {
            major.len() + minor.iter().filter(|v| labelled(**v)).count() >= 2
        };
        let labelled: &dyn Fn(f64) -> bool = if readable(&requested) {
            &requested
        } else if readable(&two_or_five) {
            &two_or_five
        } else {
            let format = self.minor_format();
            let values = linear_ticks((lo, hi), max_intervals.min(6));
            let labels = format.labels(&values);
            return Ticks {
                major: values.into_iter().zip(labels).collect(),
                minor: Vec::new(),
            };
        };

        // Les valeurs d'un axe log n'ont pas de décimales communes : les écrire une par une
        let label = |format: Format, v: f64| format.labels(&[v]).remove(0);
        Ticks {
            major: major.iter().map(|&v| (v, label(self.format, v))).collect(),
            minor: minor
                .iter()
                .map(|&v| {
                    let text = labelled(v).then(|| label(self.minor_format(), v));
                    (v, text.unwrap_or_default())
                })
                .collect(),
        }
    }

    /// Format des graduations qui ne sont pas des puissances de 10.
    fn minor_format(&self) -> Format {
        match self.format {
            Format::PowerOfTen => Format::Human,
            format => format,
        }
    }
}

/// Graduations de `fixed` dans `limits`, chacune à au moins `1 / max_intervals` de l'axe de la
/// précédente.
fn fixed_ticks(fixed: &[(f64, String)], (lo, hi): (f64, f64), max_intervals: usize) -> Ticks {
    let gap = (hi - lo) / max_intervals.max(1) as f64;
    let mut major: Vec<(f64, String)> = Vec::new();
    for (value, label) in fixed.iter().filter(|(v, _)| (lo..=hi).contains(v)) {
        if major.last().is_none_or(|(last, _)| value - last >= gap) {
            major.push((*value, label.clone()));
        }
    }
    Ticks {
        major,
        minor: Vec::new(),
    }
}

/// Multiples d'un pas rond (1, 2, 2.5 ou 5 × 10ⁿ) : le plus petit qui donne au plus
/// `max_intervals` intervalles.
pub fn linear_ticks((lo, hi): (f64, f64), max_intervals: usize) -> Vec<f64> {
    const STEPS: [f64; 5] = [1.0, 2.0, 2.5, 5.0, 10.0];
    let raw = (hi - lo) / max_intervals.max(1) as f64;
    if !(raw > 0.0 && raw.is_finite()) {
        return vec![lo];
    }

    let magnitude = 10f64.powf(raw.log10().floor());
    let tolerance = 1e-9 * (hi - lo);
    let ticks = |step: f64| -> Vec<f64> {
        let first = ((lo - tolerance) / step).ceil() as i64;
        let last = ((hi + tolerance) / step).floor() as i64;
        (first..=last).map(|i| i as f64 * step).collect()
    };
    let fitting = STEPS
        .iter()
        .position(|step| step * magnitude >= raw * (1.0 - 1e-9))
        .unwrap_or(STEPS.len() - 1);
    // Garder au moins deux graduations, quitte à prendre un pas plus petit
    STEPS[..=fitting]
        .iter()
        .rev()
        .map(|step| ticks(step * magnitude))
        .find(|ticks| ticks.len() >= 2)
        .unwrap_or_else(|| ticks(magnitude / 2.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linear_ticks_use_round_steps() {
        assert_eq!(
            linear_ticks((-773.9, 16_251.9), 9),
            (0..9).map(|i| f64::from(i) * 2000.0).collect::<Vec<_>>()
        );
        assert_eq!(
            linear_ticks((0.0, 1.02), 9),
            [0.0, 0.2, 0.4, 0.6, 0.8, 1.0].map(|v: f64| (v / 0.2).round() * 0.2)
        );
    }

    #[test]
    fn fixed_ticks_do_not_overlap() {
        let axis = Axis::new("").fixed_ticks(
            [0.0, 1.0, 2.0, 50.0, 99.0, 100.0, 120.0]
                .iter()
                .map(|&v| (v, v.to_string()))
                .collect(),
        );
        let values: Vec<f64> = axis
            .ticks((0.0, 100.0), 4)
            .major
            .iter()
            .map(|(v, _)| *v)
            .collect();
        assert_eq!(values, [0.0, 50.0, 99.0]);
    }

    #[test]
    fn log_axis_has_one_tick_per_decade() {
        let ticks = Axis::new("")
            .log()
            .format(Format::Human)
            .ticks((0.5, 2e4), 9);
        let labels: Vec<&str> = ticks
            .major
            .iter()
            .map(|(_, label)| label.as_str())
            .collect();
        assert_eq!(labels, ["1", "10", "100", "1k", "10k"]);
        assert!(ticks.minor.iter().all(|(_, label)| label.is_empty()));
    }

    #[test]
    fn log_axis_without_decade_labels_minor_ticks() {
        let ticks = Axis::new("")
            .log()
            .format(Format::Human)
            .ticks((120.0, 900.0), 9);
        let labels: Vec<&str> = ticks
            .minor
            .iter()
            .map(|(_, label)| label.as_str())
            .filter(|label| !label.is_empty())
            .collect();
        assert_eq!(labels, ["200", "500"]);
    }

    #[test]
    fn narrow_log_axis_falls_back_to_linear_ticks() {
        let ticks = Axis::new("").log().ticks((31.0, 39.5), 9);
        let labels: Vec<&str> = ticks
            .major
            .iter()
            .map(|(_, label)| label.as_str())
            .collect();
        assert_eq!(labels, ["32", "34", "36", "38"]);
    }

    #[test]
    fn labels_share_their_decimals() {
        assert_eq!(
            Format::Plain.labels(&[1.0, 1.1, 1.2]),
            ["1.0", "1.1", "1.2"]
        );
        assert_eq!(Format::Plain.labels(&[0.0, 2000.0]), ["0", "2000"]);
        assert_eq!(Format::Percent.labels(&[0.0001, 1.0]), ["0.01%", "100%"]);
        assert_eq!(Format::PowerOfTen.labels(&[0.1, 1e4]), ["10⁻¹", "10⁴"]);
    }
}
