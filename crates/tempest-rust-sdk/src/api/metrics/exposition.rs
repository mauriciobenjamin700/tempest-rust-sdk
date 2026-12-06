//! The Prometheus text format, as `prometheus_client.generate_latest`
//! writes it, byte for byte.

use std::fmt::Write;

use super::registry::{Family, MetricKind, escape_name};
use crate::python::repr_float;

/// The `Content-Type` of the `/metrics` answer: `prometheus_client`'s
/// `CONTENT_TYPE_LATEST`.
///
/// Ported from `prometheus_client`'s `CONTENT_TYPE_LATEST` (0.26).
pub const CONTENT_TYPE_LATEST: &str = "text/plain; version=1.0.0; charset=utf-8";

/// `prometheus_client.utils.floatToGoString`: Python's `repr`, `+Inf`,
/// `-Inf` and `NaN`, and the Go exponent form for positive values of
/// seven or more integer digits (`1.7650656e+09`).
pub(super) fn float_to_go_string(value: f64) -> String {
    if value == f64::INFINITY {
        return "+Inf".to_owned();
    }
    if value == f64::NEG_INFINITY {
        return "-Inf".to_owned();
    }
    if value.is_nan() {
        return "NaN".to_owned();
    }
    let text: String = repr_float(value);
    match text.find('.') {
        Some(dot) if value > 0.0 && dot > 6 => {
            let mantissa: String = format!("{}.{}{}", &text[..1], &text[1..dot], &text[dot + 1..]);
            let mantissa: &str = mantissa.trim_end_matches(['0', '.']);
            format!("{mantissa}e+{:02}", dot - 1)
        }
        _ => text,
    }
}

fn escape_help(text: &str) -> String {
    text.replace('\\', r"\\").replace('\n', r"\n")
}

fn escape_label_value(text: &str) -> String {
    text.replace('\\', r"\\")
        .replace('\n', r"\n")
        .replace('"', "\\\"")
}

fn sample_line(output: &mut String, name: &str, labels: &[(&str, &str)], value: f64) {
    let mut sorted: Vec<&(&str, &str)> = labels.iter().collect();
    sorted.sort_by(|left, right| left.0.cmp(right.0));
    output.push_str(&escape_name(name, true));
    if !sorted.is_empty() {
        let pairs: Vec<String> = sorted
            .iter()
            .map(|(label, value)| {
                format!(
                    "{}=\"{}\"",
                    escape_name(label, false),
                    escape_label_value(value)
                )
            })
            .collect();
        let _ = write!(output, "{{{}}}", pairs.join(","));
    }
    let _ = writeln!(output, " {}", float_to_go_string(value));
}

fn header(output: &mut String, name: &str, documentation: &str, type_name: &str) {
    let escaped: String = escape_name(name, true);
    let _ = writeln!(output, "# HELP {escaped} {}", escape_help(documentation));
    let _ = writeln!(output, "# TYPE {escaped} {type_name}");
}

pub(super) fn render_family(family: &Family, output: &mut String) {
    let exposed: String = match family.kind {
        MetricKind::Counter => format!("{}_total", family.name),
        MetricKind::Gauge | MetricKind::Histogram => family.name.clone(),
    };
    header(
        output,
        &exposed,
        &family.documentation,
        family.kind.type_name(),
    );
    let mut created: String = String::new();
    for (values, series) in family.snapshot() {
        let labels: Vec<(&str, &str)> = family
            .labelnames
            .iter()
            .map(String::as_str)
            .zip(values.iter().map(String::as_str))
            .collect();
        let value = series.read();
        match family.kind {
            MetricKind::Counter => sample_line(output, &exposed, &labels, value.value),
            MetricKind::Gauge => sample_line(output, &family.name, &labels, value.value),
            MetricKind::Histogram => {
                let mut accumulated: f64 = 0.0;
                let bucket_name: String = format!("{}_bucket", family.name);
                for (bound, count) in family.upper_bounds.iter().zip(&value.buckets) {
                    accumulated += count;
                    let le: String = float_to_go_string(*bound);
                    let mut with_le: Vec<(&str, &str)> = labels.clone();
                    with_le.push(("le", &le));
                    sample_line(output, &bucket_name, &with_le, accumulated);
                }
                sample_line(
                    output,
                    &format!("{}_count", family.name),
                    &labels,
                    accumulated,
                );
                if family
                    .upper_bounds
                    .first()
                    .is_some_and(|first| *first >= 0.0)
                {
                    sample_line(output, &format!("{}_sum", family.name), &labels, value.sum);
                }
            }
        }
        if family.kind != MetricKind::Gauge {
            sample_line(
                &mut created,
                &format!("{}_created", family.name),
                &labels,
                series.created,
            );
        }
    }
    if !created.is_empty() {
        header(
            output,
            &format!("{}_created", family.name),
            &family.documentation,
            "gauge",
        );
        output.push_str(&created);
    }
}

#[cfg(test)]
mod tests {
    use super::float_to_go_string;

    #[test]
    fn go_strings_follow_prometheus_client() {
        assert_eq!(float_to_go_string(1.0), "1.0");
        assert_eq!(float_to_go_string(0.005), "0.005");
        assert_eq!(float_to_go_string(1_765_065_600.0), "1.7650656e+09");
        assert_eq!(float_to_go_string(1_000_000.0), "1e+06");
        assert_eq!(float_to_go_string(123_456.0), "123456.0");
        assert_eq!(float_to_go_string(-1_765_065_600.5), "-1765065600.5");
        assert_eq!(float_to_go_string(f64::INFINITY), "+Inf");
    }
}
