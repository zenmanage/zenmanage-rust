use serde::{Deserialize, Serialize};

/// Primitive flag value as represented by the API.
///
/// A key this SDK release doesn't know, such as `{"duration": "PT5S"}`, and a
/// payload of the wrong shape under a key it does, such as an object under
/// `string`, is read as not set instead of failing the flag it is in. A flag
/// whose chosen value is not set for the flag's type can't be served, so it is
/// treated as missing.
#[derive(Clone, Debug, PartialEq, Serialize, Default)]
pub struct PrimitiveValue {
    /// Set for a boolean value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boolean: Option<bool>,
    /// Set for a string value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub string: Option<String>,
    /// Set for a number value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number: Option<f64>,
    /// Set for a JSON value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub json: Option<serde_json::Value>,
}

impl PrimitiveValue {
    /// Whether the value holds a value of the flag's type. The API keys a
    /// value by that type, so a value under any other key, or one this release
    /// can't read, can't be served.
    pub(crate) fn is_readable_as(&self, flag_type: &FlagType) -> bool {
        match flag_type {
            FlagType::Boolean => self.boolean.is_some(),
            FlagType::String => self.string.is_some(),
            FlagType::Number => self.number.is_some(),
            FlagType::Json => self
                .json
                .as_ref()
                .is_some_and(|json| json.is_object() || json.is_array()),
            FlagType::Unknown => false,
        }
    }
}

impl<'de> Deserialize<'de> for PrimitiveValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let map = serde_json::Map::<String, serde_json::Value>::deserialize(deserializer)?;

        // A payload that doesn't fit its key is not set, rather than an error.
        fn read<T: serde::de::DeserializeOwned>(
            map: &serde_json::Map<String, serde_json::Value>,
            key: &str,
        ) -> Option<T> {
            map.get(key).and_then(|value| T::deserialize(value).ok())
        }

        Ok(Self {
            boolean: read(&map, "boolean"),
            string: read(&map, "string"),
            number: read(&map, "number"),
            json: map.get("json").filter(|json| !json.is_null()).cloned(),
        })
    }
}

/// A value wrapper used in targets and rule values.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RuleValue {
    /// Identifier of this value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The value itself.
    pub value: PrimitiveValue,
}

/// Target payload for a flag.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FlagTarget {
    /// Identifier of this target.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// When the target expired.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expired_at: Option<String>,
    /// When the target was published.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    /// When the target is scheduled to be published.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled_at: Option<String>,
    /// The value the target serves.
    pub value: RuleValue,
}

/// Supported flag types.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum FlagType {
    /// `true` or `false`.
    Boolean,
    /// Text.
    String,
    /// A number.
    Number,
    /// A JSON object or array.
    Json,
    /// Any flag type this SDK release doesn't know about yet (for example a
    /// future type served before this SDK release understands it). Kept
    /// instead of failing deserialization so one unrecognized flag in a
    /// rules payload doesn't take the rest of the payload down with it;
    /// evaluation treats a flag with this type like a missing flag and
    /// falls back to the caller-provided default.
    #[serde(other)]
    Unknown,
}

/// Context or segment rule target object.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleContextTarget {
    /// The identifier of the targeted context.
    pub identifier: String,
    /// The type of the targeted context; `None` applies to any type.
    #[serde(default)]
    pub r#type: Option<String>,
}

/// Rule condition payload.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RuleCondition {
    /// The attribute name, or `context` or `segment`.
    pub attribute: String,
    /// The comparison to apply.
    pub operator: String,
    /// The values to compare against.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
}

impl<'de> serde::Deserialize<'de> for RuleCondition {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::{self, MapAccess, Visitor};
        use std::fmt;

        struct RuleConditionVisitor;

        impl<'de> Visitor<'de> for RuleConditionVisitor {
            type Value = RuleCondition;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("a RuleCondition object")
            }

            fn visit_map<M>(self, mut map: M) -> Result<Self::Value, M::Error>
            where
                M: MapAccess<'de>,
            {
                let mut attribute: Option<String> = None;
                let mut operator: Option<String> = None;
                let mut value: Option<serde_json::Value> = None;
                let mut selector: Option<String> = None;
                let mut selector_subtype: Option<String> = None;
                let mut comparer: Option<String> = None;
                let mut values: Option<serde_json::Value> = None;

                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "attribute" => attribute = Some(map.next_value()?),
                        "operator" => operator = Some(map.next_value()?),
                        "value" => value = Some(map.next_value()?),
                        "selector" => selector = Some(map.next_value()?),
                        "selector_subtype" => {
                            selector_subtype = map.next_value::<Option<String>>()?
                        }
                        "comparer" => comparer = Some(map.next_value()?),
                        "values" => values = Some(map.next_value()?),
                        _ => {
                            let _ = map.next_value::<serde_json::Value>()?;
                        }
                    }
                }

                // CDN format: selector/selector_subtype/comparer/values
                if let (Some(sel), Some(cmp)) = (selector, comparer) {
                    let attr = if sel == "attribute" {
                        selector_subtype.unwrap_or_else(|| sel.clone())
                    } else {
                        sel
                    };
                    return Ok(RuleCondition {
                        attribute: attr,
                        operator: cmp,
                        value: values,
                    });
                }

                // Legacy format: attribute/operator/value
                let attribute = attribute.ok_or_else(|| de::Error::missing_field("attribute"))?;
                let operator = operator.ok_or_else(|| de::Error::missing_field("operator"))?;
                Ok(RuleCondition {
                    attribute,
                    operator,
                    value,
                })
            }
        }

        deserializer.deserialize_map(RuleConditionVisitor)
    }
}

/// Rule entry on a flag.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    /// Identifier of this rule.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The description entered in Zenmanage.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The rule's condition.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub criteria: Option<RuleCondition>,
    /// Conditions that must all match; used instead of `criteria` when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clauses: Option<Vec<RuleCondition>>,
    /// Rules are tried from the lowest position up.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<i32>,
    /// The value served when the rule matches.
    pub value: RuleValue,
}

/// Rollout payload for active percentage rollouts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RolloutData {
    /// The target served inside the rollout.
    pub target: FlagTarget,
    /// The rules applied inside the rollout.
    #[serde(default)]
    pub rules: Vec<Rule>,
    /// How many of every 100 identifiers are included. Read from 0 to 100: a
    /// number outside that range is held to it, and a fraction is cut off.
    #[serde(deserialize_with = "deserialize_percentage")]
    pub percentage: u8,
    /// Mixed into the hash so each rollout picks its own identifiers.
    pub salt: String,
    /// The rollout state reported by the API.
    pub status: String,
}

/// Flag payload from the rules API.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FlagData {
    /// Identifier of this flag.
    pub version: String,
    /// The flag's type.
    #[serde(rename = "type")]
    pub flag_type: FlagType,
    /// The key used to look the flag up.
    pub key: String,
    /// The display name.
    pub name: String,
    /// The target served outside any rollout.
    pub target: FlagTarget,
    /// The rules applied outside any rollout.
    #[serde(default)]
    pub rules: Vec<Rule>,
    /// The active percentage rollout, if there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rollout: Option<RolloutData>,
}

/// Full rules response payload.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RulesResponse {
    /// Payload format version.
    pub version: String,
    /// The flags. One that can't be read is left out.
    #[serde(deserialize_with = "deserialize_flags")]
    pub flags: Vec<FlagData>,
}

fn deserialize_percentage<'de, D>(deserializer: D) -> Result<u8, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(f64::deserialize(deserializer)?.clamp(0.0, 100.0) as u8)
}

/// Parses flags one at a time so that a single flag this release can't read
/// (for example one with no published value, which the API sends as `[]`) is
/// skipped instead of failing the whole payload.
fn deserialize_flags<'de, D>(deserializer: D) -> Result<Vec<FlagData>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Vec::<serde_json::Value>::deserialize(deserializer)?;

    Ok(raw
        .into_iter()
        .filter_map(|value| match FlagData::deserialize(&value) {
            Ok(flag) => Some(flag),
            Err(error) => {
                let key = value
                    .get("key")
                    .and_then(|key| key.as_str())
                    .unwrap_or("<unknown>");
                log::warn!(
                    "zenmanage: flag \"{key}\" couldn't be read; skipping it and falling back \
                     to the caller-provided default: {error}"
                );
                None
            }
        })
        .collect())
}

/// Metadata API response used to discover the CDN path.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MetadataResponse {
    /// The location of the rules.
    pub data: MetadataData,
}

/// Where the rules are served from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MetadataData {
    /// Base URL of the CDN.
    pub cdn: String,
    /// Path of the environment's rules on the CDN.
    pub path: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_flag_types_deserialize_to_their_variant() {
        assert_eq!(
            serde_json::from_str::<FlagType>("\"boolean\"").unwrap(),
            FlagType::Boolean
        );
        assert_eq!(
            serde_json::from_str::<FlagType>("\"string\"").unwrap(),
            FlagType::String
        );
        assert_eq!(
            serde_json::from_str::<FlagType>("\"number\"").unwrap(),
            FlagType::Number
        );
        assert_eq!(
            serde_json::from_str::<FlagType>("\"json\"").unwrap(),
            FlagType::Json
        );
    }

    #[test]
    fn unrecognized_flag_type_deserializes_to_unknown_instead_of_erroring() {
        // Represents any future type this SDK release predates.
        assert_eq!(
            serde_json::from_str::<FlagType>("\"some-future-type\"").unwrap(),
            FlagType::Unknown
        );
    }

    #[test]
    fn a_flag_that_cannot_be_read_does_not_fail_the_payload() {
        let payload = r#"{
            "version": "2026-02-24",
            "flags": [
                {"version": "1", "type": "boolean", "key": "unpublished", "name": "n", "target": [], "rules": []},
                {"version": "1", "type": "boolean", "key": "no-value", "name": "n", "target": {"value": []}},
                {"key": "mangled"},
                "not an object",
                {"version": "1", "type": "boolean", "key": "ok", "name": "n",
                 "target": {"value": {"value": {"boolean": true}}}}
            ]
        }"#;

        let response: RulesResponse = serde_json::from_str(payload).unwrap();

        let keys: Vec<&str> = response
            .flags
            .iter()
            .map(|flag| flag.key.as_str())
            .collect();
        assert_eq!(keys, ["ok"]);
    }

    #[test]
    fn rule_conditions_read_the_delivered_selector_format() {
        let attribute: RuleCondition = serde_json::from_str(
            r#"{"selector": "attribute", "selector_subtype": "country", "comparer": "equal", "values": ["US"]}"#,
        )
        .unwrap();
        assert_eq!(attribute.attribute, "country");
        assert_eq!(attribute.operator, "equal");
        assert_eq!(attribute.value, Some(serde_json::json!(["US"])));

        let segment: RuleCondition = serde_json::from_str(
            r#"{"selector": "segment", "selector_subtype": null, "comparer": "in", "values": []}"#,
        )
        .unwrap();
        assert_eq!(segment.attribute, "segment");

        // The round trip through the cache uses the attribute/operator/value shape.
        let cached = serde_json::to_string(&attribute).unwrap();
        assert_eq!(
            serde_json::from_str::<RuleCondition>(&cached).unwrap(),
            attribute
        );
    }

    #[test]
    fn primitive_value_with_json_field_round_trips() {
        let value: PrimitiveValue =
            serde_json::from_str(r#"{"json": {"limit": 5, "flags": [1, 2]}}"#).unwrap();
        assert_eq!(
            value.json,
            Some(serde_json::json!({"limit": 5, "flags": [1, 2]}))
        );
        assert_eq!(value.boolean, None);
        assert_eq!(value.string, None);
        assert_eq!(value.number, None);
    }

    #[test]
    fn a_value_that_does_not_fit_its_key_is_read_as_not_set() {
        let value: PrimitiveValue = serde_json::from_str(
            r#"{"boolean": "maybe", "string": {"a": 1}, "number": [1], "json": null, "duration": "PT5S"}"#,
        )
        .unwrap();

        assert_eq!(value, PrimitiveValue::default());

        let value: PrimitiveValue =
            serde_json::from_str(r#"{"boolean": false, "string": "", "number": 0}"#).unwrap();
        assert_eq!(value.boolean, Some(false));
        assert_eq!(value.string.as_deref(), Some(""));
        assert_eq!(value.number, Some(0.0));
    }

    #[test]
    fn a_value_that_is_not_an_object_is_still_an_error() {
        assert!(serde_json::from_str::<PrimitiveValue>("[]").is_err());
        assert!(serde_json::from_str::<PrimitiveValue>("\"x\"").is_err());
    }

    #[test]
    fn a_value_is_readable_only_as_the_type_it_holds() {
        let value = |json: &str| serde_json::from_str::<PrimitiveValue>(json).unwrap();

        assert!(value(r#"{"boolean": false}"#).is_readable_as(&FlagType::Boolean));
        assert!(value(r#"{"string": ""}"#).is_readable_as(&FlagType::String));
        assert!(value(r#"{"number": 0}"#).is_readable_as(&FlagType::Number));
        assert!(value(r#"{"json": {}}"#).is_readable_as(&FlagType::Json));
        assert!(value(r#"{"json": []}"#).is_readable_as(&FlagType::Json));

        assert!(!value(r#"{"json": 5}"#).is_readable_as(&FlagType::Json));
        assert!(!value(r#"{"string": "x"}"#).is_readable_as(&FlagType::Boolean));
        assert!(!value(r#"{"duration": "PT5S"}"#).is_readable_as(&FlagType::String));
        assert!(!value("{}").is_readable_as(&FlagType::String));
        assert!(!value(r#"{"string": "x"}"#).is_readable_as(&FlagType::Unknown));
    }
}
