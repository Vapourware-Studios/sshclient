//! The part of V8's value serializer that Termius records use: what
//! Chromium stores as an IndexedDB value. Ported from the `V8Parser` in
//! termiusImport.js, quirks included, except that a truncated array ends
//! where the bytes end instead of looping forever.

use indexmap::IndexMap;
use serde_json::{Map, Value};

/// An object's properties in insertion order. `None` is `undefined`: the key
/// is there (and counts), but has no value a JSON reply could carry.
pub type Fields = IndexMap<String, Option<Value>>;

const TAG_ONE_BYTE_STRING: u8 = 0x22;
const TAG_TWO_BYTE_STRING: u8 = 0x63;
const TAG_UTF8_STRING: u8 = 0x53;
const TAG_INT32: u8 = 0x49;
const TAG_UINT32: u8 = 0x55;
const TAG_DOUBLE: u8 = 0x4e;
const TAG_NULL: u8 = 0x30;
const TAG_UNDEFINED: u8 = 0x5f;
const TAG_TRUE: u8 = 0x54;
const TAG_FALSE: u8 = 0x46;
const TAG_BEGIN_OBJECT: u8 = 0x6f;
const TAG_END_OBJECT: u8 = 0x7b;
const TAG_BEGIN_DENSE_ARRAY: u8 = 0x41;
const TAG_END_DENSE_ARRAY: u8 = 0x24;
const TAG_BEGIN_SPARSE_ARRAY: u8 = 0x61;
const TAG_END_SPARSE_ARRAY: u8 = 0x40;
const VARINT_MAX_SHIFT: u32 = 64;

/// The first object in a stored value: the record envelope.
pub fn decode_envelope(bytes: &[u8]) -> Option<Fields> {
    let start = bytes.iter().position(|&b| b == TAG_BEGIN_OBJECT)?;
    let mut parser = Parser {
        bytes,
        pos: start + 1,
    };
    Some(parser.read_object())
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn advance(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    fn varint(&mut self) -> Option<u128> {
        let mut value = 0u128;
        let mut shift = 0;
        while shift < VARINT_MAX_SHIFT {
            let b = self.advance()?;
            value |= u128::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Some(value);
            }
            shift += 7;
        }
        None
    }

    fn skip_padding(&mut self) {
        while matches!(self.peek(), Some(0x00 | 0xff)) {
            self.pos += 1;
        }
    }

    fn read_string(&mut self, tag: u8) -> Option<String> {
        let len = usize::try_from(self.varint()?).ok()?;
        let end = self.pos.checked_add(len)?;
        let bytes = self.bytes.get(self.pos..end)?;
        self.pos = end;
        match tag {
            TAG_ONE_BYTE_STRING => Some(bytes.iter().map(|&b| char::from(b)).collect()),
            TAG_TWO_BYTE_STRING => {
                if len % 2 != 0 {
                    return None;
                }
                let units: Vec<u16> = bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|p| u16::from_le_bytes([p[0], p[1]]))
                    .collect();
                Some(String::from_utf16_lossy(&units))
            }
            TAG_UTF8_STRING => Some(String::from_utf8_lossy(bytes).into_owned()),
            _ => None,
        }
    }

    /// `None` is `undefined`.
    fn read_value(&mut self) -> Option<Value> {
        self.skip_padding();
        let tag = self.advance()?;
        match tag {
            TAG_ONE_BYTE_STRING | TAG_TWO_BYTE_STRING | TAG_UTF8_STRING => {
                Some(self.read_string(tag).map_or(Value::Null, Value::String))
            }
            TAG_INT32 => {
                let v = self.varint()?;
                let zigzag = ((v >> 1) as i128) ^ -((v & 1) as i128);
                Some(number(zigzag as f64))
            }
            TAG_UINT32 => self.varint().map(|v| number(v as f64)),
            TAG_DOUBLE => self.read_double(),
            TAG_NULL | TAG_UNDEFINED => Some(Value::Null),
            TAG_TRUE => Some(Value::Bool(true)),
            TAG_FALSE => Some(Value::Bool(false)),
            TAG_BEGIN_OBJECT => Some(to_object(self.read_object())),
            TAG_BEGIN_DENSE_ARRAY => Some(self.read_array(TAG_END_DENSE_ARRAY)),
            TAG_BEGIN_SPARSE_ARRAY => Some(self.read_array(TAG_END_SPARSE_ARRAY)),
            _ => None,
        }
    }

    fn read_double(&mut self) -> Option<Value> {
        let raw: [u8; 8] = self.bytes.get(self.pos..self.pos + 8)?.try_into().ok()?;
        self.pos += 8;
        let d = f64::from_le_bytes(raw);
        Some(if d.is_finite() {
            number(d)
        } else {
            Value::Null
        })
    }

    fn read_object(&mut self) -> Fields {
        let mut map = Fields::new();
        loop {
            self.skip_padding();
            if self.peek() == Some(TAG_END_OBJECT) {
                self.pos += 1;
                self.varint();
                return map;
            }
            let Some(key_tag) = self.advance() else {
                return map;
            };
            if !matches!(
                key_tag,
                TAG_ONE_BYTE_STRING | TAG_TWO_BYTE_STRING | TAG_UTF8_STRING
            ) {
                return map;
            }
            let Some(key) = self.read_string(key_tag) else {
                return map;
            };
            let value = self.read_value();
            map.insert(key, value);
        }
    }

    fn read_array(&mut self, terminator: u8) -> Value {
        self.varint();
        let mut items = Vec::new();
        loop {
            self.skip_padding();
            match self.peek() {
                None => return Value::Array(items),
                Some(b) if b == terminator => {
                    self.pos += 1;
                    self.varint();
                    self.varint();
                    return Value::Array(items);
                }
                Some(_) => items.push(self.read_value().unwrap_or(Value::Null)),
            }
        }
    }
}

/// A JS number as JSON: whole numbers stay integers, as JSON.stringify
/// writes them.
pub fn number(n: f64) -> Value {
    const MAX_SAFE: f64 = 9_007_199_254_740_991.0;
    if n.fract() == 0.0 && n.abs() <= MAX_SAFE {
        Value::from(n as i64)
    } else {
        serde_json::Number::from_f64(n).map_or(Value::Null, Value::Number)
    }
}

/// A nested object as JSON; `undefined` properties drop out, as they do
/// from JSON.stringify.
fn to_object(fields: Fields) -> Value {
    let map: Map<String, Value> = fields
        .into_iter()
        .filter_map(|(k, v)| v.map(|v| (k, v)))
        .collect();
    Value::Object(map)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    pub fn push_varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
    }

    pub fn push_str(s: &str, out: &mut Vec<u8>) {
        out.push(TAG_ONE_BYTE_STRING);
        push_varint(s.len() as u64, out);
        out.extend_from_slice(s.as_bytes());
    }

    pub fn push_int(value: i64, out: &mut Vec<u8>) {
        out.push(TAG_INT32);
        push_varint(((value << 1) ^ (value >> 63)) as u64, out);
    }

    pub fn push_key_int(key: &str, value: i64, out: &mut Vec<u8>) {
        push_str(key, out);
        push_int(value, out);
    }

    pub fn push_key_str(key: &str, value: &str, out: &mut Vec<u8>) {
        push_str(key, out);
        push_str(value, out);
    }

    pub fn push_key_obj_id(key: &str, id: i64, out: &mut Vec<u8>) {
        push_str(key, out);
        out.push(TAG_BEGIN_OBJECT);
        push_key_int("id", id, out);
        close_obj(1, out);
    }

    pub fn close_obj(props: u64, out: &mut Vec<u8>) {
        out.push(TAG_END_OBJECT);
        push_varint(props, out);
    }

    #[test]
    fn decodes_a_flat_object() {
        let mut bytes = vec![0xff, 0x0f, TAG_BEGIN_OBJECT];
        push_key_int("id", 7_347_589, &mut bytes);
        push_key_str("updated_at", "2026-04-08T16:37:59", &mut bytes);
        push_key_str("status", "SYNCHRONIZED", &mut bytes);
        close_obj(3, &mut bytes);

        let obj = decode_envelope(&bytes).unwrap();
        assert_eq!(obj["id"], Some(json!(7_347_589)));
        assert_eq!(obj["updated_at"], Some(json!("2026-04-08T16:37:59")));
        assert_eq!(obj["status"], Some(json!("SYNCHRONIZED")));
    }

    #[test]
    fn decodes_nested_objects_and_null() {
        let mut bytes = vec![TAG_BEGIN_OBJECT];
        push_key_int("id", 45_716_684, &mut bytes);
        push_key_obj_id("ssh_config", 45_672_876, &mut bytes);
        push_str("group", &mut bytes);
        bytes.push(TAG_NULL);
        close_obj(3, &mut bytes);

        let obj = decode_envelope(&bytes).unwrap();
        assert_eq!(obj["ssh_config"], Some(json!({ "id": 45_672_876 })));
        assert_eq!(obj["group"], Some(Value::Null));
    }

    #[test]
    fn decodes_every_scalar_kind() {
        let mut bytes = vec![TAG_BEGIN_OBJECT];
        push_key_int("neg", -5, &mut bytes);
        push_str("u", &mut bytes);
        bytes.push(TAG_UINT32);
        push_varint(300, &mut bytes);
        push_str("d", &mut bytes);
        bytes.push(TAG_DOUBLE);
        bytes.extend_from_slice(&1.5f64.to_le_bytes());
        push_str("nan", &mut bytes);
        bytes.push(TAG_DOUBLE);
        bytes.extend_from_slice(&f64::NAN.to_le_bytes());
        push_str("t", &mut bytes);
        bytes.push(TAG_TRUE);
        push_str("two", &mut bytes);
        bytes.push(TAG_TWO_BYTE_STRING);
        push_varint(4, &mut bytes);
        bytes.extend_from_slice(&[b'h', 0, 0xe9, 0]);
        push_str("arr", &mut bytes);
        bytes.push(TAG_BEGIN_DENSE_ARRAY);
        push_varint(2, &mut bytes);
        push_int(1, &mut bytes);
        bytes.push(TAG_FALSE);
        bytes.push(TAG_END_DENSE_ARRAY);
        push_varint(0, &mut bytes);
        push_varint(2, &mut bytes);
        push_str("odd", &mut bytes);
        bytes.push(0x99);
        close_obj(8, &mut bytes);

        let obj = decode_envelope(&bytes).unwrap();
        assert_eq!(obj["neg"], Some(json!(-5)));
        assert_eq!(obj["u"], Some(json!(300)));
        assert_eq!(obj["d"], Some(json!(1.5)));
        assert_eq!(obj["nan"], Some(Value::Null));
        assert_eq!(obj["t"], Some(json!(true)));
        assert_eq!(obj["two"], Some(json!("hé")));
        assert_eq!(obj["arr"], Some(json!([1, false])));
        assert_eq!(obj.get("odd"), Some(&None), "unknown tags are undefined");
    }

    #[test]
    fn a_truncated_array_ends_instead_of_hanging() {
        let mut bytes = vec![TAG_BEGIN_OBJECT];
        push_str("arr", &mut bytes);
        bytes.push(TAG_BEGIN_DENSE_ARRAY);
        push_varint(3, &mut bytes);
        push_int(1, &mut bytes);
        let obj = decode_envelope(&bytes).unwrap();
        assert_eq!(obj["arr"], Some(json!([1])));
    }

    #[test]
    fn no_object_means_no_envelope() {
        assert!(decode_envelope(&[0x01, 0x02]).is_none());
    }
}
