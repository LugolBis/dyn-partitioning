//! Statistiques sur des séries `f64` où `NaN` marque une valeur absente (mêmes conventions que
//! pandas : les valeurs absentes sont ignorées).

/// Bornes `[début, fin[` de la fenêtre centrée de `window` points autour de `i`. Si `window` est
/// pair, le point en plus est à gauche.
fn centered(i: usize, window: usize, len: usize) -> (usize, usize) {
    let right = (window - 1) / 2;
    let left = window - 1 - right;
    (i.saturating_sub(left), (i + right + 1).min(len))
}

/// Somme et nombre de valeurs présentes dans chaque fenêtre centrée.
fn rolling_totals(values: &[f64], window: usize) -> impl Iterator<Item = (f64, usize)> {
    let mut prefix = Vec::with_capacity(values.len() + 1);
    let (mut sum, mut count) = (0.0, 0);
    prefix.push((sum, count));
    for &v in values {
        if !v.is_nan() {
            sum += v;
            count += 1;
        }
        prefix.push((sum, count));
    }

    let len = values.len();
    (0..len).map(move |i| {
        let (start, end) = centered(i, window, len);
        (
            prefix[end].0 - prefix[start].0,
            prefix[end].1 - prefix[start].1,
        )
    })
}

/// Moyenne glissante centrée ; `NaN` si la fenêtre ne contient aucune valeur.
pub fn rolling_mean(values: &[f64], window: usize) -> Vec<f64> {
    rolling_totals(values, window)
        .map(|(sum, count)| {
            if count > 0 {
                sum / count as f64
            } else {
                f64::NAN
            }
        })
        .collect()
}

/// Rapport des sommes glissantes (plus robuste que la moyenne des rapports).
pub fn rolling_ratio(num: &[f64], den: &[f64], window: usize) -> Vec<f64> {
    rolling_totals(num, window)
        .zip(rolling_totals(den, window))
        .map(|((n, _), (d, _))| ratio(n, d))
        .collect()
}

/// Médiane glissante centrée ; `NaN` si la fenêtre contient moins de `min_count` valeurs.
pub fn rolling_median(values: &[f64], window: usize, min_count: usize) -> Vec<f64> {
    let mut sorted: Vec<f64> = Vec::with_capacity(window.min(values.len()));
    let (mut start, mut end) = (0, 0);

    (0..values.len())
        .map(|i| {
            let (new_start, new_end) = centered(i, window, values.len());
            for &v in values[end..new_end].iter().filter(|v| !v.is_nan()) {
                sorted.insert(sorted.partition_point(|&s| s < v), v);
            }
            for &v in values[start..new_start].iter().filter(|v| !v.is_nan()) {
                sorted.remove(sorted.partition_point(|&s| s < v));
            }
            (start, end) = (new_start, new_end);

            if sorted.len() >= min_count {
                median_sorted(&sorted)
            } else {
                f64::NAN
            }
        })
        .collect()
}

fn median_sorted(sorted: &[f64]) -> f64 {
    let mid = sorted.len() / 2;
    match sorted.len() {
        0 => f64::NAN,
        n if n % 2 == 1 => sorted[mid],
        _ => (sorted[mid - 1] + sorted[mid]) / 2.0,
    }
}

pub fn median(values: &[f64]) -> f64 {
    let mut sorted: Vec<f64> = values.iter().copied().filter(|v| !v.is_nan()).collect();
    sorted.sort_by(f64::total_cmp);
    median_sorted(&sorted)
}

pub fn sum(values: &[f64]) -> f64 {
    values.iter().filter(|v| !v.is_nan()).sum()
}

/// `(min, max)` des valeurs présentes, `None` s'il n'y en a pas.
pub fn extent(values: impl IntoIterator<Item = f64>) -> Option<(f64, f64)> {
    values
        .into_iter()
        .filter(|v| !v.is_nan())
        .fold(None, |acc, v| match acc {
            None => Some((v, v)),
            Some((lo, hi)) => Some((lo.min(v), hi.max(v))),
        })
}

pub fn cumsum(values: &[f64]) -> Vec<f64> {
    values
        .iter()
        .scan(0.0, |acc, &v| {
            *acc += v;
            Some(*acc)
        })
        .collect()
}

/// `num / den`, `NaN` si `den <= 0`.
pub fn ratio(num: f64, den: f64) -> f64 {
    if den > 0.0 { num / den } else { f64::NAN }
}

/// Masque les valeurs <= 0 (axes logarithmiques).
pub fn positive(values: &[f64]) -> Vec<f64> {
    values
        .iter()
        .map(|&v| if v > 0.0 { v } else { f64::NAN })
        .collect()
}

/// Rangs à partir de 1 ; les ex æquo reçoivent leur rang moyen.
fn ranks(values: &[f64]) -> Vec<f64> {
    let mut order: Vec<usize> = (0..values.len()).collect();
    order.sort_by(|&a, &b| values[a].total_cmp(&values[b]));

    let mut out = vec![0.0; values.len()];
    let mut seen = 0;
    for group in order.chunk_by(|&a, &b| values[a] == values[b]) {
        let rank = seen as f64 + (group.len() as f64 + 1.0) / 2.0;
        for &i in group {
            out[i] = rank;
        }
        seen += group.len();
    }
    out
}

/// Corrélation de rang de Spearman ; `NaN` si l'une des séries est constante ou trop courte.
pub fn spearman(xs: &[f64], ys: &[f64]) -> f64 {
    assert_eq!(xs.len(), ys.len());
    let (rx, ry) = (ranks(xs), ranks(ys));
    let mean = (xs.len() as f64 + 1.0) / 2.0;

    let (mut sxy, mut sxx, mut syy) = (0.0, 0.0, 0.0);
    for (x, y) in rx.iter().zip(&ry) {
        let (dx, dy) = (x - mean, y - mean);
        sxy += dx * dy;
        sxx += dx * dx;
        syy += dy * dy;
    }
    ratio(sxy, (sxx * syy).sqrt())
}

/// Effectifs par intervalle `[edges[i], edges[i+1][`, le dernier étant fermé à droite.
pub fn histogram(values: &[f64], edges: &[f64]) -> Vec<usize> {
    let mut counts = vec![0; edges.len() - 1];
    for &v in values {
        if v >= edges[0] && v <= edges[edges.len() - 1] {
            let bin = edges.partition_point(|&e| e <= v) - 1;
            counts[bin.min(edges.len() - 2)] += 1;
        }
    }
    counts
}

/// `n` valeurs régulièrement espacées de `lo` à `hi` inclus.
pub fn linspace(lo: f64, hi: f64, n: usize) -> Vec<f64> {
    let step = (hi - lo) / (n - 1) as f64;
    (0..n)
        .map(|i| if i == n - 1 { hi } else { lo + step * i as f64 })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAN: f64 = f64::NAN;

    /// Égalité où `NaN == NaN`.
    fn assert_same(actual: &[f64], expected: &[f64]) {
        assert_eq!(format!("{actual:?}"), format!("{expected:?}"));
    }

    // Valeurs de référence : pandas, `rolling(w, center=True)`
    #[test]
    fn rolling_windows_are_centered_like_pandas() {
        let values = [1.0, 2.0, NAN, 4.0, 10.0];
        assert_same(&rolling_mean(&values, 1), &values);
        assert_same(&rolling_mean(&values, 3), &[1.5, 1.5, 3.0, 7.0, 7.0]);
        assert_same(&rolling_mean(&values, 2), &[1.0, 1.5, 2.0, 4.0, 7.0]);
        assert_same(&rolling_mean(&[NAN, NAN], 2), &[NAN, NAN]);
        assert_same(
            &rolling_median(&[5.0, 1.0, NAN, 4.0, 10.0, 2.0], 4, 3),
            &[NAN, NAN, 4.0, 4.0, 4.0, 4.0],
        );
    }

    #[test]
    fn rolling_ratio_divides_the_sums() {
        assert_same(
            &rolling_ratio(&[1.0, 2.0, 3.0], &[0.0, 0.0, 4.0], 2),
            &[NAN, NAN, 1.25],
        );
    }

    #[test]
    fn median_ignores_missing_values() {
        assert_same(&[median(&[3.0, NAN, 1.0])], &[2.0]);
        assert_same(&[median(&[])], &[NAN]);
    }

    #[test]
    fn spearman_averages_tied_ranks() {
        let ys = [1.0, 2.0, 2.0, 3.0];
        assert!((spearman(&[10.0, 20.0, 30.0, 40.0], &ys) - 0.948_683_298_050_513_8).abs() < 1e-12);
        assert!(spearman(&[1.0, 1.0], &[1.0, 2.0]).is_nan());
    }

    #[test]
    fn histogram_closes_the_last_bin() {
        assert_eq!(
            histogram(&[0.0, 0.5, 1.0, 2.0, 2.1, NAN], &[0.0, 1.0, 2.0]),
            [2, 2]
        );
    }
}
