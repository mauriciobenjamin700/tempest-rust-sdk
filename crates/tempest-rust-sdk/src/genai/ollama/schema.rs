//! The schema sent as `format`.

use serde_json::Value;

/// The schema with every object requiring all its properties.
///
/// `required` lists only the fields without a default, and the daemon lets
/// the model leave out the others: the default then fills the gap and the
/// answer is wrong without a sign of it. An optional field stays nullable,
/// so the model says `null`. Python's `_require_every_property`.
pub(super) fn require_every_property(mut schema: Value) -> Value {
    require_node_properties(&mut schema);
    schema
}

fn require_node_properties(node: &mut Value) {
    let Value::Object(node) = node else {
        return;
    };
    if let Some(Value::Object(properties)) = node.get_mut("properties") {
        properties.values_mut().for_each(require_node_properties);
        let names: Value = properties.keys().map(String::as_str).collect();
        node.insert("required".to_owned(), names);
    }
    for keyword in ["$defs", "definitions"] {
        if let Some(Value::Object(children)) = node.get_mut(keyword) {
            children.values_mut().for_each(require_node_properties);
        }
    }
    for keyword in ["anyOf", "allOf", "oneOf", "prefixItems"] {
        if let Some(Value::Array(children)) = node.get_mut(keyword) {
            children.iter_mut().for_each(require_node_properties);
        }
    }
    for keyword in ["items", "additionalProperties", "not"] {
        if let Some(child) = node.get_mut(keyword) {
            require_node_properties(child);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::require_every_property;

    /// Same schemas, same bytes as Python's `_require_every_property`.
    #[test]
    fn every_property_is_required_as_in_python() {
        let fixture: Value =
            serde_json::from_str(include_str!("../../../tests/fixtures/genai_ollama.json"))
                .expect("fixture");
        for case in fixture["schemas"].as_array().expect("cases") {
            let read = |index: usize| -> Value {
                serde_json::from_str(case[index].as_str().expect("text")).expect("schema")
            };
            assert_eq!(
                require_every_property(read(0)).to_string(),
                read(1).to_string()
            );
        }
    }
}
