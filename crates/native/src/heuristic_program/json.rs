use std::cell::{Cell, RefCell};
use std::fmt;

use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};

use super::{MAX_JSON_DEPTH, MAX_SOURCE_BYTES, ProgramError};

// The typed limits permit at most 512 expression nodes and 128 control
// operations. Including their tokens and operands fits below this parse cap.
const MAX_JSON_VALUES: usize = 4096;

pub(super) fn parse(source: &str) -> Result<Value, ProgramError> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(ProgramError::new(
            "$",
            "JSON no larger than 64 KiB",
            "source size limit exceeded",
        ));
    }
    let mut deserializer = serde_json::Deserializer::from_str(source);
    let error = RefCell::new(None);
    let values = Cell::new(0);
    let root = BoundedValue {
        path: "$".into(),
        depth: 0,
        error: &error,
        values: &values,
    };
    let result = root.deserialize(&mut deserializer).and_then(|value| {
        deserializer.end()?;
        Ok(value)
    });
    result.map_err(|syntax| {
        error.into_inner().unwrap_or_else(|| {
            ProgramError::new(
                "$",
                "valid UTF-8 JSON with finite numbers",
                syntax.to_string(),
            )
        })
    })
}

struct BoundedValue<'a> {
    path: String,
    depth: usize,
    error: &'a RefCell<Option<ProgramError>>,
    values: &'a Cell<usize>,
}

impl BoundedValue<'_> {
    fn reject<E: de::Error>(&self, error: ProgramError) -> E {
        let rendered = E::custom(&error);
        self.error.replace(Some(error));
        rendered
    }
}

impl<'a> BoundedValue<'a> {
    fn child(&self, path: String) -> Self {
        Self {
            path,
            depth: self.depth + 1,
            error: self.error,
            values: self.values,
        }
    }
}

impl<'de> DeserializeSeed<'de> for BoundedValue<'_> {
    type Value = Value;

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        if self.depth > MAX_JSON_DEPTH {
            return Err(self.reject(ProgramError::new(
                &self.path,
                "JSON depth at most 24",
                "input nesting limit exceeded",
            )));
        }
        let seen = self.values.get();
        if seen == MAX_JSON_VALUES {
            return Err(self.reject(ProgramError::new(
                &self.path,
                "at most 4096 JSON values",
                "input element limit exceeded",
            )));
        }
        self.values.set(seen + 1);
        let error_slot = self.error;
        let path = self.path.clone();
        deserializer.deserialize_any(self).inspect_err(|error| {
            if error_slot.borrow().is_none() {
                error_slot.replace(Some(ProgramError::new(
                    path,
                    "valid JSON value",
                    error.to_string(),
                )));
            }
        })
    }
}

impl<'de> Visitor<'de> for BoundedValue<'_> {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Value, E> {
        Ok(Value::Number(value.into()))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Value, E> {
        Ok(Value::Number(value.into()))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Value, E> {
        Number::from_f64(value).map(Value::Number).ok_or_else(|| {
            self.reject(ProgramError::new(
                &self.path,
                "finite number",
                "nonfinite number",
            ))
        })
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Value, E> {
        Ok(Value::String(value.to_owned()))
    }

    fn visit_string<E: de::Error>(self, value: String) -> Result<Value, E> {
        Ok(Value::String(value))
    }

    fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut sequence: A) -> Result<Value, A::Error> {
        let mut items = Vec::new();
        while let Some(value) =
            sequence.next_element_seed(self.child(format!("{}[{}]", self.path, items.len())))?
        {
            items.push(value);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut object: A) -> Result<Value, A::Error> {
        let mut fields = Map::new();
        while let Some(key) = object.next_key::<String>()? {
            let path = field_path(&self.path, &key);
            if fields.contains_key(&key) {
                return Err(self.reject(ProgramError::new(
                    path,
                    "unique object key",
                    "duplicate key",
                )));
            }
            fields.insert(key, object.next_value_seed(self.child(path))?);
        }
        Ok(Value::Object(fields))
    }
}

fn field_path(path: &str, key: &str) -> String {
    if !key.is_empty()
        && key
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == b'_')
    {
        format!("{path}.{key}")
    } else {
        format!("{path}[{}]", Value::String(key.to_owned()))
    }
}

pub(super) struct Fields<'a> {
    object: &'a Map<String, Value>,
    path: &'a str,
}

impl<'a> Fields<'a> {
    pub(super) fn new(
        value: &'a Value,
        path: &'a str,
        allowed: &[&str],
    ) -> Result<Self, ProgramError> {
        let object = value
            .as_object()
            .ok_or_else(|| ProgramError::new(path, "object", "incorrect JSON value type"))?;
        if let Some(key) = object.keys().find(|key| !allowed.contains(&key.as_str())) {
            return Err(ProgramError::new(
                field_path(path, key),
                "declared field",
                "unknown field",
            ));
        }
        Ok(Self { object, path })
    }

    pub(super) fn path_of(&self, key: &str) -> String {
        field_path(self.path, key)
    }

    pub(super) fn optional(&self, key: &str) -> Option<&'a Value> {
        self.object.get(key)
    }

    pub(super) fn require(&self, key: &str) -> Result<&'a Value, ProgramError> {
        self.optional(key)
            .ok_or_else(|| ProgramError::new(self.path_of(key), "required field", "missing field"))
    }

    pub(super) fn string(&self, key: &str) -> Result<&'a str, ProgramError> {
        string(self.require(key)?, &self.path_of(key))
    }

    pub(super) fn literal(&self, key: &str, expected: &str) -> Result<(), ProgramError> {
        if self.string(key)? == expected {
            Ok(())
        } else {
            Err(ProgramError::new(
                self.path_of(key),
                expected,
                "unsupported value",
            ))
        }
    }

    pub(super) fn array(&self, key: &str) -> Result<&'a [Value], ProgramError> {
        array(self.require(key)?, &self.path_of(key))
    }

    pub(super) fn integer(&self, key: &str, min: usize, max: usize) -> Result<usize, ProgramError> {
        let path = self.path_of(key);
        let range = min..=max;
        self.require(key)?
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .filter(|value| range.contains(value))
            .ok_or_else(|| {
                ProgramError::new(path, format!("integer in {min}..={max}"), "invalid operand")
            })
    }
}

pub(super) fn array<'a>(value: &'a Value, path: &str) -> Result<&'a [Value], ProgramError> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| ProgramError::new(path, "array", "incorrect JSON value type"))
}

pub(super) fn string<'a>(value: &'a Value, path: &str) -> Result<&'a str, ProgramError> {
    value
        .as_str()
        .ok_or_else(|| ProgramError::new(path, "string", "incorrect JSON value type"))
}
