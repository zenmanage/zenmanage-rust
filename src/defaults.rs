use std::collections::HashMap;

use crate::flag::FlagValue;

/// Reusable collection of default values for missing flags.
#[derive(Clone, Debug, Default)]
pub struct DefaultsCollection {
    values: HashMap<String, FlagValue>,
}

impl DefaultsCollection {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_map(values: HashMap<String, FlagValue>) -> Self {
        Self { values }
    }

    pub fn set(mut self, key: impl Into<String>, value: impl Into<FlagValue>) -> Self {
        self.values.insert(key.into(), value.into());
        self
    }

    pub fn get(&self, key: &str) -> Option<&FlagValue> {
        self.values.get(key)
    }

    pub fn has(&self, key: &str) -> bool {
        self.values.contains_key(key)
    }
}
