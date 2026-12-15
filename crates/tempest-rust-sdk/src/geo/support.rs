//! Python built-ins the geo port reproduces: float `%`, `sum()`,
//! `html.escape` and string slicing by code point.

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
    use super::{python_mod, python_sum};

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
}
