//! Binding command-table parameters ([`rpt_query::BoundParam`]) as typed PostgreSQL parameters.
//!
//! The query is prepared first, so the server infers each `$n`'s type from its context (e.g. the
//! signature of the set-returning function the command calls). Each report value is then encoded in
//! PostgreSQL's binary format **as that inferred type** — the value never becomes SQL text. A value
//! that cannot represent the inferred type (a fractional number for an `integer`, a non-date string
//! for a `date`, …) is a bind error naming the parameter, not a silent coercion.
//!
//! Supported target types: `boolean`, `smallint`/`integer`/`bigint`, `real`/`double precision`,
//! `numeric`, `text`/`varchar`/`char`/`name`, `date`, `timestamp`, `time`. Anything else (e.g.
//! `timestamptz`, whose meaning depends on a time zone the report does not carry) is refused with a
//! message suggesting an explicit cast in the command.

use bytes::BytesMut;
use postgres::types::{to_sql_checked, IsNull, ToSql, Type};
use rpt_query::{BoundParam, Date, Time, Value};
use std::error::Error;

type BoxError = Box<dyn Error + Sync + Send>;

/// Days from the Unix epoch (1970-01-01) to PostgreSQL's epoch (2000-01-01).
const PG_EPOCH_DAYS: i64 = 10_957;
const MICROS_PER_SEC: i64 = 1_000_000;

/// A report parameter value bound to one `$n` of a prepared statement.
#[derive(Debug)]
pub(crate) struct PgParam<'a>(pub(crate) &'a BoundParam);

impl ToSql for PgParam<'_> {
    fn to_sql(&self, ty: &Type, out: &mut BytesMut) -> Result<IsNull, BoxError> {
        encode(&self.0.value, ty, out)
            .map_err(|e| format!("parameter {{?{}}}: {e}", self.0.name).into())
    }

    // Every type is "accepted" here so that an unsupported one reaches `to_sql`, which reports it
    // with the parameter's name instead of the driver's generic type-mismatch message.
    fn accepts(_: &Type) -> bool {
        true
    }

    to_sql_checked!();
}

/// Encode `value` as PostgreSQL type `ty` (binary format). `Null` is SQL NULL for every type.
fn encode(value: &Value, ty: &Type, out: &mut BytesMut) -> Result<IsNull, BoxError> {
    if matches!(value, Value::Null) {
        return Ok(IsNull::Yes);
    }
    match *ty {
        Type::BOOL => as_bool(value)?.to_sql(ty, out),
        Type::INT2 => i16::try_from(as_integer(value)?)
            .map_err(|_| out_of_range(value, ty))?
            .to_sql(ty, out),
        Type::INT4 => i32::try_from(as_integer(value)?)
            .map_err(|_| out_of_range(value, ty))?
            .to_sql(ty, out),
        Type::INT8 => as_integer(value)?.to_sql(ty, out),
        #[allow(clippy::cast_possible_truncation)]
        Type::FLOAT4 => (as_number(value)? as f32).to_sql(ty, out),
        Type::FLOAT8 => as_number(value)?.to_sql(ty, out),
        Type::NUMERIC => {
            encode_numeric(as_number(value)?, out)?;
            Ok(IsNull::No)
        }
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME | Type::UNKNOWN => {
            as_text(value)?.as_str().to_sql(ty, out)
        }
        // DATE is an i32 day count from 2000-01-01; TIMESTAMP/TIME are i64 microseconds.
        Type::DATE => {
            let days = as_date_days(value)? - PG_EPOCH_DAYS;
            i32::try_from(days)
                .map_err(|_| out_of_range(value, ty))?
                .to_sql(&Type::INT4, out)
        }
        Type::TIMESTAMP => {
            let (days, secs) = as_datetime(value)?;
            ((days - PG_EPOCH_DAYS) * 86_400 * MICROS_PER_SEC + secs * MICROS_PER_SEC)
                .to_sql(&Type::INT8, out)
        }
        Type::TIME => (as_time_secs(value)? * MICROS_PER_SEC).to_sql(&Type::INT8, out),
        _ => Err(format!(
            "PostgreSQL inferred type `{ty}` for this placeholder, which this renderer cannot bind; \
             add an explicit cast in the SQL Command (e.g. `{{?Name}}::text` or `::date`)"
        )
        .into()),
    }
}

fn mismatch(value: &Value, want: &str) -> BoxError {
    format!("cannot bind {} as {want}", describe(value)).into()
}

fn out_of_range(value: &Value, ty: &Type) -> BoxError {
    format!("{} is out of range for `{ty}`", describe(value)).into()
}

/// A short description of a value for error messages (strings are not echoed in full).
fn describe(value: &Value) -> String {
    match value {
        Value::Str(s) if s.chars().count() > 40 => "a long string".to_string(),
        Value::Str(s) => format!("string {s:?}"),
        other => format!("{other:?}"),
    }
}

fn as_number(value: &Value) -> Result<f64, BoxError> {
    match value {
        Value::Number(n) | Value::Currency(n) if n.is_finite() => Ok(*n),
        Value::Str(s) => s
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
            .ok_or_else(|| mismatch(value, "a number")),
        _ => Err(mismatch(value, "a number")),
    }
}

fn as_integer(value: &Value) -> Result<i64, BoxError> {
    let n = as_number(value)?;
    // ±2^63 bounds: anything inside fits an i64 exactly once it is integral.
    if n.fract() != 0.0 || n.abs() >= 9.223_372_036_854_776e18 {
        return Err(mismatch(value, "an integer"));
    }
    #[allow(clippy::cast_possible_truncation)]
    Ok(n as i64)
}

fn as_bool(value: &Value) -> Result<bool, BoxError> {
    match value {
        Value::Bool(b) => Ok(*b),
        Value::Number(n) if *n == 0.0 || *n == 1.0 => Ok(*n == 1.0),
        Value::Str(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "t" | "1" | "yes" | "y" => Ok(true),
            "false" | "f" | "0" | "no" | "n" => Ok(false),
            _ => Err(mismatch(value, "a boolean")),
        },
        _ => Err(mismatch(value, "a boolean")),
    }
}

fn as_text(value: &Value) -> Result<String, BoxError> {
    Ok(match value {
        Value::Str(s) => s.clone(),
        Value::Number(n) | Value::Currency(n) if n.is_finite() => {
            if n.fract() == 0.0 && n.abs() < 1e15 {
                format!("{n:.0}")
            } else {
                format!("{n}")
            }
        }
        Value::Bool(b) => b.to_string(),
        Value::Date(d) => format!("{:04}-{:02}-{:02}", d.year, d.month, d.day),
        Value::Time(t) => format!("{:02}:{:02}:{:02}", t.hour, t.minute, t.second),
        Value::DateTime(d, t) => format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            d.year, d.month, d.day, t.hour, t.minute, t.second
        ),
        _ => return Err(mismatch(value, "text")),
    })
}

/// A date as days since 1970-01-01. Accepts a date, the date part of a datetime, or an ISO
/// `YYYY-MM-DD` string.
fn as_date_days(value: &Value) -> Result<i64, BoxError> {
    match value {
        Value::Date(d) | Value::DateTime(d, _) => Ok(d.to_days()),
        Value::Str(s) => parse_iso_date(s).ok_or_else(|| mismatch(value, "a date (YYYY-MM-DD)")),
        _ => Err(mismatch(value, "a date")),
    }
}

/// `(days since 1970-01-01, seconds since midnight)`; a plain date is midnight.
fn as_datetime(value: &Value) -> Result<(i64, i64), BoxError> {
    match value {
        Value::DateTime(d, t) => Ok((d.to_days(), time_secs(t))),
        Value::Date(d) => Ok((d.to_days(), 0)),
        Value::Str(s) => parse_iso_date(s)
            .map(|d| (d, 0))
            .ok_or_else(|| mismatch(value, "a timestamp (YYYY-MM-DD)")),
        _ => Err(mismatch(value, "a timestamp")),
    }
}

fn as_time_secs(value: &Value) -> Result<i64, BoxError> {
    match value {
        Value::Time(t) | Value::DateTime(_, t) => Ok(time_secs(t)),
        _ => Err(mismatch(value, "a time")),
    }
}

fn time_secs(t: &Time) -> i64 {
    i64::from(t.hour) * 3600 + i64::from(t.minute) * 60 + i64::from(t.second)
}

/// Days since 1970-01-01 for an ISO `YYYY-MM-DD` string.
fn parse_iso_date(s: &str) -> Option<i64> {
    let mut it = s.trim().splitn(3, '-');
    let y: i32 = it.next()?.parse().ok()?;
    let m: u8 = it.next()?.parse().ok()?;
    let d: u8 = it.next()?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some(Date::new(y, m, d).to_days())
}

/// Encode a finite `f64` as PostgreSQL `numeric` (binary): `ndigits, weight, sign, dscale` then
/// base-10000 digits, built from the shortest decimal representation of the value so `0.1` binds as
/// exactly `0.1`.
fn encode_numeric(n: f64, out: &mut BytesMut) -> Result<(), BoxError> {
    // Rust's `Display` for f64 never uses exponent notation and round-trips exactly.
    let text = format!("{}", n.abs());
    let (int_part, frac_part) = text.split_once('.').unwrap_or((&text, ""));
    let int_part = int_part.trim_start_matches('0');
    let dscale = i16::try_from(frac_part.len()).map_err(|_| "numeric scale too large")?;

    // Left-pad the integer part and right-pad the fraction to whole base-10000 groups.
    let int_pad = (4 - int_part.len() % 4) % 4;
    let frac_pad = (4 - frac_part.len() % 4) % 4;
    let digits_str = format!(
        "{}{int_part}{frac_part}{}",
        "0".repeat(int_pad),
        "0".repeat(frac_pad)
    );
    let mut digits: Vec<i16> = digits_str
        .as_bytes()
        .chunks(4)
        .map(|c| {
            c.iter()
                .fold(0i16, |acc, &b| acc * 10 + i16::from(b - b'0'))
        })
        .collect();
    let mut weight =
        i16::try_from((int_part.len() + int_pad) / 4).map_err(|_| "numeric too large")? - 1;
    // Strip leading zero groups (each lowers the weight) and trailing zero groups.
    while digits.first() == Some(&0) {
        digits.remove(0);
        weight -= 1;
    }
    while digits.last() == Some(&0) {
        digits.pop();
    }
    if digits.is_empty() {
        weight = 0;
    }
    let sign: u16 = if n.is_sign_negative() && !digits.is_empty() {
        0x4000
    } else {
        0x0000
    };
    let ndigits = i16::try_from(digits.len()).map_err(|_| "numeric too long")?;
    for v in [ndigits, weight, sign as i16, dscale] {
        v.to_sql(&Type::INT2, out)?;
    }
    for d in digits {
        d.to_sql(&Type::INT2, out)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(value: Value, ty: &Type) -> Result<Vec<u8>, String> {
        let p = BoundParam {
            name: "p".into(),
            value,
        };
        let mut out = BytesMut::new();
        match PgParam(&p).to_sql(ty, &mut out) {
            Ok(IsNull::No) => Ok(out.to_vec()),
            Ok(IsNull::Yes) => Ok(b"NULL".to_vec()),
            Err(e) => Err(e.to_string()),
        }
    }

    fn i16s(v: &[i16]) -> Vec<u8> {
        v.iter().flat_map(|x| x.to_be_bytes()).collect()
    }

    #[test]
    fn strings_with_quotes_are_sent_as_raw_bytes() {
        let s = "O'Brien \"x\"; DROP TABLE t; --";
        assert_eq!(
            enc(Value::Str(s.into()), &Type::TEXT).unwrap(),
            s.as_bytes()
        );
        assert_eq!(
            enc(Value::Str(s.into()), &Type::VARCHAR).unwrap(),
            s.as_bytes()
        );
    }

    #[test]
    fn numbers_bind_to_integer_float_numeric_and_text() {
        assert_eq!(
            enc(Value::Number(1.0), &Type::INT4).unwrap(),
            1i32.to_be_bytes()
        );
        assert_eq!(
            enc(Value::Number(999_999.0), &Type::INT8).unwrap(),
            999_999i64.to_be_bytes()
        );
        assert_eq!(
            enc(Value::Number(2.5), &Type::FLOAT8).unwrap(),
            2.5f64.to_be_bytes()
        );
        assert_eq!(enc(Value::Number(42.0), &Type::TEXT).unwrap(), b"42");
        // A fractional or out-of-range value is refused for an integer, with the parameter's name.
        let err = enc(Value::Number(1.5), &Type::INT4).unwrap_err();
        assert!(err.contains("{?p}") && err.contains("integer"), "{err}");
        assert!(enc(Value::Number(70_000.0), &Type::INT2).is_err());
        // A numeric string is accepted for a number (Crystal substitutes text).
        assert_eq!(
            enc(Value::Str(" 7 ".into()), &Type::INT4).unwrap(),
            7i32.to_be_bytes()
        );
        assert!(enc(Value::Str("7; DROP".into()), &Type::INT4).is_err());
    }

    #[test]
    fn numeric_binary_encoding() {
        // 999999 → digits [99, 9999], weight 1, scale 0.
        assert_eq!(
            enc(Value::Number(999_999.0), &Type::NUMERIC).unwrap(),
            i16s(&[2, 1, 0, 0, 99, 9999])
        );
        // -12.5 → digits [12, 5000], weight 0, negative, scale 1.
        assert_eq!(
            enc(Value::Currency(-12.5), &Type::NUMERIC).unwrap(),
            i16s(&[2, 0, 0x4000, 1, 12, 5000])
        );
        // 0.0001 → digit [1], weight -1, scale 4.
        assert_eq!(
            enc(Value::Number(0.0001), &Type::NUMERIC).unwrap(),
            i16s(&[1, -1, 0, 4, 1])
        );
        // 0 → no digits.
        assert_eq!(
            enc(Value::Number(0.0), &Type::NUMERIC).unwrap(),
            i16s(&[0, 0, 0, 0])
        );
        // 10000 → digit [1], weight 1.
        assert_eq!(
            enc(Value::Number(10_000.0), &Type::NUMERIC).unwrap(),
            i16s(&[1, 1, 0, 0, 1])
        );
    }

    #[test]
    fn dates_bind_as_days_from_2000() {
        assert_eq!(
            enc(Value::Date(Date::new(2000, 1, 1)), &Type::DATE).unwrap(),
            0i32.to_be_bytes()
        );
        assert_eq!(
            enc(Value::Date(Date::new(2026, 7, 1)), &Type::DATE).unwrap(),
            9678i32.to_be_bytes()
        );
        assert_eq!(
            enc(Value::Str("2026-07-01".into()), &Type::DATE).unwrap(),
            9678i32.to_be_bytes()
        );
        assert!(enc(Value::Str("July 1".into()), &Type::DATE).is_err());
        // As a timestamp: midnight of that day, in microseconds.
        assert_eq!(
            enc(Value::Date(Date::new(2000, 1, 2)), &Type::TIMESTAMP).unwrap(),
            86_400_000_000i64.to_be_bytes()
        );
        assert_eq!(
            enc(Value::Date(Date::new(2026, 7, 1)), &Type::TEXT).unwrap(),
            b"2026-07-01"
        );
    }

    #[test]
    fn null_binds_for_any_type_and_unsupported_types_are_named() {
        assert_eq!(enc(Value::Null, &Type::INT4).unwrap(), b"NULL");
        assert_eq!(enc(Value::Null, &Type::TIMESTAMPTZ).unwrap(), b"NULL");
        let err = enc(Value::Date(Date::new(2026, 1, 1)), &Type::TIMESTAMPTZ).unwrap_err();
        assert!(err.contains("timestamptz") && err.contains("cast"), "{err}");
    }
}
