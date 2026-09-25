use crate::{context::Context, types::Rule};

/// Evaluates flag rules against a context.
#[derive(Clone, Debug, Default)]
pub struct RuleEngine;

impl RuleEngine {
    pub fn evaluate<'a>(&self, rules: &'a [Rule], context: &Context) -> Option<&'a Rule> {
        rules.iter().find(|rule| self.evaluate_rule(rule, context))
    }

    fn evaluate_rule(&self, rule: &Rule, context: &Context) -> bool {
        if let Some(clauses) = &rule.clauses
            && !clauses.is_empty()
        {
            return clauses
                .iter()
                .all(|clause| self.evaluate_clause(clause, context));
        }

        if let Some(criteria) = &rule.criteria {
            return self.evaluate_clause(criteria, context);
        }

        true
    }

    fn evaluate_clause(&self, clause: &crate::types::RuleCondition, context: &Context) -> bool {
        if clause.attribute == "context" || clause.attribute == "segment" {
            return self.evaluate_context_clause(clause, context);
        }

        let Some(attribute) = context.get_attribute(&clause.attribute) else {
            return matches!(
                clause.operator.as_str(),
                "isnull" | "notequal" | "notin" | "notcontains" | "notstartswith" | "notendswith"
            );
        };

        let values = attribute.get_values();
        let op = clause.operator.as_str();
        if op == "isnull" {
            return values.iter().all(|v| v.is_empty());
        }
        if op == "notnull" {
            return values.iter().any(|v| !v.is_empty());
        }
        let clause_values = self.to_attribute_clause_values(clause.value.as_ref());

        self.evaluate_operator(&values, op, &clause_values)
    }

    fn evaluate_context_clause(
        &self,
        clause: &crate::types::RuleCondition,
        context: &Context,
    ) -> bool {
        let Some(identifier) = context.identifier.as_deref() else {
            return false;
        };

        let targets = self.to_context_targets(clause.value.as_ref());
        if targets.is_empty() {
            return false;
        }

        let filtered_targets: Vec<String> = targets
            .into_iter()
            .filter(|target| {
                target
                    .r#type
                    .as_ref()
                    .map(|t| t == &context.context_type)
                    .unwrap_or(true)
            })
            .map(|target| target.identifier)
            .collect();

        if filtered_targets.is_empty() {
            return false;
        }

        let values = vec![identifier];
        self.evaluate_operator(&values, clause.operator.as_str(), &filtered_targets)
    }

    fn evaluate_operator(&self, values: &[&str], operator: &str, targets: &[String]) -> bool {
        match operator {
            "equal" => self.evaluate_equals(values, targets),
            "notequal" => !self.evaluate_equals(values, targets),
            "contains" => self.evaluate_contains(values, targets),
            "notcontains" => !self.evaluate_contains(values, targets),
            "in" => self.evaluate_in(values, targets),
            "notin" => !self.evaluate_in(values, targets),
            "startswith" => self.evaluate_starts_with(values, targets),
            "notstartswith" => !self.evaluate_starts_with(values, targets),
            "endswith" => self.evaluate_ends_with(values, targets),
            "notendswith" => !self.evaluate_ends_with(values, targets),
            "gt" => self.evaluate_gt(values, targets),
            "gte" => self.evaluate_gte(values, targets),
            "lt" => self.evaluate_lt(values, targets),
            "lte" => self.evaluate_lte(values, targets),
            _ => false,
        }
    }

    fn evaluate_equals(&self, values: &[&str], targets: &[String]) -> bool {
        let Some(target) = targets.first() else {
            return false;
        };
        values.iter().any(|v| *v == target)
    }

    fn evaluate_contains(&self, values: &[&str], targets: &[String]) -> bool {
        let Some(target) = targets.first() else {
            return false;
        };
        values.iter().any(|v| v.contains(target))
    }

    fn evaluate_in(&self, values: &[&str], targets: &[String]) -> bool {
        values
            .iter()
            .any(|v| targets.iter().any(|target| target == v))
    }

    fn evaluate_starts_with(&self, values: &[&str], targets: &[String]) -> bool {
        let Some(target) = targets.first() else {
            return false;
        };
        values.iter().any(|v| v.starts_with(target))
    }

    fn evaluate_ends_with(&self, values: &[&str], targets: &[String]) -> bool {
        let Some(target) = targets.first() else {
            return false;
        };
        values.iter().any(|v| v.ends_with(target))
    }

    fn evaluate_gt(&self, values: &[&str], targets: &[String]) -> bool {
        self.evaluate_numeric(values, targets, |v, t| v > t)
    }

    fn evaluate_gte(&self, values: &[&str], targets: &[String]) -> bool {
        self.evaluate_numeric(values, targets, |v, t| v >= t)
    }

    fn evaluate_lt(&self, values: &[&str], targets: &[String]) -> bool {
        self.evaluate_numeric(values, targets, |v, t| v < t)
    }

    fn evaluate_lte(&self, values: &[&str], targets: &[String]) -> bool {
        self.evaluate_numeric(values, targets, |v, t| v <= t)
    }

    fn evaluate_numeric<F: Fn(f64, f64) -> bool>(
        &self,
        values: &[&str],
        targets: &[String],
        cmp: F,
    ) -> bool {
        let Some(target) = targets.first().and_then(|v| v.parse::<f64>().ok()) else {
            return false;
        };

        values
            .iter()
            .filter_map(|v| v.parse::<f64>().ok())
            .any(|v| cmp(v, target))
    }

    fn to_attribute_clause_values(&self, value: Option<&serde_json::Value>) -> Vec<String> {
        let Some(value) = value else {
            return Vec::new();
        };

        match value {
            serde_json::Value::String(v) => vec![v.clone()],
            serde_json::Value::Array(items) => items
                .iter()
                .filter_map(|item| item.as_str().map(ToOwned::to_owned))
                .collect(),
            _ => Vec::new(),
        }
    }

    fn to_context_targets(
        &self,
        value: Option<&serde_json::Value>,
    ) -> Vec<crate::types::RuleContextTarget> {
        let Some(value) = value else {
            return Vec::new();
        };

        match value {
            serde_json::Value::String(identifier) => vec![crate::types::RuleContextTarget {
                identifier: identifier.clone(),
                r#type: None,
            }],
            serde_json::Value::Object(_) => {
                serde_json::from_value::<crate::types::RuleContextTarget>(value.clone())
                    .map(|target| vec![target])
                    .unwrap_or_default()
            }
            serde_json::Value::Array(items) => items
                .iter()
                .flat_map(|item| match item {
                    serde_json::Value::String(identifier) => {
                        vec![crate::types::RuleContextTarget {
                            identifier: identifier.clone(),
                            r#type: None,
                        }]
                    }
                    serde_json::Value::Object(_) => {
                        serde_json::from_value::<crate::types::RuleContextTarget>(item.clone())
                            .map(|target| vec![target])
                            .unwrap_or_default()
                    }
                    _ => Vec::new(),
                })
                .collect(),
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        context::{Attribute, Context},
        types::{PrimitiveValue, RuleCondition, RuleValue},
    };

    use super::*;

    fn rule_with_clause(attribute: &str, operator: &str, value: serde_json::Value) -> Rule {
        Rule {
            version: None,
            description: None,
            criteria: None,
            clauses: Some(vec![RuleCondition {
                attribute: attribute.to_owned(),
                operator: operator.to_owned(),
                value: Some(value),
            }]),
            position: None,
            value: RuleValue {
                version: None,
                value: PrimitiveValue {
                    boolean: Some(true),
                    string: None,
                    number: None,
                    json: None,
                },
            },
        }
    }

    #[test]
    fn evaluates_equals_operator() {
        let context = Context::single("user", "id", None::<String>)
            .add_attribute(Attribute::new("plan", vec!["pro"]));
        let rules = vec![rule_with_clause("plan", "equal", serde_json::json!("pro"))];
        let engine = RuleEngine;

        assert!(engine.evaluate(&rules, &context).is_some());
    }

    #[test]
    fn evaluates_numeric_operator() {
        let context = Context::single("user", "id", None::<String>)
            .add_attribute(Attribute::new("age", vec!["21"]));
        let rules = vec![rule_with_clause("age", "gte", serde_json::json!(18))];
        let engine = RuleEngine;

        assert!(engine.evaluate(&rules, &context).is_none());

        let rules = vec![rule_with_clause("age", "gte", serde_json::json!("18"))];
        assert!(engine.evaluate(&rules, &context).is_some());
    }

    #[test]
    fn evaluates_context_targets() {
        let context = Context::single("user", "user-1", None::<String>);
        let rules = vec![rule_with_clause(
            "context",
            "in",
            serde_json::json!([{"identifier": "user-1", "type": "user"}]),
        )];
        let engine = RuleEngine;

        assert!(engine.evaluate(&rules, &context).is_some());
    }

    #[test]
    fn evaluates_contains_operator() {
        let context = Context::single("user", "id", None::<String>)
            .add_attribute(Attribute::new("email", vec!["alice@example.com"]));
        let rules = vec![rule_with_clause(
            "email",
            "contains",
            serde_json::json!("example.com"),
        )];
        let engine = RuleEngine;

        assert!(engine.evaluate(&rules, &context).is_some());
    }

    #[test]
    fn evaluates_notcontains_operator() {
        let context = Context::single("user", "id", None::<String>)
            .add_attribute(Attribute::new("email", vec!["alice@example.com"]));
        let rules = vec![rule_with_clause(
            "email",
            "notcontains",
            serde_json::json!("other.com"),
        )];
        let engine = RuleEngine;

        assert!(engine.evaluate(&rules, &context).is_some());
    }

    #[test]
    fn evaluates_notstartswith_operator() {
        let context = Context::single("user", "id", None::<String>)
            .add_attribute(Attribute::new("email", vec!["alice@example.com"]));
        let rules = vec![rule_with_clause(
            "email",
            "notstartswith",
            serde_json::json!("admin"),
        )];
        let engine = RuleEngine;

        assert!(engine.evaluate(&rules, &context).is_some());
    }

    #[test]
    fn evaluates_notendswith_operator() {
        let context = Context::single("user", "id", None::<String>)
            .add_attribute(Attribute::new("email", vec!["alice@example.com"]));
        let rules = vec![rule_with_clause(
            "email",
            "notendswith",
            serde_json::json!(".org"),
        )];
        let engine = RuleEngine;

        assert!(engine.evaluate(&rules, &context).is_some());
    }

    #[test]
    fn isnull_matches_when_attribute_is_absent() {
        let context = Context::single("user", "id", None::<String>);
        let rules = vec![rule_with_clause("tag", "isnull", serde_json::Value::Null)];
        let engine = RuleEngine;
        assert!(engine.evaluate(&rules, &context).is_some());
    }

    #[test]
    fn isnull_matches_when_attribute_value_is_empty() {
        let context = Context::single("user", "id", None::<String>)
            .add_attribute(Attribute::new("tag", vec![""]));
        let rules = vec![rule_with_clause("tag", "isnull", serde_json::Value::Null)];
        let engine = RuleEngine;
        assert!(engine.evaluate(&rules, &context).is_some());
    }

    #[test]
    fn notnull_matches_when_attribute_has_value() {
        let context = Context::single("user", "id", None::<String>)
            .add_attribute(Attribute::new("tag", vec!["active"]));
        let rules = vec![rule_with_clause("tag", "notnull", serde_json::Value::Null)];
        let engine = RuleEngine;
        assert!(engine.evaluate(&rules, &context).is_some());
    }

    #[test]
    fn notnull_does_not_match_when_attribute_is_absent() {
        let context = Context::single("user", "id", None::<String>);
        let rules = vec![rule_with_clause("tag", "notnull", serde_json::Value::Null)];
        let engine = RuleEngine;
        assert!(engine.evaluate(&rules, &context).is_none());
    }

    #[test]
    fn negative_operators_match_when_attribute_is_absent() {
        let engine = RuleEngine;
        for op in &[
            "notequal",
            "notin",
            "notcontains",
            "notstartswith",
            "notendswith",
        ] {
            let context = Context::single("user", "id", None::<String>);
            let rules = vec![rule_with_clause("missing", op, serde_json::json!("x"))];
            assert!(
                engine.evaluate(&rules, &context).is_some(),
                "{op} should match absent attr"
            );
        }
    }
}
