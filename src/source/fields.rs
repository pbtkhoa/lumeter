use std::fmt;

use serde::Deserialize as _;
use serde::de::{DeserializeSeed, Deserializer, Error, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};

pub type Fields = &'static [(&'static str, Pick)];

#[derive(Clone, Copy)]
pub enum Pick {
    All,
    Exists,
    Of(Fields),
}

pub fn read_fields(line: &[u8], fields: Fields) -> serde_json::Result<Value> {
    let mut line = serde_json::Deserializer::from_slice(line);
    let value = Pick::Of(fields).deserialize(&mut line)?;
    line.end()?;
    Ok(value)
}

impl<'de> DeserializeSeed<'de> for Pick {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, value: D) -> Result<Value, D::Error> {
        match self {
            Self::All => Value::deserialize(value),
            Self::Exists => IgnoredAny::deserialize(value).map(|_| Value::Null),
            Self::Of(fields) => value.deserialize_any(PickedFields(fields)),
        }
    }
}

struct PickedFields(Fields);

impl<'de> Visitor<'de> for PickedFields {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_bool<E: Error>(self, value: bool) -> Result<Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E: Error>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_u64<E: Error>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_f64<E: Error>(self, value: f64) -> Result<Value, E> {
        Ok(Number::from_f64(value).map_or(Value::Null, Value::Number))
    }

    fn visit_str<E: Error>(self, value: &str) -> Result<Value, E> {
        Ok(Value::String(value.to_string()))
    }

    fn visit_unit<E: Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Value, A::Error> {
        let mut picked = Vec::new();
        while let Some(item) = items.next_element_seed(Pick::Of(self.0))? {
            picked.push(item);
        }
        Ok(Value::Array(picked))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut entries: A) -> Result<Value, A::Error> {
        let mut picked = Map::new();
        while let Some(field) = entries.next_key_seed(FieldName(self.0))? {
            match field {
                Some((name, pick)) => {
                    picked.insert((*name).to_string(), entries.next_value_seed(*pick)?);
                }
                None => {
                    entries.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(Value::Object(picked))
    }
}

struct FieldName(Fields);

impl<'de> DeserializeSeed<'de> for FieldName {
    type Value = Option<&'static (&'static str, Pick)>;

    fn deserialize<D: Deserializer<'de>>(self, name: D) -> Result<Self::Value, D::Error> {
        name.deserialize_str(self)
    }
}

impl Visitor<'_> for FieldName {
    type Value = Option<&'static (&'static str, Pick)>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a field name")
    }

    fn visit_str<E: Error>(self, name: &str) -> Result<Self::Value, E> {
        Ok(self.0.iter().find(|(wanted, _)| *wanted == name))
    }
}
