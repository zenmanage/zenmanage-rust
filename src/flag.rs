use crate::types::{FlagData, FlagTarget, FlagType, PrimitiveValue, RolloutData, Rule};

/// Public flag value type returned by typed accessors.
#[derive(Clone, Debug, PartialEq)]
pub enum FlagValue {
    Boolean(bool),
    String(String),
    Number(f64),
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

impl FlagValue {
    pub fn as_string(&self) -> String {
        match self {
            Self::Boolean(v) => v.to_string(),
            Self::String(v) => v.clone(),
            Self::Number(v) => v.to_string(),
        }
    }

    pub fn as_bool(&self) -> bool {
        match self {
            Self::Boolean(v) => *v,
            Self::String(v) => !v.is_empty(),
            Self::Number(v) => *v != 0.0,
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
                },
            ),
            FlagValue::String(v) => (
                FlagType::String,
                PrimitiveValue {
                    boolean: None,
                    string: Some(v),
                    number: None,
                },
            ),
            FlagValue::Number(v) => (
                FlagType::Number,
                PrimitiveValue {
                    boolean: None,
                    string: None,
                    number: Some(v),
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

    #[test]
    fn creates_flag_from_default() {
        let flag = Flag::from_default("beta", true);
        assert_eq!(flag.key(), "beta");
        assert!(flag.is_enabled());
    }
}
