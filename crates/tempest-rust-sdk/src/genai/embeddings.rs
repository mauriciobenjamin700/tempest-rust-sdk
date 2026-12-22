//! The arithmetic of vectors, bit for bit as Python's: the pure part of
//! `tempest_fastapi_sdk.genai.embeddings`.

use super::error::GenAiError;

/// `CPython` 3.12+'s `sum()` over floats: Neumaier's compensated summation.
pub(super) fn float_sum(values: impl IntoIterator<Item = f64>) -> f64 {
    let mut high: f64 = 0.0;
    let mut low: f64 = 0.0;
    for value in values {
        let total: f64 = high + value;
        low += if high.abs() >= value.abs() {
            (high - total) + value
        } else {
            (value - total) + high
        };
        high = total;
    }
    if low != 0.0 && low.is_finite() {
        high + low
    } else {
        high
    }
}

/// The dot product of two vectors.
///
/// # Errors
///
/// [`GenAiError::Invalid`] when the dimensions differ.
pub(super) fn dot(left: &[f64], right: &[f64]) -> Result<f64, GenAiError> {
    if left.len() != right.len() {
        return Err(GenAiError::Invalid(format!(
            "vectors differ in length: {} vs {}",
            left.len(),
            right.len()
        )));
    }
    Ok(float_sum(left.iter().zip(right).map(|(a, b)| a * b)))
}

/// The Euclidean length of a vector.
fn norm(vector: &[f64]) -> f64 {
    float_sum(vector.iter().map(|component| component * component)).sqrt()
}

/// The cosine similarity of two vectors, in `[-1, 1]`: higher means more
/// similar, `0.0` when either vector is zero.
///
/// ```
/// use tempest_rust_sdk::genai::cosine_similarity;
///
/// # fn main() -> Result<(), tempest_rust_sdk::genai::GenAiError> {
/// assert!(cosine_similarity(&[1.0, 0.0], &[1.0, 0.1])? > 0.99);
/// assert!(cosine_similarity(&[1.0], &[1.0, 0.0]).is_err());
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// [`GenAiError::Invalid`] when the dimensions differ.
pub fn cosine_similarity(left: &[f64], right: &[f64]) -> Result<f64, GenAiError> {
    let product: f64 = dot(left, right)?;
    let (left_norm, right_norm): (f64, f64) = (norm(left), norm(right));
    if left_norm == 0.0 || right_norm == 0.0 {
        return Ok(0.0);
    }
    Ok(product / (left_norm * right_norm))
}

/// `vector` scaled to unit length; the zero vector unchanged.
pub(super) fn normalized(vector: Vec<f64>) -> Vec<f64> {
    let length: f64 = norm(&vector);
    if length == 0.0 {
        return vector;
    }
    vector
        .into_iter()
        .map(|component| component / length)
        .collect()
}

/// Order two scores from high to low; a NaN ties with everything, so a
/// stable sort leaves it where it is.
pub(super) fn descending(left: f64, right: f64) -> std::cmp::Ordering {
    right
        .partial_cmp(&left)
        .unwrap_or(std::cmp::Ordering::Equal)
}

#[cfg(test)]
mod tests {
    use super::float_sum;

    #[test]
    fn the_sum_is_compensated_as_python_does() {
        assert_eq!(
            float_sum([0.1; 10]).to_bits(),
            1.0f64.to_bits(),
            "a plain loop gives 0.9999999999999999"
        );
        assert_eq!(float_sum([1e100, 1.0, -1e100]).to_bits(), 1.0f64.to_bits());
        assert!(float_sum([f64::MAX, f64::MAX]).is_infinite());
    }
}
