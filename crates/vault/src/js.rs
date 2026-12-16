//! The renderer sends loosely typed JSON and vault.js leaned on JavaScript's
//! truthiness and `Number()`/`String()` coercions to read it. These helpers
//! reproduce exactly the parts the vault relies on, so the same input is
//! accepted, rejected and stored the same way.

use serde_json::{Map, Value};

/// JavaScript truthiness: `null`, `false`, `0`, `NaN` and `""` are falsy.
pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

/// `field || undefined`: the value when truthy.
pub fn pick(map: &Map<String, Value>, field: &str) -> Option<Value> {
    let value = map.get(field);
    truthy(value).then(|| value.cloned()).flatten()
}

/// `String(value)` for the scalars the vault reads.
pub fn to_js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(flag)) => flag.to_string(),
        Some(Value::Number(n)) => number_to_string(n),
        Some(Value::Array(_)) => String::new(),
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

/// `String(value || '')`.
pub fn string_or_empty(value: Option<&Value>) -> String {
    if truthy(value) {
        to_js_string(value)
    } else {
        String::new()
    }
}

fn number_to_string(n: &serde_json::Number) -> String {
    match (n.as_i64(), n.as_f64()) {
        (Some(int), _) => int.to_string(),
        (None, Some(float)) if float.fract() == 0.0 && float.abs() < 1e21 => {
            format!("{float:.0}")
        }
        _ => n.to_string(),
    }
}

/// `Number(value)` for the inputs a port field can hold.
pub fn to_number(value: Option<&Value>) -> f64 {
    match value {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(flag)) => f64::from(u8::from(*flag)),
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                0.0
            } else {
                trimmed.parse().unwrap_or(f64::NAN)
            }
        }
        Some(Value::Array(_) | Value::Object(_)) => f64::NAN,
    }
}

/// A JSON number for an integral `f64`, as JSON.stringify would write it.
pub fn number_value(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.007_199_254_740_992e15 {
        Value::from(value as i64)
    } else {
        Value::from(value)
    }
}

/// `{ ...base, ...overrides }`.
pub fn spread(base: &Map<String, Value>, overrides: &Map<String, Value>) -> Map<String, Value> {
    let mut merged = base.clone();
    for (key, value) in overrides {
        merged.insert(key.clone(), value.clone());
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn truthiness_matches_javascript() {
        for falsy in [json!(null), json!(false), json!(0), json!(""), json!(0.0)] {
            assert!(!truthy(Some(&falsy)), "{falsy}");
        }
        for value in [json!(true), json!(1), json!("0"), json!([]), json!({})] {
            assert!(truthy(Some(&value)), "{value}");
        }
        assert!(!truthy(None));
    }

    #[test]
    fn number_coercion_matches_javascript() {
        assert_eq!(to_number(Some(&json!("22"))), 22.0);
        assert_eq!(to_number(Some(&json!(" 22 "))), 22.0);
        assert_eq!(to_number(Some(&json!(""))), 0.0);
        assert_eq!(to_number(Some(&json!(null))), 0.0);
        assert!(to_number(Some(&json!("22abc"))).is_nan());
        assert!(to_number(None).is_nan());
        assert_eq!(to_number(Some(&json!(true))), 1.0);
    }

    #[test]
    fn string_coercion_matches_javascript() {
        assert_eq!(to_js_string(Some(&json!(22))), "22");
        assert_eq!(to_js_string(Some(&json!(2.5))), "2.5");
        assert_eq!(string_or_empty(Some(&json!(0))), "");
        assert_eq!(string_or_empty(None), "");
        assert_eq!(string_or_empty(Some(&json!("demo"))), "demo");
    }

    #[test]
    fn spread_overrides_in_place() {
        let base = json!({ "a": 1, "b": 2 });
        let over = json!({ "b": 3, "c": 4 });
        let merged = spread(base.as_object().unwrap(), over.as_object().unwrap());
        assert_eq!(Value::Object(merged), json!({ "a": 1, "b": 3, "c": 4 }));
    }
}
