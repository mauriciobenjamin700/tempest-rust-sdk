//! Color helpers: the port of `tempest_fastapi_sdk.utils.color`.

/// Relative luminance above which a background takes dark text.
///
/// Ported from tempest-fastapi-sdk's `LIGHT_BACKGROUND_THRESHOLD`.
const LIGHT_BACKGROUND_THRESHOLD: f64 = 0.5;

/// Python's `relative_luminance`: `None` for a color that is not hex.
pub(crate) fn relative_luminance(color: &str) -> Option<f64> {
    let raw: &str = color.trim().strip_prefix('#')?;
    if !(raw.len() == 3 || raw.len() == 6) || !raw.chars().all(|digit| digit.is_ascii_hexdigit()) {
        return None;
    }
    let expanded: String = if raw.len() == 3 {
        raw.chars().flat_map(|digit| [digit, digit]).collect()
    } else {
        raw.to_owned()
    };
    let channel = |index: usize| -> f64 {
        let value: f64 =
            f64::from(u8::from_str_radix(&expanded[index..index + 2], 16).unwrap_or(0)) / 255.0;
        if value <= 0.039_28 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    Some(0.2126 * channel(0) + 0.7152 * channel(2) + 0.0722 * channel(4))
}

/// Whether a background needs dark text: Python's `is_light`.
pub(crate) fn is_light(color: &str) -> bool {
    relative_luminance(color).is_some_and(|luminance| luminance > LIGHT_BACKGROUND_THRESHOLD)
}

#[cfg(test)]
mod tests {
    use super::{is_light, relative_luminance};

    #[test]
    fn hex_colors_are_read_and_others_refused() {
        assert!(is_light("#ffffff"));
        assert!(is_light("#fff"));
        assert!(!is_light("#111827"));
        assert!(!is_light("white"));
        assert_eq!(relative_luminance("#12345"), None);
    }
}
