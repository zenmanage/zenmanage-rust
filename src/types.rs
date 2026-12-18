use serde::{Deserialize, Serialize};

/// Primitive flag value as represented by the API.
///
/// A key this SDK release doesn't know, such as `{"duration": "PT5S"}`, a
/// payload of the wrong shape under a key it does, such as an object under
/// `string`, and a value that isn't an object at all are read as not set
/// instead of failing the flag they are in. A flag
/// whose chosen value is not set for the flag's type can't be served, so it is
/// treated as missing.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct PrimitiveValue {
    /// Set for a boolean value.
    pub boolean: Option<bool>,
    /// Set for a string value.
    pub string: Option<String>,
    /// Set for a number value.
    pub number: Option<f64>,
    /// Set for a JSON value.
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

impl Serialize for PrimitiveValue {
    /// Writes only what is set. A value with nothing set, one this release couldn't read, is
    /// written as `{"unreadable": true}` instead of `{}`, so that read back from the cache it
    /// is still not served, where `{}` is a value with nothing in it and its rule is skipped.
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let mut map = serde_json::Map::new();
        if let Some(boolean) = self.boolean {
            map.insert("boolean".to_owned(), boolean.into());
        }
        if let Some(string) = &self.string {
            map.insert("string".to_owned(), string.clone().into());
        }
        if let Some(number) = self.number {
            map.insert("number".to_owned(), serde_json::json!(number));
        }
        if let Some(json) = &self.json {
            map.insert("json".to_owned(), json.clone());
        }
        if map.is_empty() {
            map.insert("unreadable".to_owned(), true.into());
        }

        map.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PrimitiveValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        // A wrapper that isn't an object (`null`, say) holds nothing to read. It must not take
        // the flag it is in down with it: other contexts are served that flag as before.
        let serde_json::Value::Object(map) = serde_json::Value::deserialize(deserializer)? else {
            return Ok(Self::default());
        };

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

/// Whether a raw rule value holds nothing at all: it is absent, `null`, `[]` or `{}`.
fn holds_nothing(value: Option<&serde_json::Value>) -> bool {
    match value {
        None | Some(serde_json::Value::Null) => true,
        Some(serde_json::Value::Array(items)) => items.is_empty(),
        Some(serde_json::Value::Object(map)) => map.is_empty(),
        Some(_) => false,
    }
}

/// Reads rules, leaving out one with nothing in its value. It has nothing to serve, so it
/// never matches. That is not the same as a value this release can't read, which a context
/// that matches the rule is served as a missing flag.
fn deserialize_rules<'de, D>(deserializer: D) -> Result<Vec<Rule>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error;

    Vec::<serde_json::Value>::deserialize(deserializer)?
        .into_iter()
        .filter(|rule| {
            let wrapper = rule.get("value");
            !(holds_nothing(wrapper) || holds_nothing(wrapper.and_then(|value| value.get("value"))))
        })
        .map(|rule| Rule::deserialize(rule).map_err(D::Error::custom))
        .collect()
}

/// Reads the base target of a flag. One with nothing in it (absent, `null`, `[]`, `{}`, no
/// value, an empty value) is the state of a flag whose only published value is rolling out,
/// so it is `None`. One that holds something this release can't read is kept: it is not
/// served, but a rule or the rollout may still serve a readable value.
fn deserialize_base_target<'de, D>(deserializer: D) -> Result<Option<FlagTarget>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error;

    let raw = Option::<serde_json::Value>::deserialize(deserializer)?;

    match raw {
        Some(target) if !target_holds_nothing(Some(&target)) => FlagTarget::deserialize(target)
            .map(Some)
            .map_err(D::Error::custom),
        _ => Ok(None),
    }
}

/// Whether a raw target holds nothing to serve: it is absent, `null`, `[]` or `{}`, or it has
/// no value or an empty one.
fn target_holds_nothing(target: Option<&serde_json::Value>) -> bool {
    let wrapper = target.and_then(|target| target.get("value"));

    holds_nothing(target)
        || holds_nothing(wrapper)
        || holds_nothing(wrapper.and_then(|value| value.get("value")))
}

/// Like [`target_holds_nothing`], but a value that is there and isn't an object, such as a
/// string, is not nothing: it is one this release can't read.
fn rollout_target_holds_nothing(target: Option<&serde_json::Value>) -> bool {
    if holds_nothing(target) {
        return true;
    }
    let Some(serde_json::Value::Object(fields)) = target else {
        return false;
    };
    let wrapper = fields.get("value");

    holds_nothing(wrapper)
        || matches!(wrapper, Some(serde_json::Value::Object(inner)) if holds_nothing(inner.get("value")))
}

/// Reads the rollout of a flag. A rollout whose own target holds nothing has no value to
/// serve, so it is left out, rules and all, and the flag's own value is served as it would be
/// with no rollout. One that holds something this release can't read is kept: a context it
/// serves is served the flag as missing.
fn deserialize_rollout<'de, D>(deserializer: D) -> Result<Option<RolloutData>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error;

    match Option::<serde_json::Value>::deserialize(deserializer)? {
        None => Ok(None),
        Some(rollout)
            if rollout.is_object() && rollout_target_holds_nothing(rollout.get("target")) =>
        {
            Ok(None)
        }
        Some(rollout) => RolloutData::deserialize(rollout)
            .map(Some)
            .map_err(D::Error::custom),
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
    #[serde(default, deserialize_with = "deserialize_rules")]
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
    /// The target served outside any rollout. `None` for a flag with no value of its own,
    /// whose only published value is in its rollout: a context outside the rollout is not
    /// served it.
    #[serde(
        default,
        deserialize_with = "deserialize_base_target",
        skip_serializing_if = "Option::is_none"
    )]
    pub target: Option<FlagTarget>,
    /// The rules applied outside any rollout.
    #[serde(default, deserialize_with = "deserialize_rules")]
    pub rules: Vec<Rule>,
    /// The active percentage rollout, if there is one. A rollout with no value of its own is
    /// left out.
    #[serde(
        default,
        deserialize_with = "deserialize_rollout",
        skip_serializing_if = "Option::is_none"
    )]
    pub rollout: Option<RolloutData>,
}

/// The `identifier_hash` marker of a rules payload.
///
/// A payload with the marker lists the identifiers of its context and segment rules as
/// digests: the lowercase hex of the SHA-256 of `salt:identifier`. The SDK hashes the
/// evaluating context's identifier the same way before it compares. A payload without the
/// marker lists them as they are.
///
/// A marker is read as it comes. One this release can't use, because the algorithm isn't
/// `sha256` or the salt is missing, not text or empty, is kept as it is, and then no context
/// or segment rule matches anybody.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct IdentifierHash {
    /// How identifiers are hashed. Only `sha256` is known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub algorithm: Option<String>,
    /// The text hashed in front of `:` and the identifier. It is public and not a secret.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub salt: Option<String>,
}

impl IdentifierHash {
    /// A marker for SHA-256 with `salt`.
    pub fn sha256(salt: impl Into<String>) -> Self {
        Self {
            algorithm: Some("sha256".to_owned()),
            salt: Some(salt.into()),
        }
    }

    /// The salt, when this release can match identifiers hashed this way: the algorithm is
    /// `sha256` and the salt is text that isn't empty.
    pub(crate) fn usable(&self) -> Option<&str> {
        self.salt
            .as_deref()
            .filter(|salt| self.algorithm.as_deref() == Some("sha256") && !salt.is_empty())
    }

    /// Reads a marker without failing on one this release can't use. Anything that isn't an
    /// object, and a field that isn't text, is read as not set.
    fn from_value(value: &serde_json::Value) -> Self {
        let text = |key: &str| {
            value
                .get(key)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        };

        Self {
            algorithm: text("algorithm"),
            salt: text("salt"),
        }
    }
}

impl<'de> Deserialize<'de> for IdentifierHash {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Ok(Self::from_value(&serde_json::Value::deserialize(
            deserializer,
        )?))
    }
}

/// Full rules response payload.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RulesResponse {
    /// Payload format version.
    pub version: String,
    /// Set when the identifiers of the rules are hashed. `None` for a payload that lists them
    /// as they are, which includes one whose marker is `null`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identifier_hash: Option<IdentifierHash>,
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
/// is skipped instead of failing the whole payload. A flag with no published
/// value, which the API sends as `[]`, is kept only when its rollout has one.
fn deserialize_flags<'de, D>(deserializer: D) -> Result<Vec<FlagData>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Vec::<serde_json::Value>::deserialize(deserializer)?;

    Ok(raw
        .into_iter()
        .filter_map(|value| {
            let key = value
                .get("key")
                .and_then(|key| key.as_str())
                .unwrap_or("<unknown>");

            match FlagData::deserialize(&value) {
                Ok(flag) if flag.target.is_none() && flag.rollout.is_none() => {
                    log::warn!(
                        "zenmanage: flag \"{key}\" has no value; skipping it and falling back \
                         to the caller-provided default"
                    );
                    None
                }
                Ok(flag) => Some(flag),
                Err(error) => {
                    log::warn!(
                        "zenmanage: flag \"{key}\" couldn't be read; skipping it and falling \
                         back to the caller-provided default: {error}"
                    );
                    None
                }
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
    fn a_flag_with_no_value_of_its_own_is_kept_only_when_its_rollout_has_one() {
        const ROLLOUT: &str = r#", "rollout": {"target": {"value": {"value": {"boolean": true}}},
                                 "percentage": 50, "salt": "s", "status": "active"}"#;
        const BAD_ROLLOUT: &str = r#", "rollout": {"target": [], "percentage": 50,
                                     "salt": "s", "status": "active"}"#;
        let flag = |key: &str, target: &str, rollout: &str| {
            format!(
                r#"{{"version": "1", "type": "boolean", "key": "{key}", "name": "n",
                    "target": {target}, "rules": []{rollout}}}"#
            )
        };
        let payload = format!(
            r#"{{"version": "1", "flags": [{}, {}, {}, {}, {}, {}]}}"#,
            flag("empty-list", "[]", ROLLOUT),
            flag("empty-object", "{}", ROLLOUT),
            flag("null", "null", ROLLOUT),
            flag("empty-value", r#"{"value": []}"#, ROLLOUT),
            flag("no-rollout", "[]", ""),
            flag("bad-rollout", "[]", BAD_ROLLOUT),
        );

        let response: RulesResponse = serde_json::from_str(&payload).unwrap();

        let keys: Vec<&str> = response
            .flags
            .iter()
            .map(|flag| flag.key.as_str())
            .collect();
        assert_eq!(keys, ["empty-list", "empty-object", "null", "empty-value"]);
        assert!(response.flags.iter().all(|flag| flag.target.is_none()));
        assert!(response.flags.iter().all(|flag| flag.rollout.is_some()));
    }

    #[test]
    fn a_base_value_this_release_cannot_read_is_kept_as_a_target() {
        let flag: FlagData = serde_json::from_str(
            r#"{"version": "1", "type": "string", "key": "k", "name": "k",
                "target": {"value": {"value": {"duration": "PT5S"}}}, "rules": []}"#,
        )
        .unwrap();

        let target = flag.target.expect("a target that holds something");
        assert_eq!(target.value.value, PrimitiveValue::default());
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
    fn a_value_survives_the_cache_as_it_was_read() {
        let round_trip = |value: &PrimitiveValue| {
            serde_json::from_str::<PrimitiveValue>(&serde_json::to_string(value).unwrap()).unwrap()
        };

        for payload in [
            r#"{"boolean": false}"#,
            r#"{"string": ""}"#,
            r#"{"number": 0}"#,
            r#"{"json": {"a": [1]}}"#,
            r#"{"duration": "PT5S"}"#,
            r#"{"string": {"a": 1}}"#,
        ] {
            let value: PrimitiveValue = serde_json::from_str(payload).unwrap();

            assert_eq!(round_trip(&value), value, "{payload}");
        }
        // Not served either way, and not mistaken for nothing at all.
        assert_eq!(
            serde_json::to_value(PrimitiveValue::default()).unwrap(),
            serde_json::json!({"unreadable": true})
        );
    }

    #[test]
    fn a_value_that_is_not_an_object_is_read_as_not_set() {
        for payload in ["null", "[]", "\"x\"", "5"] {
            let value: PrimitiveValue = serde_json::from_str(payload).unwrap();
            assert_eq!(value, PrimitiveValue::default(), "{payload}");
        }
    }

    #[test]
    fn a_rule_with_nothing_in_its_value_is_left_out() {
        let rule = |value: &str| format!(r#"{{"position": 1, "value": {value}}}"#);
        let readable = rule(r#"{"value": {"string": "x"}}"#);
        let unreadable = rule(r#"{"value": {"duration": "PT5S"}}"#);
        let nothing = [
            rule("[]"),
            rule("{}"),
            rule("null"),
            rule(r#"{"version": "v"}"#),
            rule(r#"{"value": null}"#),
            rule(r#"{"value": {}}"#),
            r#"{"position": 1}"#.to_owned(),
        ];

        for payload in nothing {
            let data: FlagData = serde_json::from_str(&format!(
                r#"{{"version": "1", "type": "string", "key": "k", "name": "k",
                    "target": {{"value": {{"value": {{"string": "base"}}}}}},
                    "rules": [{payload}, {readable}, {unreadable}]}}"#
            ))
            .unwrap();

            assert_eq!(data.rules.len(), 2, "{payload}");
            assert_eq!(data.rules[0].value.value.string.as_deref(), Some("x"));
            assert_eq!(data.rules[1].value.value, PrimitiveValue::default());
        }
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
    #[test]
    fn a_payload_without_the_marker_has_none() {
        let response: RulesResponse =
            serde_json::from_str(r#"{"version": "1", "flags": []}"#).unwrap();
        assert_eq!(response.identifier_hash, None);

        let null: RulesResponse =
            serde_json::from_str(r#"{"version": "1", "identifier_hash": null, "flags": []}"#)
                .unwrap();
        assert_eq!(null.identifier_hash, None);
    }

    #[test]
    fn the_marker_is_read_with_unknown_fields_ignored() {
        let response: RulesResponse = serde_json::from_str(
            r#"{"version": "1", "flags": [], "identifier_hash":
                {"algorithm": "sha256", "salt": "abc", "rounds": 3}}"#,
        )
        .unwrap();

        let marker = response.identifier_hash.expect("a marker");
        assert_eq!(marker, IdentifierHash::sha256("abc"));
        assert_eq!(marker.usable(), Some("abc"));
    }

    #[test]
    fn a_marker_this_release_cannot_use_is_still_a_marker() {
        for raw in [
            r#"{"algorithm": "md5", "salt": "abc"}"#,
            r#"{"algorithm": "sha256"}"#,
            r#"{"algorithm": "sha256", "salt": ""}"#,
            r#"{"algorithm": "sha256", "salt": 7}"#,
            r#"{"algorithm": 256, "salt": "abc"}"#,
            r#"{}"#,
            r#""sha256""#,
            r#"[]"#,
            r#"false"#,
        ] {
            let response: RulesResponse = serde_json::from_str(&format!(
                r#"{{"version": "1", "flags": [], "identifier_hash": {raw}}}"#
            ))
            .unwrap();

            let marker = response
                .identifier_hash
                .unwrap_or_else(|| panic!("{raw} is read as no marker"));
            assert_eq!(marker.usable(), None, "{raw}");
        }
    }

    #[test]
    fn the_marker_survives_the_cache() {
        for marker in [
            IdentifierHash::sha256("0123456789abcdef"),
            IdentifierHash::default(),
            IdentifierHash {
                algorithm: Some("md5".to_owned()),
                salt: Some("abc".to_owned()),
            },
            IdentifierHash::sha256(""),
        ] {
            let response = RulesResponse {
                version: "1".to_owned(),
                identifier_hash: Some(marker),
                flags: Vec::new(),
            };

            let written = serde_json::to_string(&response).unwrap();
            assert_eq!(
                serde_json::from_str::<RulesResponse>(&written).unwrap(),
                response,
                "{written}"
            );
        }

        let raw = RulesResponse {
            version: "1".to_owned(),
            identifier_hash: None,
            flags: Vec::new(),
        };
        let written = serde_json::to_value(&raw).unwrap();
        assert!(written.get("identifier_hash").is_none(), "{written}");
    }
}
