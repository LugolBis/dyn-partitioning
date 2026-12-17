//! Mise en forme des nombres (résumés et graduations).

/// Nombre à `decimals` décimales, milliers séparés par `separator`.
pub fn thousands(value: f64, decimals: usize, separator: char) -> String {
    if !value.is_finite() {
        return if value.is_nan() { "nan" } else { "inf" }.to_string();
    }
    let digits = format!("{value:.decimals$}");
    let (sign, digits) = match digits.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", digits.as_str()),
    };
    let int_len = digits.find('.').unwrap_or(digits.len());

    let mut out = String::from(sign);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && i < int_len && (int_len - i).is_multiple_of(3) {
            out.push(separator);
        }
        out.push(c);
    }
    out
}

/// Fraction affichée en pourcentage : `0.123` -> `12.3%`.
pub fn percent(fraction: f64, decimals: usize) -> String {
    format!("{}%", fixed(fraction * 100.0, decimals))
}

/// Nombre à `decimals` décimales (`nan` si la valeur est absente).
pub fn fixed(value: f64, decimals: usize) -> String {
    if value.is_nan() {
        "nan".to_string()
    } else {
        format!("{value:.decimals$}")
    }
}

/// Nombre à `significant` chiffres significatifs, sans zéros inutiles.
pub fn significant(value: f64, significant: usize) -> String {
    if value == 0.0 || !value.is_finite() {
        return fixed(value, 0);
    }
    // Passer par la notation scientifique pour tenir compte de l'arrondi (9.996 -> 1.00e1)
    let scientific = format!("{value:.*e}", significant - 1);
    let (_, exponent) = scientific.split_once('e').expect("notation scientifique");
    let exponent: i32 = exponent.parse().expect("exposant entier");
    let decimals = (significant as i32 - 1 - exponent).max(0) as usize;

    let out = format!("{value:.decimals$}");
    if out.contains('.') {
        out.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        out
    }
}

/// Nombre court avec suffixe : `12345.0` -> `12.3k`.
pub fn human(value: f64) -> String {
    for (div, suffix) in [(1e12, "T"), (1e9, "G"), (1e6, "M"), (1e3, "k")] {
        if value.abs() >= div {
            return format!("{}{suffix}", significant(value / div, 3));
        }
    }
    significant(value, 3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thousands_groups_the_integer_part() {
        assert_eq!(thousands(0.0, 0, ','), "0");
        assert_eq!(thousands(999.0, 0, ','), "999");
        assert_eq!(thousands(36_322_216_690.0, 0, ','), "36,322,216,690");
        assert_eq!(thousands(-1234.567, 2, ' '), "-1 234.57");
        assert_eq!(thousands(f64::NAN, 0, ','), "nan");
    }

    #[test]
    fn human_keeps_three_significant_digits() {
        assert_eq!(human(0.0), "0");
        assert_eq!(human(0.01), "0.01");
        assert_eq!(human(500.0), "500");
        assert_eq!(human(2500.0), "2.5k");
        assert_eq!(human(1e10), "10G");
        assert_eq!(human(-12_345.0), "-12.3k");
    }

    #[test]
    fn percent_matches_python() {
        assert_eq!(percent(0.596_614, 1), "59.7%");
        assert_eq!(percent(f64::NAN, 1), "nan%");
    }
}
