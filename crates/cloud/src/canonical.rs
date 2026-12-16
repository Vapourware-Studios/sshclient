//! Deterministic JSON, matching `canonical()` in sync.js byte for byte:
//! object keys sorted (by UTF-16 code units, as `Array.prototype.sort`
//! does), no whitespace, numbers and strings as `JSON.stringify` writes them.
//! Payload hashes are computed over it, so every device must agree on it.

use serde_json::{Map, Number, Value};
use sha2::{Digest, Sha256};

pub fn canonical(value: &Value) -> String {
    let mut out = String::new();
    write_value(&mut out, value);
    out
}

/// sha256 of the canonical form, in hex.
pub fn hash_payload(value: &Value) -> String {
    hex(&Sha256::digest(canonical(value).as_bytes()))
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn write_value(out: &mut String, value: &Value) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(number) => out.push_str(&js_number(number)),
        Value::String(text) => write_string(out, text),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_value(out, item);
            }
            out.push(']');
        }
        Value::Object(map) => write_object(out, map),
    }
}

fn write_object(out: &mut String, map: &Map<String, Value>) {
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    out.push('{');
    for (index, key) in keys.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        write_string(out, key);
        out.push(':');
        write_value(out, &map[key.as_str()]);
    }
    out.push('}');
}

fn write_string(out: &mut String, text: &str) {
    // serde_json escapes exactly the characters JSON.stringify does.
    out.push_str(&serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into()));
}

/// `Number.prototype.toString()` for a JSON number.
fn js_number(number: &Number) -> String {
    if let Some(int) = number.as_i64() {
        return int.to_string();
    }
    if let Some(int) = number.as_u64() {
        return int.to_string();
    }
    let float = number.as_f64().unwrap_or(0.0);
    js_float(float)
}

const JS_EXPONENT_LIMIT: i32 = 21;
const JS_SMALL_LIMIT: i32 = -6;

fn js_float(value: f64) -> String {
    if !value.is_finite() {
        return "null".into();
    }
    if value == 0.0 {
        return "0".into();
    }
    let sign = if value < 0.0 { "-" } else { "" };
    // `{:e}` prints the shortest digits that round-trip, as JS does.
    let formatted = format!("{:e}", value.abs());
    let (mantissa, exponent) = formatted.split_once('e').unwrap_or((&formatted, "0"));
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let k = digits.len() as i32;
    let n = exponent.parse::<i32>().unwrap_or(0) + 1;

    let body = if k <= n && n <= JS_EXPONENT_LIMIT {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= JS_EXPONENT_LIMIT {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if JS_SMALL_LIMIT < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let exp = n - 1;
        let exp_sign = if exp < 0 { '-' } else { '+' };
        let head = if k == 1 {
            digits.clone()
        } else {
            format!("{}.{}", &digits[..1], &digits[1..])
        };
        format!("{head}e{exp_sign}{}", exp.abs())
    };
    format!("{sign}{body}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sorts_keys_and_drops_whitespace() {
        let value = json!({ "b": 1, "a": [true, null, "x"], "c": { "z": 0, "y": "q" } });
        assert_eq!(
            canonical(&value),
            r#"{"a":[true,null,"x"],"b":1,"c":{"y":"q","z":0}}"#
        );
    }

    #[test]
    fn escapes_strings_like_json_stringify() {
        let value = json!("quote\" slash\\ nl\n tab\t bell\u{7} del\u{7f} é 😀");
        assert_eq!(
            canonical(&value),
            "\"quote\\\" slash\\\\ nl\\n tab\\t bell\\u0007 del\u{7f} é 😀\""
        );
    }

    #[test]
    fn formats_numbers_like_javascript() {
        let cases = [
            (1.5, "1.5"),
            (1.0, "1"),
            (-2.0, "-2"),
            (0.000001, "0.000001"),
            (1e-7, "1e-7"),
            (1.5e-7, "1.5e-7"),
            (1e21, "1e+21"),
            (1.25e22, "1.25e+22"),
            (123456789012345680000.0, "123456789012345680000"),
            (0.1, "0.1"),
        ];
        for (input, expected) in cases {
            assert_eq!(js_float(input), expected, "{input}");
        }
        assert_eq!(canonical(&json!(1_700_000_000_000_i64)), "1700000000000");
    }

    #[test]
    fn sorts_keys_by_utf16_units() {
        // U+FF5E sorts after U+1F600 in UTF-8 order but before it in UTF-16.
        let value = json!({ "\u{1F600}": 1, "\u{FF5E}": 2 });
        assert_eq!(canonical(&value), "{\"\u{1F600}\":1,\"\u{FF5E}\":2}");
    }
}
