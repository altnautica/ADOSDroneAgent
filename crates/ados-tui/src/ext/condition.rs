//! A manifest condition (`ui.visible_if`, `ui.enabled_if`): one key compared
//! with `equals`, `in`, `not`, `min` and `max`, all of which must hold, or a
//! group of conditions under `all` or `any`. The same rules Mission Control's
//! settings panel applies.

use serde_json::{Map, Value};

use crate::settings::row::same;

/// Whether `condition` holds. `value` answers a parameter's current value; a
/// parameter without one passes only `not`. An empty group never holds.
pub fn holds(condition: &Value, value: &dyn Fn(&str) -> Option<Value>) -> bool {
    if let Some(all) = condition.get("all").and_then(Value::as_array) {
        return !all.is_empty() && all.iter().all(|c| holds(c, value));
    }
    if let Some(any) = condition.get("any").and_then(Value::as_array) {
        return any.iter().any(|c| holds(c, value));
    }
    let current = condition.get("key").and_then(Value::as_str).and_then(value);
    let is = |wanted: &Value| current.as_ref().is_some_and(|v| equal(v, wanted));
    if condition.get("equals").is_some_and(|w| !is(w)) {
        return false;
    }
    if let Some(list) = condition.get("in").and_then(Value::as_array) {
        if !list.iter().any(is) {
            return false;
        }
    }
    if condition.get("not").is_some_and(is) {
        return false;
    }
    let bound = |name: &str| condition.get(name).and_then(Value::as_f64);
    let (min, max) = (bound("min"), bound("max"));
    if min.is_none() && max.is_none() {
        return true;
    }
    current
        .as_ref()
        .and_then(Value::as_f64)
        .is_some_and(|n| min.is_none_or(|m| n >= m) && max.is_none_or(|m| n <= m))
}

/// Type-strict: the number `1` equals `1.0` and never the string `"1"`.
fn equal(a: &Value, b: &Value) -> bool {
    if a.is_number() && b.is_number() {
        same(a, b)
    } else {
        a == b
    }
}

/// The parameters `condition` names.
pub fn keys(condition: &Value) -> Vec<&str> {
    let group = condition.get("all").or_else(|| condition.get("any"));
    match group.and_then(Value::as_array) {
        Some(list) => list.iter().flat_map(keys).collect(),
        None => condition
            .get("key")
            .and_then(Value::as_str)
            .into_iter()
            .collect(),
    }
}

/// `condition` when every key it names is in `known`; one that names a
/// parameter nobody declares is ignored rather than hiding its setting.
pub fn usable(condition: Option<&Value>, known: &Map<String, Value>) -> Option<Value> {
    condition
        .filter(|c| {
            let keys = keys(c);
            !keys.is_empty() && keys.iter().all(|k| known.contains_key(*k))
        })
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn check(condition: Value, values: Value) -> bool {
        holds(&condition, &|k| values.get(k).cloned())
    }

    #[test]
    fn a_comparison_holds_only_when_all_its_tests_do() {
        let at = |n: Value| json!({ "n": n });
        assert!(check(json!({"key": "n", "equals": 1}), at(json!(1.0))));
        assert!(!check(json!({"key": "n", "equals": 1}), at(json!("1"))));
        assert!(check(json!({"key": "n", "in": ["a", "b"]}), at(json!("b"))));
        assert!(!check(
            json!({"key": "n", "in": ["a", "b"]}),
            at(json!("c"))
        ));
        assert!(check(json!({"key": "n", "min": 2, "max": 4}), at(json!(4))));
        assert!(!check(
            json!({"key": "n", "min": 2, "max": 4}),
            at(json!(5))
        ));
        assert!(!check(
            json!({"key": "n", "min": 2, "not": 3}),
            at(json!(3))
        ));
    }

    #[test]
    fn a_setting_without_a_value_passes_only_not() {
        let unset = json!({});
        assert!(check(json!({"key": "n", "not": "off"}), unset.clone()));
        assert!(!check(json!({"key": "n", "equals": "off"}), unset.clone()));
        assert!(!check(json!({"key": "n", "in": ["off"]}), unset.clone()));
        assert!(!check(json!({"key": "n", "min": 0}), unset));
    }

    #[test]
    fn groups_combine_and_an_empty_one_never_holds() {
        let values = json!({"a": 1, "b": 2});
        let a = json!({"key": "a", "equals": 1});
        let not_b = json!({"key": "b", "equals": 1});
        assert!(!check(json!({"all": [a, not_b]}), values.clone()));
        assert!(check(json!({"any": [a, {"all": [a, a]}]}), values.clone()));
        assert!(!check(json!({"all": []}), values.clone()));
        assert!(!check(json!({"any": []}), values));
        assert_eq!(
            keys(&json!({"all": [{"key": "a"}, {"any": [{"key": "b"}]}]})),
            ["a", "b"]
        );
    }
}
