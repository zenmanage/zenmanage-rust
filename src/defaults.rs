use std::collections::HashMap;

use crate::flag::FlagValue;

/// Reusable collection of default values for missing flags.
#[derive(Clone, Debug, Default)]
pub struct DefaultsCollection {
    values: HashMap<String, FlagValue>,
}

impl DefaultsCollection {
    /// An empty collection.
    pub fn new() -> Self {
        Self::default()
    }

    /// A collection holding these defaults.
    pub fn from_map(values: HashMap<String, FlagValue>) -> Self {
        Self { values }
    }

    /// Adds or replaces the default for `key`.
    pub fn set(mut self, key: impl Into<String>, value: impl Into<FlagValue>) -> Self {
        self.values.insert(key.into(), value.into());
        self
    }

    /// The default for `key`, if one is set.
    pub fn get(&self, key: &str) -> Option<&FlagValue> {
        self.values.get(key)
    }

    /// Whether `key` has a default.
    pub fn has(&self, key: &str) -> bool {
        self.values.contains_key(key)
    }

    /// Removes a default, returning it if it was set.
    pub fn remove(&mut self, key: &str) -> Option<FlagValue> {
        self.values.remove(key)
    }

    /// Removes every default.
    pub fn clear(&mut self) {
        self.values.clear();
    }

    /// How many defaults are set.
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Whether no default is set.
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// The keys that have a default, in no particular order.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.values.keys().map(String::as_str)
    }

    /// Every key and its default, in no particular order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &FlagValue)> {
        self.values.iter().map(|(key, value)| (key.as_str(), value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manages_defaults() {
        let mut defaults = DefaultsCollection::new()
            .set("enabled", true)
            .set("limit", 5);

        assert_eq!(defaults.len(), 2);
        assert!(defaults.has("limit"));
        assert_eq!(defaults.get("enabled"), Some(&FlagValue::Boolean(true)));

        let mut keys: Vec<&str> = defaults.keys().collect();
        keys.sort_unstable();
        assert_eq!(keys, ["enabled", "limit"]);
        assert_eq!(defaults.iter().count(), 2);

        assert_eq!(defaults.remove("limit"), Some(FlagValue::Number(5.0)));
        assert!(!defaults.has("limit"));

        defaults.clear();
        assert!(defaults.is_empty());
    }

    #[test]
    fn builds_from_a_map() {
        let map = HashMap::from([("mode".to_owned(), FlagValue::from("dark"))]);

        let defaults = DefaultsCollection::from_map(map);

        assert_eq!(
            defaults.get("mode"),
            Some(&FlagValue::String("dark".to_owned()))
        );
    }
}
