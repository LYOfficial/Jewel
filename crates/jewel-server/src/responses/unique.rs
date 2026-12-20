// SPDX-License-Identifier: GPL-3.0-or-later
//! Keep duplicate keys visible until the full provider envelope and nested
//! function arguments have been checked. `Value` alone keeps the last field.
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::Value;

struct Unique(Value);

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        decoder.deserialize_any(Fields).map(Self)
    }
}

struct Fields;

impl<'de> Visitor<'de> for Fields {
    type Value = Value;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("unambiguous JSON")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Value, M::Error> {
        let mut object = serde_json::Map::new();
        while let Some((name, Unique(value))) = map.next_entry()? {
            if object.insert(name, value).is_some() {
                return Err(serde::de::Error::custom("duplicate field"));
            }
        }
        Ok(Value::Object(object))
    }

    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Value, S::Error> {
        let mut items = Vec::new();
        while let Some(Unique(item)) = seq.next_element()? {
            items.push(item);
        }
        Ok(Value::Array(items))
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(value.into())
    }
}

pub(crate) fn object(bytes: &[u8]) -> Option<Value> {
    let Unique(value) = serde_json::from_slice(bytes).ok()?;
    value.is_object().then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_keys_cannot_override_status_or_tool_fields() {
        for invalid in [
            r#"{"status":"incomplete","status":"completed"}"#,
            r#"{"output":[{"name":"read","n\u0061me":"edit"}]}"#,
            r#"{"usage":{"input_tokens":5,"input_tokens":0}}"#,
            r#"{"call":{"args":[{"id":1,"id":2}]}}"#,
            "[]",
            "{}{}",
        ] {
            assert!(object(invalid.as_bytes()).is_none());
        }
        let valid = br#"{"usage":[null,1,-3,2.5,false,"ok",{},[]]}"#;
        assert_eq!(object(valid), serde_json::from_slice(valid).ok());
    }
}
