//! What a check reads: Python's `getattr(context, name, None)` and the
//! field default a settings class declares.

use serde_json::{Map, Value};

/// The object a check inspects, usually the settings.
///
/// Python's checks read the settings with `getattr` and the class's
/// `model_fields`; here those are two methods. Implemented for every
/// settings struct (feature `settings`) and for a JSON object, the
/// `SimpleNamespace` of a test or of settings that are not a
/// [`BaseAppSettings`](crate::settings::BaseAppSettings).
pub trait CheckContext {
    /// The value of `name`, or `None` when the context has no such
    /// attribute or it holds `None` (`null`).
    fn attribute(&self, name: &str) -> Option<Value>;

    /// The default the context's settings class declares for `name`.
    ///
    /// `None` when there is none to compare against: the context is not a
    /// settings struct, the field is unknown or required. The default
    /// implementation declares nothing.
    fn declared_default(&self, name: &str) -> Option<Value> {
        let _ = name;
        None
    }
}

impl CheckContext for Map<String, Value> {
    fn attribute(&self, name: &str) -> Option<Value> {
        self.get(name).filter(|value| !value.is_null()).cloned()
    }
}

#[cfg(feature = "settings")]
impl<T: crate::settings::BaseAppSettings> CheckContext for T {
    /// The field of that variable name, as `model_dump(mode="json")`
    /// writes it, but a `SecretStr` reads its value: the checks compare
    /// `get_secret_value()`, as Python's `check_secrets`.
    fn attribute(&self, name: &str) -> Option<Value> {
        crate::settings::with_revealed_secrets(|| self.model_dump())
            .shift_remove(name)
            .filter(|value| !value.is_null())
    }

    /// The default `name` takes when the variable is absent: the struct is
    /// parsed again from its own values without that one.
    ///
    /// `None` when the field is unknown or required. Unlike Python, which
    /// declines a `default_factory`, a factory default is reported: the
    /// Rust derive does not tell the two apart.
    fn declared_default(&self, name: &str) -> Option<Value> {
        crate::settings::with_revealed_secrets(|| {
            let mut values: Map<String, Value> = self.model_dump();
            values.shift_remove(name)?;
            let input: Value = Value::Object(values.clone());
            let mut errors: crate::schemas::input::InputErrors =
                crate::schemas::input::InputErrors::default();
            let parsed: Option<T> = T::from_object(&values, &mut errors, &input);
            errors.finish(parsed).ok()?.model_dump().shift_remove(name)
        })
    }
}
