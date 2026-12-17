use crate::types::{FlagData, FlagTarget, FlagType, PrimitiveValue, RolloutData, Rule};

/// Public flag value type returned by typed accessors.
#[derive(Clone, Debug, PartialEq)]
pub enum FlagValue {
    /// The value of a `boolean` flag.
    Boolean(bool),
    /// The value of a `string` flag.
    String(String),
    /// The value of a `number` flag.
    Number(f64),
    /// The decoded value of a `json` flag.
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
    /// The text of a string value. Every other type returns `""`; nothing is
    /// converted.
    pub fn as_string(&self) -> String {
        match self {
            Self::String(v) => v.clone(),
            _ => String::new(),
        }
    }

    /// The value of a boolean. Every other type returns `true`, whatever it
    /// holds, matching the other Zenmanage SDKs. Use [`Flag::is_enabled`] to
    /// ask whether a boolean flag is on.
    pub fn as_bool(&self) -> bool {
        match self {
            Self::Boolean(v) => *v,
            _ => true,
        }
    }

    /// The value of a number. Every other type returns `0`; nothing is
    /// converted.
    pub fn as_number(&self) -> f64 {
        match self {
            Self::Number(v) => *v,
            _ => 0.0,
        }
    }

    /// The decoded value of a `json` flag, an object or an array. Every other
    /// type returns an empty object.
    pub fn as_json(&self) -> serde_json::Value {
        match self {
            Self::Json(v) => v.clone(),
            _ => serde_json::Value::Object(serde_json::Map::new()),
        }
    }
}

/// Runtime flag wrapper with typed access helpers.
#[derive(Clone, Debug, PartialEq)]
pub struct Flag {
    inner: FlagData,
}

impl Flag {
    /// Wraps a flag payload.
    pub fn from_data(inner: FlagData) -> Self {
        Self { inner }
    }

    /// The key used to look the flag up.
    pub fn key(&self) -> &str {
        &self.inner.key
    }

    /// The display name.
    pub fn name(&self) -> &str {
        &self.inner.name
    }

    /// The flag's type.
    pub fn flag_type(&self) -> &FlagType {
        &self.inner.flag_type
    }

    /// The target holding the flag's current value. `None` for a flag with no value of its
    /// own, which is only served inside its rollout.
    pub fn target(&self) -> Option<&FlagTarget> {
        self.inner.target.as_ref()
    }

    /// The flag's targeting rules.
    pub fn rules(&self) -> &[Rule] {
        &self.inner.rules
    }

    /// The active percentage rollout, if there is one.
    pub fn rollout(&self) -> Option<&RolloutData> {
        self.inner.rollout.as_ref()
    }

    /// The underlying payload.
    pub fn into_data(self) -> FlagData {
        self.inner
    }

    /// Whether this is a boolean flag that is on. `false` for every other type.
    pub fn is_enabled(&self) -> bool {
        if self.inner.flag_type != FlagType::Boolean {
            return false;
        }

        self.as_bool()
    }

    /// See [`FlagValue::as_bool`].
    pub fn as_bool(&self) -> bool {
        self.value().as_bool()
    }

    /// See [`FlagValue::as_string`].
    pub fn as_string(&self) -> String {
        self.value().as_string()
    }

    /// See [`FlagValue::as_number`].
    pub fn as_number(&self) -> f64 {
        self.value().as_number()
    }

    /// See [`FlagValue::as_json`].
    pub fn as_json(&self) -> serde_json::Value {
        self.value().as_json()
    }

    /// The flag's value with its type.
    pub fn value(&self) -> FlagValue {
        let Some(target) = &self.inner.target else {
            return FlagValue::String(String::new());
        };
        let v: &PrimitiveValue = &target.value.value;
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

    /// A flag standing in for one that couldn't be resolved, typed after `default_value`.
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
                target: Some(FlagTarget {
                    version: None,
                    expired_at: None,
                    published_at: None,
                    scheduled_at: None,
                    value: crate::types::RuleValue {
                        version: None,
                        value: primitive,
                    },
                }),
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
            target: Some(FlagTarget {
                version: None,
                expired_at: None,
                published_at: None,
                scheduled_at: None,
                value: crate::types::RuleValue {
                    version: None,
                    value,
                },
            }),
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
        assert_eq!(flag.as_string(), "");
        assert_eq!(flag.as_number(), 0.0);
        assert_eq!(flag.as_json(), serde_json::json!({}));

        let off = flag_with(FlagType::Boolean, boolean_value(false));
        assert!(!off.is_enabled());
        assert!(!off.as_bool());
    }

    #[test]
    fn string_flag_accessors() {
        let flag = flag_with(FlagType::String, string_value("control"));
        assert_eq!(flag.as_string(), "control");
        assert!(flag.as_bool());
        assert_eq!(flag.as_number(), 0.0);
        assert_eq!(flag.as_json(), serde_json::json!({}));

        let numeric_string = flag_with(FlagType::String, string_value("42"));
        assert_eq!(numeric_string.as_number(), 0.0, "text is never parsed");

        let empty = flag_with(FlagType::String, string_value(""));
        assert!(empty.as_bool(), "as_bool is true for every non-boolean");
    }

    #[test]
    fn number_flag_accessors() {
        let flag = flag_with(FlagType::Number, number_value(42.0));
        assert_eq!(flag.as_number(), 42.0);
        assert_eq!(flag.as_string(), "");
        assert!(flag.as_bool());
        assert_eq!(flag.as_json(), serde_json::json!({}));

        let zero = flag_with(FlagType::Number, number_value(0.0));
        assert!(zero.as_bool(), "as_bool is true for every non-boolean");
    }

    #[test]
    fn is_enabled_returns_false_for_non_boolean_flags_regardless_of_value() {
        // A string or number flag is never "enabled", although `as_bool()` is
        // true for it.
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
    fn as_json_on_non_json_flags_returns_an_empty_object() {
        for flag in [
            flag_with(FlagType::Boolean, boolean_value(true)),
            flag_with(FlagType::String, string_value("hi")),
            flag_with(FlagType::Number, number_value(1.0)),
        ] {
            assert_eq!(flag.as_json(), serde_json::json!({}));
        }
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
