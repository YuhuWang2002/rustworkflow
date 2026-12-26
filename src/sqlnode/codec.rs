//! PostgreSQL Bind uses text parameters, while result columns arrive in the
//! binary format. Never interpolate input values into the SQL statement.
use bytes::BytesMut;
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, SecondsFormat, Utc};
use serde_json::{Map, Number, Value};
use std::{error::Error, fmt, fmt::Write};
use tokio_postgres::{
    Row,
    types::{Format, FromSql, IsNull, Kind, ToSql, Type, to_sql_checked},
};
use uuid::Uuid;

type CodecError = Box<dyn Error + Sync + Send>;

pub(super) struct Param<'a>(pub &'a Value);

impl fmt::Debug for Param<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

impl ToSql for Param<'_> {
    fn to_sql(&self, ty: &Type, out: &mut BytesMut) -> Result<IsNull, CodecError> {
        match self.0 {
            Value::Null => return Ok(IsNull::Yes),
            Value::String(s) => out.extend_from_slice(s.as_bytes()),
            Value::Array(items) if matches!(ty.kind(), Kind::Array(_)) => {
                // Escape each element in PostgreSQL's array text format.
                out.extend_from_slice(b"{");
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.extend_from_slice(b",");
                    }
                    if item.is_null() {
                        out.extend_from_slice(b"NULL");
                        continue;
                    }
                    let s = match item {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    out.extend_from_slice(b"\"");
                    for byte in s.bytes() {
                        if matches!(byte, b'\\' | b'"') {
                            out.extend_from_slice(b"\\");
                        }
                        out.extend_from_slice(&[byte]);
                    }
                    out.extend_from_slice(b"\"");
                }
                out.extend_from_slice(b"}");
            }
            value => out.extend_from_slice(value.to_string().as_bytes()),
        }
        Ok(IsNull::No)
    }

    fn accepts(_: &Type) -> bool {
        true
    }

    fn encode_format(&self, _: &Type) -> Format {
        Format::Text
    }

    to_sql_checked!();
}

// Keep raw fields borrowed until we know the column type and the node's
// largeNumbersOutput setting. This also works for nullable array elements.
struct Raw<'a>(&'a [u8]);

impl<'a> FromSql<'a> for Raw<'a> {
    fn from_sql(_: &Type, raw: &'a [u8]) -> Result<Self, CodecError> {
        Ok(Self(raw))
    }

    fn accepts(_: &Type) -> bool {
        true
    }
}

/// NUMERIC consists of base-10000 digits, a signed weight (power of the
/// first digit) and a decimal scale. Preserve precision and trailing zeroes.
fn decimal(raw: &[u8]) -> Result<String, CodecError> {
    if raw.len() < 8 {
        return Err("Invalid NUMERIC".into());
    }
    let word = |i| u16::from_be_bytes([raw[i], raw[i + 1]]);
    let count = usize::from(word(0));
    let weight = i32::from(word(2) as i16);
    let scale = usize::from(word(6));
    if raw.len() != 8 + count * 2 || scale > 16383 {
        return Err("Invalid NUMERIC length or scale".into());
    }
    let mut text = match word(4) {
        0 => String::new(),
        0x4000 => String::from("-"),
        0xc000 => return Ok("NaN".into()),
        0xd000 => return Ok("Infinity".into()),
        0xf000 => return Ok("-Infinity".into()),
        _ => return Err("Invalid NUMERIC sign".into()),
    };
    let digit = |power: i32| -> Result<u16, CodecError> {
        let index = (weight - power) as usize;
        if index >= count {
            return Ok(0);
        }
        let value = word(8 + index * 2);
        if value > 9999 {
            return Err("Invalid NUMERIC digit".into());
        }
        Ok(value)
    };
    write!(text, "{}", digit(weight.max(0))?)?;
    for power in (0..weight).rev() {
        write!(text, "{:04}", digit(power)?)?;
    }
    if scale > 0 {
        text.push('.');
        let len = text.len() + scale;
        for group in 1..=scale.div_ceil(4) {
            write!(text, "{:04}", digit(-(group as i32))?)?;
        }
        text.truncate(len);
    }
    Ok(text)
}

// PostgreSQL JSON accepts escaped NULs, but the queue's JSONB cannot
// store them. Reject these values before committing the business transaction.
fn contains_nul(value: &Value) -> bool {
    match value {
        Value::String(s) => s.contains('\0'),
        Value::Array(items) => items.iter().any(contains_nul),
        Value::Object(obj) => obj
            .iter()
            .any(|(key, val)| key.contains('\0') || contains_nul(val)),
        _ => false,
    }
}

fn decode(ty: &Type, raw: &[u8], numbers: bool, budget: &mut usize) -> Result<Value, CodecError> {
    let value = match *ty {
        Type::BOOL => Value::from(bool::from_sql(ty, raw)?),
        Type::INT2 => Value::from(i16::from_sql(ty, raw)?),
        Type::INT4 => Value::from(i32::from_sql(ty, raw)?),
        Type::OID => Value::from(u32::from_sql(ty, raw)?),
        Type::INT8 => {
            let int = i64::from_sql(ty, raw)?;
            if numbers {
                Value::from(int)
            } else {
                Value::String(int.to_string())
            }
        }
        Type::NUMERIC => {
            let text = decimal(raw)?;
            if numbers && let Ok(number) = text.parse::<Number>() {
                Value::Number(number)
            } else {
                Value::String(text)
            }
        }
        Type::FLOAT4 => Value::from(f32::from_sql(ty, raw)?),
        Type::FLOAT8 => Value::from(f64::from_sql(ty, raw)?),
        Type::JSON | Type::JSONB => {
            let value = Value::from_sql(ty, raw)?;
            if *ty == Type::JSON && contains_nul(&value) {
                return Err("Unsupported NUL in Postgres JSON".into());
            }
            value
        }
        Type::UUID => Value::String(Uuid::from_sql(ty, raw)?.to_string()),
        Type::DATE => Value::String(NaiveDate::from_sql(ty, raw)?.to_string()),
        Type::TIME => Value::String(NaiveTime::from_sql(ty, raw)?.to_string()),
        Type::TIMESTAMP => Value::String(
            NaiveDateTime::from_sql(ty, raw)?
                .format("%Y-%m-%dT%H:%M:%S%.f")
                .to_string(),
        ),
        Type::TIMESTAMPTZ => Value::String(
            DateTime::<Utc>::from_sql(ty, raw)?.to_rfc3339_opts(SecondsFormat::AutoSi, true),
        ),
        Type::BYTEA => {
            let mut hex = String::from("\\x");
            for byte in raw {
                write!(hex, "{byte:02x}")?;
            }
            Value::String(hex)
        }
        Type::VOID => Value::Null,
        Type::TEXT
        | Type::NAME
        | Type::VARCHAR
        | Type::BPCHAR
        | Type::XML
        | Type::CHAR
        | Type::UNKNOWN => Value::String(std::str::from_utf8(raw)?.to_owned()),
        _ => match ty.kind() {
            Kind::Domain(base) => return decode(base, raw, numbers, budget),
            Kind::Enum(_) => Value::String(std::str::from_utf8(raw)?.to_owned()),
            Kind::Array(inner) => {
                let items = Vec::<Option<Raw>>::from_sql(ty, raw)?;
                let mut values = Vec::new();
                for item in items {
                    values.push(match item {
                        None => Value::Null,
                        Some(Raw(bytes)) => decode(inner, bytes, numbers, budget)?,
                    });
                }
                Value::Array(values)
            }
            _ => return Err("Unsupported PostgreSQL type".into()),
        },
    };
    // NUMERIC exponents can expand small array elements into very long strings.
    if let Value::String(s) = &value {
        *budget = budget.checked_sub(s.len()).ok_or("Output exceeds 4 MiB")?;
    }
    Ok(value)
}

pub(super) fn row_to_json(row: &Row, numbers: bool) -> Result<Value, String> {
    let mut out = Map::new();
    let mut budget = super::MAX_BYTES;
    for (i, column) in row.columns().iter().enumerate() {
        let raw = row
            .try_get::<_, Option<Raw>>(i)
            .map_err(|_| "Invalid Postgres row")?;
        let value = match raw {
            None => Value::Null,
            Some(Raw(bytes)) => decode(column.type_(), bytes, numbers, &mut budget).map_err(|_| {
                format!("Cannot decode Postgres column {} ({}). Check size and type or cast to text in SQL", i + 1, column.type_().name())
            })?,
        };
        out.insert(column.name().to_owned(), value);
    }
    Ok(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_scale_and_range() {
        let convert = |fields: &[u16]| {
            let bytes = fields
                .iter()
                .flat_map(|f| f.to_be_bytes())
                .collect::<Vec<_>>();
            decimal(&bytes)
        };
        assert_eq!(convert(&[0, 0, 0, 3]).unwrap(), "0.000");
        assert_eq!(convert(&[1, 2, 0, 0, 13]).unwrap(), "1300000000");
        assert_eq!(
            convert(&[3, 1, 0x4000, 2, 123, 2, 3100]).unwrap(),
            "-1230002.31"
        );
        assert_eq!(convert(&[1, 65534, 0, 7, 2000]).unwrap(), "0.0000200");
        assert_eq!(convert(&[0, 0, 0xc000, 0]).unwrap(), "NaN");
        assert!(convert(&[1, 1, 0, 0, 10000]).is_err());
        assert!(convert(&[3, 0, 0, 0, 2]).is_err());
    }
}
