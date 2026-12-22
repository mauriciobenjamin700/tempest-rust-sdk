//! Python built-ins the geo port reproduces: float `%`, `sum()`,
//! `round()`, `math.hypot`, `html.escape` and string slicing by code point.

/// Python's float `%`: the result takes the sign of the divisor.
pub(super) fn python_mod(dividend: f64, divisor: f64) -> f64 {
    let remainder: f64 = dividend % divisor;
    if remainder == 0.0 {
        0.0_f64.copysign(divisor)
    } else if (remainder < 0.0) != (divisor < 0.0) {
        remainder + divisor
    } else {
        remainder
    }
}

/// Python's `round(value, places)`: the decimal rounded exactly, half to
/// even, keeping the sign of a zero.
pub(super) fn python_round(value: f64, places: usize) -> f64 {
    if !value.is_finite() {
        return value;
    }
    format!("{value:.places$}").parse().unwrap_or(value)
}

/// `a + b` and what the rounding lost, for `|a| >= |b|`.
fn fast_sum(a: f64, b: f64) -> (f64, f64) {
    let sum: f64 = a + b;
    (sum, (a - sum) + b)
}

/// Python's `math.hypot(x, y)`, which can differ from the C library's in the
/// last bit.
///
/// Ported from `CPython`'s `vector_norm`: squares and sums keep their
/// rounding error, and the square root gets one correction step. Magnitudes
/// outside `1e±300`, which no distance reaches, use [`f64::hypot`].
pub(super) fn python_hypot(x: f64, y: f64) -> f64 {
    let largest: f64 = x.abs().max(y.abs());
    if !(1e-300..=1e300).contains(&largest) || x.is_nan() || y.is_nan() {
        return x.hypot(y);
    }
    let biased: u64 = largest.to_bits() >> 52;
    let scale: f64 = f64::from_bits((2045 - biased) << 52);
    let (mut sum, mut product_error, mut sum_error): (f64, f64, f64) = (1.0, 0.0, 0.0);
    let mut add = |left: f64, right: f64| -> f64 {
        let product: f64 = left * right;
        product_error += left.mul_add(right, -product);
        let (high, low): (f64, f64) = fast_sum(sum, product);
        sum = high;
        sum_error += low;
        sum - 1.0 + (product_error + sum_error)
    };
    let (x, y): (f64, f64) = (x.abs() * scale, y.abs() * scale);
    add(x, x);
    let root: f64 = add(y, y).sqrt();
    let rest: f64 = add(-root, root);
    (root + rest / (2.0 * root)) / scale
}

/// Python's `sum()` of floats, which since 3.12 compensates the rounding
/// error (Neumaier) instead of adding left to right.
pub(super) fn python_sum(values: impl Iterator<Item = f64>) -> f64 {
    let mut total: f64 = 0.0;
    let mut compensation: f64 = 0.0;
    for value in values {
        let next: f64 = total + value;
        compensation += if total.abs() >= value.abs() {
            (total - next) + value
        } else {
            (value - next) + total
        };
        total = next;
    }
    if compensation != 0.0 && compensation.is_finite() {
        total + compensation
    } else {
        total
    }
}

/// Python's `html.escape(value, quote=True)`: `&`, `<`, `>`, `"` and `'`.
pub(super) fn escape(value: &str) -> String {
    let mut escaped: String = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#x27;"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// Python's `text[start:end]`, offsets in code points.
pub(super) fn char_slice(text: &str, start: usize, end: usize) -> String {
    text.chars()
        .skip(start)
        .take(end.saturating_sub(start))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{python_hypot, python_mod, python_sum};

    #[test]
    fn float_mod_takes_the_divisor_sign() {
        assert_eq!(python_mod(-1.0, 360.0).to_bits(), 359.0_f64.to_bits());
        assert_eq!(python_mod(720.0, 360.0).to_bits(), 0.0_f64.to_bits());
        assert_eq!(python_mod(1.0, -360.0).to_bits(), (-359.0_f64).to_bits());
    }

    #[test]
    fn sum_compensates_like_python() {
        assert_eq!(
            python_sum([0.1; 10].into_iter()).to_bits(),
            1.0_f64.to_bits()
        );
        assert_eq!(python_sum(std::iter::empty()).to_bits(), 0.0_f64.to_bits());
    }

    #[test]
    fn hypot_matches_python() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../tests/fixtures/geo_roads.json"))
                .expect("fixture");
        let cases: Vec<[f64; 3]> =
            serde_json::from_str(fixture["hypot"].as_str().expect("text")).expect("vectors");
        assert!(cases.len() > 1000);
        for [x, y, expected] in cases {
            assert_eq!(
                python_hypot(x, y).to_bits(),
                expected.to_bits(),
                "hypot({x}, {y})"
            );
        }
    }
}
