//! JSON that keeps the order of its keys, and that is written like Python's `json.dumps`.
//!
//! The panel searches `state.json` as text and takes the first match, so the order matters.

use std::fmt;
use std::io;

use serde::de::{DeserializeOwned, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::ser::{SerializeMap, Serializer};
use serde::{Deserialize, Serialize};
use serde_json::ser::{Formatter, PrettyFormatter};
use serde_json::Number;

use super::text::quoted;

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Value {
    #[default]
    Null,
    Bool(bool),
    Number(Number),
    Text(String),
    List(Vec<Value>),
    Map(Map),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Map(pub Vec<(String, Value)>);

impl Map {
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn given(&self, key: &str) -> Option<&Value> {
        self.get(key).filter(|v| **v != Value::Null)
    }

    pub fn text(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Value::as_text)
    }

    pub fn set(&mut self, key: &str, value: impl Into<Value>) {
        let value = value.into();
        match self.0.iter_mut().find(|(k, _)| k == key) {
            Some(entry) => entry.1 = value,
            None => self.0.push((key.to_string(), value)),
        }
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|(k, _)| k.as_str())
    }

    pub fn other_keys(&self, known: &[&str]) -> Vec<&str> {
        let mut keys: Vec<_> = self.keys().filter(|k| !known.contains(k)).collect();
        keys.sort_unstable();
        keys
    }
}

impl Value {
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Value::Text(text) => Some(text),
            _ => None,
        }
    }

    pub fn as_map(&self) -> Option<&Map> {
        match self {
            Value::Map(map) => Some(map),
            _ => None,
        }
    }

    pub fn as_list(&self) -> Option<&[Value]> {
        match self {
            Value::List(list) => Some(list),
            _ => None,
        }
    }

    pub fn as_texts(&self) -> Option<Vec<String>> {
        let text = |v: &Value| v.as_text().map(str::to_string);
        self.as_list()?.iter().map(text).collect()
    }

    pub fn as_integer(&self) -> Option<i64> {
        match self {
            Value::Number(n) => n.as_i64(),
            _ => None,
        }
    }

    pub fn is_true(&self) -> bool {
        match self {
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::Number(n) => n.as_f64() != Some(0.0),
            Value::Text(text) => !text.is_empty(),
            Value::List(list) => !list.is_empty(),
            Value::Map(map) => !map.0.is_empty(),
        }
    }

    /// The text, or any other value as an error shows it.
    pub fn to_text(&self) -> String {
        match self {
            Value::Text(text) => text.clone(),
            other => other.quoted(),
        }
    }

    pub fn quoted(&self) -> String {
        let list = |items: Vec<String>| items.join(", ");
        match self {
            Value::Null => "None".into(),
            Value::Bool(true) => "True".into(),
            Value::Bool(false) => "False".into(),
            Value::Number(n) => n.to_string(),
            Value::Text(text) => quoted(text),
            Value::List(items) => format!("[{}]", list(items.iter().map(Value::quoted).collect())),
            Value::Map(map) => {
                let pair = |(k, v): &(String, Value)| format!("{}: {}", quoted(k), v.quoted());
                format!("{{{}}}", list(map.0.iter().map(pair).collect()))
            }
        }
    }
}

/// `map! { "key" => value }`, in this order.
macro_rules! map {
    ($($key:expr => $value:expr),* $(,)?) => {
        $crate::json::Map(vec![$(($key.to_string(), $crate::json::Value::from($value))),*])
    };
}
pub(crate) use map;

macro_rules! value_from {
    ($($from:ty => |$v:ident| $value:expr),* $(,)?) => {
        $(impl From<$from> for Value {
            fn from($v: $from) -> Self {
                $value
            }
        })*
    };
}

value_from! {
    bool => |v| Value::Bool(v),
    u16 => |v| Value::Number(v.into()),
    u32 => |v| Value::Number(v.into()),
    i64 => |v| Value::Number(v.into()),
    f64 => |v| Number::from_f64(v).map_or(Value::Null, Value::Number),
    &str => |v| Value::Text(v.to_string()),
    String => |v| Value::Text(v),
    Map => |v| Value::Map(v),
}

impl<T: Into<Value>> From<Vec<T>> for Value {
    fn from(v: Vec<T>) -> Self {
        Value::List(v.into_iter().map(Into::into).collect())
    }
}

impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(v: Option<T>) -> Self {
        v.map_or(Value::Null, Into::into)
    }
}

impl Serialize for Map {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        let mut map = to.serialize_map(Some(self.0.len()))?;
        for (key, value) in &self.0 {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

impl Serialize for Value {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        match self {
            Value::Null => to.serialize_unit(),
            Value::Bool(v) => to.serialize_bool(*v),
            Value::Number(v) => v.serialize(to),
            Value::Text(v) => to.serialize_str(v),
            Value::List(v) => v.serialize(to),
            Value::Map(v) => v.serialize(to),
        }
    }
}

impl<'de> Deserialize<'de> for Map {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct Read;
        impl<'de> Visitor<'de> for Read {
            type Value = Map;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut from: A) -> Result<Map, A::Error> {
                let mut map = Map::default();
                while let Some((key, value)) = from.next_entry::<String, Value>()? {
                    map.set(&key, value);
                }
                Ok(map)
            }
        }
        from.deserialize_map(Read)
    }
}

impl<'de> Deserialize<'de> for Value {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct Read;
        impl<'de> Visitor<'de> for Read {
            type Value = Value;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a value")
            }
            fn visit_unit<E>(self) -> Result<Value, E> {
                Ok(Value::Null)
            }
            fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
                Ok(Value::Bool(v))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
                Ok(Value::Number(v.into()))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
                Ok(Value::Number(v.into()))
            }
            fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_str<E>(self, v: &str) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_string<E>(self, v: String) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut from: A) -> Result<Value, A::Error> {
                let mut list = Vec::new();
                while let Some(value) = from.next_element()? {
                    list.push(value);
                }
                Ok(Value::List(list))
            }
            fn visit_map<A: MapAccess<'de>>(self, from: A) -> Result<Value, A::Error> {
                Map::deserialize(serde::de::value::MapAccessDeserializer::new(from)).map(Value::Map)
            }
        }
        from.deserialize_any(Read)
    }
}

/// For a field that can have a wrong type in a file. Then it gets its empty value, and the rest
/// of the file still counts.
pub fn lenient<'de, D: Deserializer<'de>, T: DeserializeOwned + Default>(
    from: D,
) -> Result<T, D::Error> {
    let value = Value::deserialize(from)?;
    let again = serde_json::to_vec(&value).unwrap_or_default();
    Ok(serde_json::from_slice(&again).unwrap_or_default())
}

pub fn truth<'de, D: Deserializer<'de>>(from: D) -> Result<bool, D::Error> {
    Value::deserialize(from).map(|v| v.is_true())
}

pub fn parse(text: &str) -> serde_json::Result<Value> {
    serde_json::from_str(text)
}

/// `json.dumps(value, indent=2)`.
pub fn pretty(value: &impl Serialize) -> String {
    write(value, Indented(PrettyFormatter::new()))
}

/// `json.dumps(value)`.
pub fn compact(value: &impl Serialize) -> String {
    write(value, Spaced)
}

fn write(value: &impl Serialize, format: impl Formatter) -> String {
    let mut out = Vec::new();
    let done = value.serialize(&mut serde_json::Serializer::with_formatter(
        &mut out, format,
    ));
    debug_assert!(done.is_ok());
    String::from_utf8(out).unwrap_or_default()
}

fn write_ascii<W: ?Sized + io::Write>(to: &mut W, text: &str) -> io::Result<()> {
    let plain = |c: char| (' '..='~').contains(&c);
    for c in text.chars() {
        if plain(c) {
            write!(to, "{c}")?;
        } else {
            for unit in c.encode_utf16(&mut [0; 2]) {
                write!(to, "\\u{unit:04x}")?;
            }
        }
    }
    Ok(())
}

struct Indented(PrettyFormatter<'static>);

macro_rules! pass_on {
    ($($name:ident($($arg:ident: $type:ty)?)),* $(,)?) => {
        $(fn $name<W: ?Sized + io::Write>(&mut self, to: &mut W $(, $arg: $type)?) -> io::Result<()> {
            self.0.$name(to $(, $arg)?)
        })*
    };
}

impl Formatter for Indented {
    fn write_string_fragment<W: ?Sized + io::Write>(
        &mut self,
        to: &mut W,
        text: &str,
    ) -> io::Result<()> {
        write_ascii(to, text)
    }
    pass_on! {
        begin_array(), end_array(), begin_array_value(first: bool), end_array_value(),
        begin_object(), end_object(), begin_object_key(first: bool),
        begin_object_value(), end_object_value(),
    }
}

struct Spaced;

impl Formatter for Spaced {
    fn write_string_fragment<W: ?Sized + io::Write>(
        &mut self,
        to: &mut W,
        text: &str,
    ) -> io::Result<()> {
        write_ascii(to, text)
    }
    fn begin_array_value<W: ?Sized + io::Write>(
        &mut self,
        to: &mut W,
        first: bool,
    ) -> io::Result<()> {
        to.write_all(if first { b"" } else { b", " })
    }
    fn begin_object_key<W: ?Sized + io::Write>(
        &mut self,
        to: &mut W,
        first: bool,
    ) -> io::Result<()> {
        to.write_all(if first { b"" } else { b", " })
    }
    fn begin_object_value<W: ?Sized + io::Write>(&mut self, to: &mut W) -> io::Result<()> {
        to.write_all(b": ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_and_format_follow_python() {
        let text = r#"{"b": 1, "a": [], "z": {}, "b": [true, null, -2, 1.5, "\u00e9\ud83d\udd12\u007f\n\"\\/"]}"#;
        let value = parse(text).unwrap();
        assert_eq!(
            pretty(&value),
            "{\n  \"b\": [\n    true,\n    null,\n    -2,\n    1.5,\n    \
             \"\\u00e9\\ud83d\\udd12\\u007f\\n\\\"\\\\/\"\n  ],\n  \"a\": [],\n  \"z\": {}\n}"
        );
        assert_eq!(
            compact(&map! { "kind" => "file", "mode" => 420u32, "l" => vec!["a", "b"] }),
            r#"{"kind": "file", "mode": 420, "l": ["a", "b"]}"#
        );
    }

    #[test]
    fn values_in_errors_follow_python() {
        let value = parse(r#"{"a": [1, true, null, "it's"], "b": 1.5}"#).unwrap();
        assert_eq!(
            value.quoted(),
            r#"{'a': [1, True, None, "it's"], 'b': 1.5}"#
        );
        assert_eq!(Value::from("x").to_text(), "x");
    }

    #[test]
    fn deep_nesting_is_an_error_and_not_a_crash() {
        assert!(parse(&"[".repeat(100_000)).is_err());
    }
}
