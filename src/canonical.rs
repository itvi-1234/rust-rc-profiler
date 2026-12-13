//! RFC 8785 canonical JSON, digests, and plain JSON text output.

use crate::yaml::Value;

/// Lowercase hex sha256 of raw bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest.iter() {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// RFC 8785 (JCS) bytes of a value:
/// - object keys sorted by their UTF-16 code units, no whitespace;
/// - strings escaped as JSON requires (only `"`, `\`, and U+0000..U+001F, with
///   `\b \f \n \r \t` short forms and lowercase `\u00xx` otherwise);
/// - `Int` written in decimal;
/// - `Float` written with the ECMAScript Number-to-String rules
///   ([`format_number`]): `1048576.0` → `1048576`, `0.5` → `0.5`, `1e21` → `1e+21`.
pub fn canonical_json(value: &Value) -> Vec<u8> {
    let mut out = String::new();
    write_canonical(&mut out, value);
    out.into_bytes()
}

fn write_canonical(out: &mut String, value: &Value) {
    match value {
        Value::Map(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
            out.push('{');
            for (index, (key, item)) in entries.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_string(out, key);
                out.push(':');
                write_canonical(out, item);
            }
            out.push('}');
        }
        Value::Seq(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(out, item);
            }
            out.push(']');
        }
        scalar => write_scalar(out, scalar),
    }
}

/// Writes a scalar; collections are handled by the callers.
fn write_scalar(out: &mut String, value: &Value) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Int(i) => out.push_str(&i.to_string()),
        Value::Float(f) => out.push_str(&format_number(*f)),
        Value::String(s) => write_string(out, s),
        Value::Seq(_) | Value::Map(_) => unreachable!("collections are written by the caller"),
    }
}

/// A JSON string literal with the escapes RFC 8785 and `JSON.stringify` use.
fn write_string(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// sha256 hex of [`canonical_json`].
pub fn canonical_sha256(value: &Value) -> String {
    sha256_hex(&canonical_json(value))
}

/// ECMAScript `Number.prototype.toString()` for a finite f64 (shortest
/// round-trip digits; exponent form below 1e-6 and from 1e21; `-0` → `0`).
pub fn format_number(value: f64) -> String {
    if value == 0.0 || !value.is_finite() {
        // Non-finite values never reach here (the loader rejects them); 0 and -0 print as 0.
        return "0".to_owned();
    }
    let sign = if value < 0.0 { "-" } else { "" };
    // `{:e}` gives the shortest digits that read back to the same f64,
    // for example "1.048576e6" or "5e-7".
    let scientific = format!("{:e}", value.abs());
    let (mantissa, exponent) = scientific
        .split_once('e')
        .expect("`{:e}` output always has an exponent");
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let exponent: i32 = exponent.parse().expect("`{:e}` exponent is an integer");
    let k = digits.len() as i32;
    // The decimal point sits after `n` digits.
    let n = exponent + 1;
    let body = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let e = n - 1;
        let e_sign = if e < 0 { "-" } else { "+" };
        let (first, rest) = digits.split_at(1);
        if rest.is_empty() {
            format!("{first}e{e_sign}{}", e.abs())
        } else {
            format!("{first}.{rest}e{e_sign}{}", e.abs())
        }
    };
    format!("{sign}{body}")
}

/// JSON text that keeps map order (not canonical). `pretty` gives 2-space
/// indentation in the `JSON.stringify(value, null, 2)` layout; otherwise the
/// text is compact. Floats use [`format_number`]. No trailing newline.
///
/// Non-ASCII characters are written as they are (not as `\u` escapes).
pub fn json_text(value: &Value, pretty: bool) -> String {
    let mut out = String::new();
    write_text(&mut out, value, pretty.then_some(0));
    out
}

/// `indent` is the current nesting level in pretty mode, `None` for compact text.
fn write_text(out: &mut String, value: &Value, indent: Option<usize>) {
    let newline = |out: &mut String, level: usize| {
        out.push('\n');
        out.push_str(&"  ".repeat(level));
    };
    match value {
        Value::Map(map) if !map.is_empty() => {
            out.push('{');
            for (index, (key, item)) in map.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                if let Some(level) = indent {
                    newline(out, level + 1);
                }
                write_string(out, key);
                out.push(':');
                if indent.is_some() {
                    out.push(' ');
                }
                write_text(out, item, indent.map(|level| level + 1));
            }
            if let Some(level) = indent {
                newline(out, level);
            }
            out.push('}');
        }
        Value::Seq(items) if !items.is_empty() => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                if let Some(level) = indent {
                    newline(out, level + 1);
                }
                write_text(out, item, indent.map(|level| level + 1));
            }
            if let Some(level) = indent {
                newline(out, level);
            }
            out.push(']');
        }
        Value::Map(_) => out.push_str("{}"),
        Value::Seq(_) => out.push_str("[]"),
        scalar => write_scalar(out, scalar),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::yaml::Map;

    fn map(entries: &[(&str, Value)]) -> Value {
        Value::Map(
            entries
                .iter()
                .map(|(k, v)| ((*k).to_owned(), v.clone()))
                .collect::<Map>(),
        )
    }

    #[test]
    fn numbers_use_ecmascript_text() {
        let cases: &[(f64, &str)] = &[
            (0.0, "0"),
            (-0.0, "0"),
            (1.0, "1"),
            (-1.5, "-1.5"),
            (1048576.0, "1048576"),
            (0.5, "0.5"),
            (123.456, "123.456"),
            (0.1 + 0.2, "0.30000000000000004"),
            (1e20, "100000000000000000000"),
            (1e21, "1e+21"),
            (1.5e21, "1.5e+21"),
            (0.000001, "0.000001"),
            (1e-7, "1e-7"),
            (-1.5e-7, "-1.5e-7"),
            (5e-324, "5e-324"),
            (1.7976931348623157e308, "1.7976931348623157e+308"),
            (9007199254740993.0, "9007199254740992"),
            (1.0 / 3.0, "0.3333333333333333"),
        ];
        for (value, text) in cases {
            assert_eq!(format_number(*value), *text, "{value:e}");
        }
    }

    #[test]
    fn keys_sort_by_utf16_code_units() {
        // The key set from RFC 8785 section 3.2.3.
        let keys = [
            "\u{20ac}",
            "\r",
            "\u{fb33}",
            "1",
            "\u{1f600}",
            "\u{80}",
            "\u{f6}",
        ];
        let value = map(&keys.iter().map(|k| (*k, Value::Null)).collect::<Vec<_>>());
        let text = String::from_utf8(canonical_json(&value)).unwrap();
        assert_eq!(
            text,
            "{\"\\r\":null,\"1\":null,\"\u{80}\":null,\"\u{f6}\":null,\"\u{20ac}\":null,\"\u{1f600}\":null,\"\u{fb33}\":null}"
        );
    }

    #[test]
    fn canonical_text_is_compact_and_escaped() {
        let value = map(&[
            (
                "b",
                Value::Seq(vec![
                    Value::Int(-3),
                    Value::Float(2.5e-8),
                    Value::Bool(true),
                ]),
            ),
            (
                "a",
                Value::String("q\"b\\\u{8}\u{c}\n\r\t\u{1}\u{1f}\u{7f}é".into()),
            ),
            ("c", map(&[])),
        ]);
        assert_eq!(
            String::from_utf8(canonical_json(&value)).unwrap(),
            "{\"a\":\"q\\\"b\\\\\\b\\f\\n\\r\\t\\u0001\\u001f\u{7f}é\",\"b\":[-3,2.5e-8,true],\"c\":{}}"
        );
        assert_eq!(canonical_sha256(&Value::Seq(vec![])), sha256_hex(b"[]"));
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn json_text_keeps_order() {
        let value = map(&[
            ("z", Value::Int(1)),
            (
                "a",
                Value::Seq(vec![
                    map(&[("k", Value::String("ü".into()))]),
                    Value::Seq(vec![]),
                    map(&[]),
                ]),
            ),
            ("f", Value::Float(1048576.0)),
            ("n", Value::Null),
        ]);
        assert_eq!(
            json_text(&value, false),
            "{\"z\":1,\"a\":[{\"k\":\"ü\"},[],{}],\"f\":1048576,\"n\":null}"
        );
        assert_eq!(
            json_text(&value, true),
            "{\n  \"z\": 1,\n  \"a\": [\n    {\n      \"k\": \"ü\"\n    },\n    [],\n    {}\n  ],\n  \"f\": 1048576,\n  \"n\": null\n}"
        );
        assert_eq!(json_text(&Value::String("x".into()), true), "\"x\"");
    }
}
