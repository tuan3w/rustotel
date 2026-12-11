// Portions derived from opentelemetry-python (Apache-2.0), modified: ported to Rust.
//! `AnyValue`, `KeyValue` and attribute encoding: `_encode_value`, `_encode_key_value` and
//! `_encode_attributes` of `common/_internal/__init__.py`.

use super::wire::{
    len_field_len, open, put_bytes_field, put_len_header, put_str_field, put_tag, put_varint,
    str_field_len, tag_len, varint_len, WIRE_FIXED64, WIRE_VARINT,
};
use rustotel_core::diag;
use rustotel_core::Value;
use std::error::Error;
use std::fmt;

const LOGGER: &str = "opentelemetry.exporter.otlp.proto.common._internal";

mod any_value_field {
    pub(super) const STRING: u32 = 1;
    pub(super) const BOOL: u32 = 2;
    pub(super) const INT: u32 = 3;
    pub(super) const DOUBLE: u32 = 4;
    pub(super) const ARRAY: u32 = 5;
    pub(super) const KVLIST: u32 = 6;
    pub(super) const BYTES: u32 = 7;
}

mod key_value_field {
    pub(super) const KEY: u32 = 1;
    pub(super) const VALUE: u32 = 2;
}

/// A [`Value`] the OTLP encoder cannot represent. The key holding it is skipped.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EncodeError {
    /// Python `Exception("Invalid type <name> of value")`: a value of an unsupported type.
    InvalidType(String),
    /// Python `ValueError("Value out of range: <n>")` raised by protobuf for an `int` outside
    /// `int64`; carries the decimal digits.
    OutOfRange(String),
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EncodeError::InvalidType(name) => write!(f, "Invalid type {name} of value"),
            EncodeError::OutOfRange(digits) => write!(f, "Value out of range: {digits}"),
        }
    }
}

impl Error for EncodeError {}

/// An `AnyValue` member whose encoded size is known without writing it.
#[derive(Clone, Copy)]
enum Scalar<'a> {
    Null,
    Bool(bool),
    Int(i64),
    Double(f64),
    Str(&'a str),
    Bytes(&'a [u8]),
}

impl Scalar<'_> {
    /// Size of the `AnyValue` message body. A `None` is an `AnyValue` with no member at all.
    #[inline]
    fn body_len(self) -> usize {
        match self {
            Scalar::Null => 0,
            Scalar::Bool(_) => tag_len(any_value_field::BOOL) + 1,
            // `i as u64`: protobuf `int64` is the two's complement bit pattern.
            Scalar::Int(i) => tag_len(any_value_field::INT) + varint_len(i as u64),
            Scalar::Double(_) => tag_len(any_value_field::DOUBLE) + 8,
            Scalar::Str(s) => len_field_len(any_value_field::STRING, s.len()),
            Scalar::Bytes(b) => len_field_len(any_value_field::BYTES, b.len()),
        }
    }

    /// Writes the `AnyValue` body. The oneof member is written even at its default value.
    #[inline]
    fn put_body(self, out: &mut Vec<u8>) {
        match self {
            Scalar::Null => {}
            Scalar::Bool(b) => {
                put_tag(out, any_value_field::BOOL, WIRE_VARINT);
                out.push(u8::from(b));
            }
            Scalar::Int(i) => {
                put_tag(out, any_value_field::INT, WIRE_VARINT);
                put_varint(out, i as u64);
            }
            Scalar::Double(d) => {
                put_tag(out, any_value_field::DOUBLE, WIRE_FIXED64);
                out.extend_from_slice(&d.to_bits().to_le_bytes());
            }
            Scalar::Str(s) => put_bytes_field(out, any_value_field::STRING, s.as_bytes()),
            Scalar::Bytes(b) => put_bytes_field(out, any_value_field::BYTES, b),
        }
    }
}

/// How a [`Value`] is laid out: scalars have a known size, containers are back-patched.
#[derive(Clone, Copy)]
enum Shape<'a> {
    Scalar(Scalar<'a>),
    Array(&'a [Value]),
    Map(&'a [(String, Value)]),
}

impl<'a> Shape<'a> {
    #[inline]
    fn of(value: &'a Value) -> Result<Self, EncodeError> {
        Ok(match value {
            Value::Null => Shape::Scalar(Scalar::Null),
            Value::Bool(b) => Shape::Scalar(Scalar::Bool(*b)),
            Value::Int(i) => Shape::Scalar(Scalar::Int(*i)),
            Value::Double(d) => Shape::Scalar(Scalar::Double(*d)),
            Value::String(s) => Shape::Scalar(Scalar::Str(s)),
            Value::Bytes(b) => Shape::Scalar(Scalar::Bytes(b)),
            Value::Array(items) => Shape::Array(items),
            Value::Map(entries) => Shape::Map(entries),
            Value::Unsupported(opaque) => {
                return Err(EncodeError::InvalidType(opaque.type_repr.clone()))
            }
            Value::BigInt(digits) => return Err(EncodeError::OutOfRange(digits.clone())),
            // `Value` is `#[non_exhaustive]`: a kind added later has no OTLP mapping yet.
            _ => return Err(EncodeError::InvalidType("unknown".to_owned())),
        })
    }

    /// Writes the `AnyValue` message body.
    fn put_body(self, out: &mut Vec<u8>) -> Result<(), EncodeError> {
        match self {
            Shape::Scalar(scalar) => scalar.put_body(out),
            Shape::Array(items) => {
                let prefix = open(out, any_value_field::ARRAY, 1);
                for item in items {
                    put_any_value_field(out, 1, item)?;
                }
                prefix.close(out);
            }
            Shape::Map(entries) => {
                let prefix = open(out, any_value_field::KVLIST, 1);
                for (key, value) in entries {
                    put_key_value(out, 1, key, value)?;
                }
                prefix.close(out);
            }
        }
        Ok(())
    }
}

/// `_encode_value` as the length-delimited field `field` (an `AnyValue` inside a `KeyValue`
/// or an `ArrayValue`). On error `out` is left partially written; the caller truncates it.
fn put_any_value_field(out: &mut Vec<u8>, field: u32, value: &Value) -> Result<(), EncodeError> {
    put_shape_field(out, field, Shape::of(value)?)
}

fn put_shape_field(out: &mut Vec<u8>, field: u32, shape: Shape<'_>) -> Result<(), EncodeError> {
    if let Shape::Scalar(scalar) = shape {
        put_len_header(out, field, scalar.body_len());
        scalar.put_body(out);
        return Ok(());
    }
    let prefix = open(out, field, 1);
    shape.put_body(out)?;
    prefix.close(out);
    Ok(())
}

/// `_encode_key_value` as the field `field` of the enclosing message. `KeyValue.value` is
/// always set, even for `None`. On error `out` is left partially written.
pub(super) fn put_key_value(
    out: &mut Vec<u8>,
    field: u32,
    key: &str,
    value: &Value,
) -> Result<(), EncodeError> {
    let shape = Shape::of(value)?;
    if let Shape::Scalar(scalar) = shape {
        let value_len = scalar.body_len();
        let body_len = str_field_len(key_value_field::KEY, key)
            + len_field_len(key_value_field::VALUE, value_len);
        put_len_header(out, field, body_len);
        put_str_field(out, key_value_field::KEY, key);
        put_len_header(out, key_value_field::VALUE, value_len);
        scalar.put_body(out);
        return Ok(());
    }
    let prefix = open(out, field, 1);
    put_str_field(out, key_value_field::KEY, key);
    put_shape_field(out, key_value_field::VALUE, shape)?;
    prefix.close(out);
    Ok(())
}

/// Appends the `AnyValue` message body of `value` (no tag, no length): `_encode_value`.
///
/// # Errors
///
/// [`EncodeError`] for an unsupported value or an integer outside `int64`, also when nested in
/// an array or map; `out` is then left unchanged.
pub fn encode_any_value(value: &Value, out: &mut Vec<u8>) -> Result<(), EncodeError> {
    let start = out.len();
    let result = Shape::of(value).and_then(|shape| shape.put_body(out));
    if result.is_err() {
        out.truncate(start);
    }
    result
}

/// `_encode_attributes`: one `KeyValue` per attribute as the repeated field `field`. An
/// attribute whose value cannot be encoded is skipped and logged (Python `_logger.exception`).
pub fn encode_attributes(field: u32, attrs: &[(String, Value)], out: &mut Vec<u8>) {
    put_attributes(out, field, attrs);
}

pub(super) fn put_attributes<'a>(
    out: &mut Vec<u8>,
    field: u32,
    attrs: impl IntoIterator<Item = &'a (String, Value)>,
) {
    for (key, value) in attrs {
        let start = out.len();
        if let Err(error) = put_key_value(out, field, key, value) {
            out.truncate(start);
            diag::error(LOGGER, &format!("Failed to encode key {key}: {error}"));
        }
    }
}
