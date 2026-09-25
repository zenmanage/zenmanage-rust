use crate::types::{FlagData, FlagTarget, FlagType, PrimitiveValue, RolloutData, Rule};

/// Public flag value type returned by typed accessors.
#[derive(Clone, Debug, PartialEq)]
pub enum FlagValue {
    Boolean(bool),
    String(String),
    Number(f64),
    Json(serde_json::Value),
}

impl From<bool> for FlagValue {
    fn from(value: bool) -> Self {
        Self::Boolean(value)
    }
}

impl From<String> for FlagValue {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

impl From<&str> for FlagValue {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

impl From<f64> for FlagValue {
    fn from(value: f64) -> Self {
        Self::Number(value)
    }
}

impl From<i32> for FlagValue {
    fn from(value: i32) -> Self {
        Self::Number(value as f64)
    }
}

impl From<serde_json::Value> for FlagValue {
    /// Types a `serde_json::Value` default the same way the rest of the
    /// fleet does: scalars map to the matching primitive variant, and
    /// objects/arrays (plus `null`, which has no primitive equivalent) map
    /// to `Json` so an object/array-shaped default is synthesized as a
    /// `json`-typed flag instead of being stringified.
    fn from(value: serde_json::Value) -> Self {
        match value {
            serde_json::Value::Bool(v) => Self::Boolean(v),
            serde_json::Value::Number(v) => Self::Number(v.as_f64().unwrap_or(0.0)),
            serde_json::Value::String(v) => Self::String(v),
            serde_json::Value::Null
            | serde_json::Value::Array(_)
            | serde_json::Value::Object(_) => Self::Json(value),
        }
    }
}

impl FlagValue {
    pub fn as_string(&self) -> String {
        match self {
            Self::Boolean(v) => v.to_string(),
            Self::String(v) => v.clone(),
            Self::Number(v) => v.to_string(),
            Self::Json(_) => String::new(),
        }
    }

    pub fn as_bool(&self) -> bool {
        match self {
            Self::Boolean(v) => *v,
            Self::String(v) => !v.is_empty(),
            Self::Number(v) => *v != 0.0,
            Self::Json(_) => true,
        }
    }

    pub fn as_number(&self) -> f64 {
        match self {
            Self::Boolean(v) => {
                if *v {
                    1.0
                } else {
                    0.0
                }
            }
            Self::String(v) => v.parse::<f64>().unwrap_or(0.0),
            Self::Number(v) => *v,
            Self::Json(_) => 0.0,
        }
    }

    /// Returns the decoded JSON value for a `json`-typed flag. Calling this
    /// on any other type never attempts a lossy conversion -- it returns
    /// `serde_json::Value::Null` as the safe "no value" fallback, matching
    /// how the other typed accessors return a safe zero value (`""`, `0`)
    /// for a mismatched type. Both JSON objects and JSON arrays are valid
    /// decoded shapes.
    pub fn as_json(&self) -> serde_json::Value {
        match self {
            Self::Json(v) => v.clone(),
            _ => serde_json::Value::Null,
        }
    }
}

/// Runtime flag wrapper with typed access helpers.
#[derive(Clone, Debug, PartialEq)]
pub struct Flag {
    inner: FlagData,
}

impl Flag {
    pub fn from_data(inner: FlagData) -> Self {
        Self { inner }
    }

    pub fn key(&self) -> &str {
        &self.inner.key
    }

    pub fn name(&self) -> &str {
        &self.inner.name
    }

    pub fn flag_type(&self) -> &FlagType {
        &self.inner.flag_type
    }

    pub fn target(&self) -> &FlagTarget {
        &self.inner.target
    }

    pub fn rules(&self) -> &[Rule] {
        &self.inner.rules
    }

    pub fn rollout(&self) -> Option<&RolloutData> {
        self.inner.rollout.as_ref()
    }

    pub fn into_data(self) -> FlagData {
        self.inner
    }

    pub fn is_enabled(&self) -> bool {
        if self.inner.flag_type != FlagType::Boolean {
            return false;
        }

        self.as_bool()
    }

    pub fn as_bool(&self) -> bool {
        self.value().as_bool()
    }

    pub fn as_string(&self) -> String {
        self.value().as_string()
    }

    pub fn as_number(&self) -> f64 {
        self.value().as_number()
    }

    pub fn as_json(&self) -> serde_json::Value {
        self.value().as_json()
    }

    pub fn value(&self) -> FlagValue {
        let v: &PrimitiveValue = &self.inner.target.value.value;
        if let Some(boolean) = v.boolean {
            return FlagValue::Boolean(boolean);
        }
        if let Some(number) = v.number {
            return FlagValue::Number(number);
        }
        if let Some(string) = &v.string {
            return FlagValue::String(string.clone());
        }
        if let Some(json) = &v.json {
            return FlagValue::Json(json.clone());
        }

        FlagValue::String(String::new())
    }

    pub fn from_default(key: impl Into<String>, default_value: impl Into<FlagValue>) -> Self {
        let key = key.into();
        let (flag_type, primitive) = match default_value.into() {
            FlagValue::Boolean(v) => (
                FlagType::Boolean,
                PrimitiveValue {
                    boolean: Some(v),
                    string: None,
                    number: None,
                    json: None,
                },
            ),
            FlagValue::String(v) => (
                FlagType::String,
                PrimitiveValue {
                    boolean: None,
                    string: Some(v),
                    number: None,
                    json: None,
                },
            ),
            FlagValue::Number(v) => (
                FlagType::Number,
                PrimitiveValue {
                    boolean: None,
                    string: None,
                    number: Some(v),
                    json: None,
                },
            ),
            FlagValue::Json(v) => (
                FlagType::Json,
                PrimitiveValue {
                    boolean: None,
                    string: None,
                    number: None,
                    json: Some(v),
                },
            ),
        };

        Self {
            inner: FlagData {
                version: "1".to_owned(),
                flag_type,
                key: key.clone(),
                name: key,
                target: FlagTarget {
                    version: None,
                    expired_at: None,
                    published_at: None,
                    scheduled_at: None,
                    value: crate::types::RuleValue {
                        version: None,
                        value: primitive,
                    },
                },
                rules: Vec::new(),
                rollout: None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flag_with(flag_type: FlagType, value: PrimitiveValue) -> Flag {
        Flag::from_data(FlagData {
            version: "1".to_owned(),
            flag_type,
            key: "test-flag".to_owned(),
            name: "test-flag".to_owned(),
            target: FlagTarget {
                version: None,
                expired_at: None,
                published_at: None,
                scheduled_at: None,
                value: crate::types::RuleValue {
                    version: None,
                    value,
                },
            },
            rules: Vec::new(),
            rollout: None,
        })
    }

    fn boolean_value(v: bool) -> PrimitiveValue {
        PrimitiveValue {
            boolean: Some(v),
            string: None,
            number: None,
            json: None,
        }
    }

    fn string_value(v: &str) -> PrimitiveValue {
        PrimitiveValue {
            boolean: None,
            string: Some(v.to_owned()),
            number: None,
            json: None,
        }
    }

    fn number_value(v: f64) -> PrimitiveValue {
        PrimitiveValue {
            boolean: None,
            string: None,
            number: Some(v),
            json: None,
        }
    }

    fn json_value(v: serde_json::Value) -> PrimitiveValue {
        PrimitiveValue {
            boolean: None,
            string: None,
            number: None,
            json: Some(v),
        }
    }

    // --- Baseline coverage for the existing boolean/string/number accessors ---

    #[test]
    fn creates_flag_from_default() {
        let flag = Flag::from_default("beta", true);
        assert_eq!(flag.key(), "beta");
        assert!(flag.is_enabled());
    }

    #[test]
    fn boolean_flag_accessors() {
        let flag = flag_with(FlagType::Boolean, boolean_value(true));
        assert!(flag.is_enabled());
        assert!(flag.as_bool());
        assert_eq!(flag.as_string(), "true");
        assert_eq!(flag.as_number(), 1.0);
        assert_eq!(flag.as_json(), serde_json::Value::Null);

        let off = flag_with(FlagType::Boolean, boolean_value(false));
        assert!(!off.is_enabled());
        assert!(!off.as_bool());
        assert_eq!(off.as_number(), 0.0);
    }

    #[test]
    fn string_flag_accessors() {
        let flag = flag_with(FlagType::String, string_value("control"));
        assert_eq!(flag.as_string(), "control");
        assert!(flag.as_bool(), "non-empty string is truthy");
        assert_eq!(flag.as_number(), 0.0, "non-numeric string parses to 0");
        assert_eq!(flag.as_json(), serde_json::Value::Null);

        let numeric_string = flag_with(FlagType::String, string_value("42"));
        assert_eq!(numeric_string.as_number(), 42.0);

        let empty = flag_with(FlagType::String, string_value(""));
        assert!(!empty.as_bool(), "empty string is falsy");
    }

    #[test]
    fn number_flag_accessors() {
        let flag = flag_with(FlagType::Number, number_value(42.0));
        assert_eq!(flag.as_number(), 42.0);
        assert_eq!(flag.as_string(), "42");
        assert!(flag.as_bool(), "non-zero number is truthy");
        assert_eq!(flag.as_json(), serde_json::Value::Null);

        let zero = flag_with(FlagType::Number, number_value(0.0));
        assert!(!zero.as_bool(), "zero is falsy");
    }

    #[test]
    fn is_enabled_returns_false_for_non_boolean_flags_regardless_of_value() {
        // A truthy string/number value on a non-boolean flag must not make
        // `is_enabled()` return true -- only `as_bool()` does lossy coercion.
        let truthy_string = flag_with(FlagType::String, string_value("yes"));
        assert!(!truthy_string.is_enabled());
        assert!(truthy_string.as_bool());

        let nonzero_number = flag_with(FlagType::Number, number_value(7.0));
        assert!(!nonzero_number.is_enabled());
        assert!(nonzero_number.as_bool());
    }

    #[test]
    fn value_falls_back_to_empty_string_when_no_primitive_field_is_set() {
        let flag = flag_with(
            FlagType::String,
            PrimitiveValue {
                boolean: None,
                string: None,
                number: None,
                json: None,
            },
        );
        assert_eq!(flag.value(), FlagValue::String(String::new()));
    }

    #[test]
    fn from_default_types_string_and_number_values() {
        let string_flag = Flag::from_default("greeting", "hello");
        assert_eq!(string_flag.flag_type(), &FlagType::String);
        assert_eq!(string_flag.as_string(), "hello");

        let number_flag = Flag::from_default("limit", 5.0);
        assert_eq!(number_flag.flag_type(), &FlagType::Number);
        assert_eq!(number_flag.as_number(), 5.0);
    }

    // --- json flag type coverage ---

    #[test]
    fn as_json_decodes_object_values() {
        let payload = serde_json::json!({"limit": 5, "enabled": true});
        let flag = flag_with(FlagType::Json, json_value(payload.clone()));
        assert_eq!(flag.flag_type(), &FlagType::Json);
        assert_eq!(flag.as_json(), payload);
    }

    #[test]
    fn as_json_decodes_array_values() {
        let payload = serde_json::json!([1, 2, 3]);
        let flag = flag_with(FlagType::Json, json_value(payload.clone()));
        assert_eq!(flag.as_json(), payload);
    }

    #[test]
    fn as_json_on_non_json_flags_returns_null_safe_fallback() {
        let boolean_flag = flag_with(FlagType::Boolean, boolean_value(true));
        assert_eq!(boolean_flag.as_json(), serde_json::Value::Null);

        let string_flag = flag_with(FlagType::String, string_value("hi"));
        assert_eq!(string_flag.as_json(), serde_json::Value::Null);

        let number_flag = flag_with(FlagType::Number, number_value(1.0));
        assert_eq!(number_flag.as_json(), serde_json::Value::Null);
    }

    #[test]
    fn json_flag_other_accessors_use_safe_fallbacks_not_lossy_conversion() {
        let flag = flag_with(FlagType::Json, json_value(serde_json::json!({"a": 1})));
        assert!(flag.as_bool(), "a present json value is treated as truthy");
        assert_eq!(flag.as_string(), "");
        assert_eq!(flag.as_number(), 0.0);
        assert!(
            !flag.is_enabled(),
            "is_enabled is false for any non-boolean flag"
        );
    }

    #[test]
    fn from_default_types_object_and_array_values_as_json_not_string() {
        let object_default = Flag::from_default("theme", serde_json::json!({"mode": "dark"}));
        assert_eq!(object_default.flag_type(), &FlagType::Json);
        assert_eq!(
            object_default.as_json(),
            serde_json::json!({"mode": "dark"})
        );
        assert_eq!(
            object_default.as_string(),
            "",
            "an object default must not be stringified"
        );

        let array_default = Flag::from_default("tags", serde_json::json!(["a", "b"]));
        assert_eq!(array_default.flag_type(), &FlagType::Json);
        assert_eq!(array_default.as_json(), serde_json::json!(["a", "b"]));
    }

    #[test]
    fn from_default_scalar_json_values_still_type_as_their_primitive() {
        // A serde_json::Value default that happens to be a scalar should
        // resolve to the matching primitive variant, not Json -- only
        // object/array (and null) shapes need the json wrapper.
        let bool_default = Flag::from_default("flag", serde_json::json!(true));
        assert_eq!(bool_default.flag_type(), &FlagType::Boolean);
        assert!(bool_default.is_enabled());

        let number_default = Flag::from_default("flag", serde_json::json!(3));
        assert_eq!(number_default.flag_type(), &FlagType::Number);
        assert_eq!(number_default.as_number(), 3.0);

        let string_default = Flag::from_default("flag", serde_json::json!("hi"));
        assert_eq!(string_default.flag_type(), &FlagType::String);
        assert_eq!(string_default.as_string(), "hi");
    }

    #[test]
    fn from_default_null_json_value_types_as_json() {
        let null_default = Flag::from_default("flag", serde_json::Value::Null);
        assert_eq!(null_default.flag_type(), &FlagType::Json);
        assert_eq!(null_default.as_json(), serde_json::Value::Null);
    }
}
