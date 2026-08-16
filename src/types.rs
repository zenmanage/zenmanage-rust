use serde::{Deserialize, Serialize};

/// Primitive flag value as represented by the API.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct PrimitiveValue {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boolean: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub string: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number: Option<f64>,
}

/// A value wrapper used in targets and rule values.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RuleValue {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub value: PrimitiveValue,
}

/// Target payload for a flag.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FlagTarget {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expired_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled_at: Option<String>,
    pub value: RuleValue,
}

/// Supported flag types.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FlagType {
    Boolean,
    String,
    Number,
}

/// Context or segment rule target object.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleContextTarget {
    pub identifier: String,
    #[serde(default)]
    pub r#type: Option<String>,
}

/// Rule condition payload.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RuleCondition {
    pub attribute: String,
    pub operator: String,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub criteria: Option<RuleCondition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clauses: Option<Vec<RuleCondition>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<i32>,
    pub value: RuleValue,
}

/// Rollout payload for active percentage rollouts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RolloutData {
    pub target: FlagTarget,
    #[serde(default)]
    pub rules: Vec<Rule>,
    pub percentage: u8,
    pub salt: String,
    pub status: String,
}

/// Flag payload from the rules API.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FlagData {
    pub version: String,
    #[serde(rename = "type")]
    pub flag_type: FlagType,
    pub key: String,
    pub name: String,
    pub target: FlagTarget,
    #[serde(default)]
    pub rules: Vec<Rule>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rollout: Option<RolloutData>,
}

/// Full rules response payload.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RulesResponse {
    pub version: String,
    pub flags: Vec<FlagData>,
}

/// Metadata API response used to discover the CDN path.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MetadataResponse {
    pub data: MetadataData,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MetadataData {
    pub cdn: String,
    pub path: String,
}
