//! Deterministic YAML output and atomic file writes.

use std::io::Write;
use std::path::Path;

use crate::error::{ProfilerError, Result, Stage};
use crate::yaml::{Map, Value};

/// Writes a value as block YAML:
/// - 2-space indentation; sequence items as `- ` indented 2 under their key;
///   a map inside a sequence starts on the dash line (`  - kind: api`);
/// - no `---`, no line wrapping, LF line ends, one trailing newline;
/// - `Null` → `null`, `Bool` → `true`/`false`, `Int` decimal, `Float` with `{:?}`
///   (always has `.` or `e`); empty Seq → `[]`, empty Map → `{}`;
/// - strings plain unless [`needs_quotes`]; then single-quoted (`'` doubled), or
///   double-quoted with escapes when the string has a line break, tab or other
///   control character. Keys follow the same rules.
pub fn to_yaml(value: &Value) -> String {
    let mut out = String::new();
    match value {
        Value::Map(map) if !map.is_empty() => write_map(map, 0, false, &mut out),
        Value::Seq(items) if !items.is_empty() => write_seq(items, 0, false, &mut out),
        other => {
            out.push_str(&scalar(other));
            out.push('\n');
        }
    }
    out
}

/// Writes the entries of a non-empty map. When `inline` is true the first key
/// goes on the current line (right after a `- `).
fn write_map(map: &Map, indent: usize, inline: bool, out: &mut String) {
    let mut first = inline;
    for (key, value) in map.iter() {
        if !first {
            pad(indent, out);
        }
        first = false;
        out.push_str(&string(key));
        out.push(':');
        match value {
            Value::Map(child) if !child.is_empty() => {
                out.push('\n');
                write_map(child, indent + 2, false, out);
            }
            Value::Seq(items) if !items.is_empty() => {
                out.push('\n');
                write_seq(items, indent + 2, false, out);
            }
            other => {
                out.push(' ');
                out.push_str(&scalar(other));
                out.push('\n');
            }
        }
    }
}

/// Writes the items of a non-empty sequence, each starting with `- `.
fn write_seq(items: &[Value], indent: usize, inline: bool, out: &mut String) {
    let mut first = inline;
    for item in items {
        if !first {
            pad(indent, out);
        }
        first = false;
        out.push_str("- ");
        match item {
            Value::Map(child) if !child.is_empty() => write_map(child, indent + 2, true, out),
            Value::Seq(inner) if !inner.is_empty() => write_seq(inner, indent + 2, true, out),
            other => {
                out.push_str(&scalar(other));
                out.push('\n');
            }
        }
    }
}

fn pad(indent: usize, out: &mut String) {
    out.extend(std::iter::repeat_n(' ', indent));
}

/// A scalar, or an empty collection, on one line.
fn scalar(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => float(*f),
        Value::String(s) => string(s),
        Value::Seq(_) => "[]".to_owned(),
        Value::Map(_) => "{}".to_owned(),
    }
}

fn float(f: f64) -> String {
    if f.is_nan() {
        ".nan".to_owned()
    } else if f.is_infinite() {
        if f > 0.0 { ".inf" } else { "-.inf" }.to_owned()
    } else {
        format!("{f:?}")
    }
}

/// A string as a plain, single-quoted or double-quoted scalar.
fn string(text: &str) -> String {
    if !needs_quotes(text) {
        text.to_owned()
    } else if text.chars().any(needs_escape) {
        double_quoted(text)
    } else {
        format!("'{}'", text.replace('\'', "''"))
    }
}

/// Characters a single-quoted scalar cannot hold as written: line breaks
/// (YAML 1.1 ones included), tabs, other control characters, and characters
/// YAML does not allow in a document.
fn needs_escape(c: char) -> bool {
    matches!(
        c,
        '\u{0}'..='\u{1f}'
            | '\u{7f}'..='\u{9f}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{feff}'
            | '\u{fffe}'
            | '\u{ffff}'
    )
}

fn double_quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\0' => out.push_str("\\0"),
            '\u{7}' => out.push_str("\\a"),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{b}' => out.push_str("\\v"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            '\u{1b}' => out.push_str("\\e"),
            '\u{85}' => out.push_str("\\N"),
            '\u{2028}' => out.push_str("\\L"),
            '\u{2029}' => out.push_str("\\P"),
            c if needs_escape(c) => {
                let code = c as u32;
                if code <= 0xff {
                    out.push_str(&format!("\\x{code:02X}"));
                } else {
                    out.push_str(&format!("\\u{code:04X}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// True when a string cannot be written as a plain scalar:
/// empty; resolves to a non-string under YAML 1.2 core (the rules of
/// [`crate::yaml::resolve_plain`]) or to a YAML 1.1 bool/null (`y`, `n`, `yes`,
/// `no`, `on`, `off` in any case); looks like a YAML 1.1 number (`0o`/`0x`/`0b`,
/// leading-zero octal, `_` in digits, sexagesimal `1:20`); is `<<` or `=`;
/// starts with an indicator (`- ? : , [ ] { } # & * ! | > ' " % @` or a
/// backtick) or with whitespace; ends with whitespace or `:`; contains `: ` or
/// ` #`; contains a control character, a line break or a no-break space.
///
/// The check errs on the side of quoting: a quoted string always reads back
/// as the same string, in YAML 1.1 and 1.2 readers alike.
pub fn needs_quotes(text: &str) -> bool {
    let Some(first) = text.chars().next() else {
        return true;
    };
    if is_special_word(text) || looks_numeric(text) {
        return true;
    }
    if matches!(
        first,
        '-' | '?'
            | ':'
            | ','
            | '['
            | ']'
            | '{'
            | '}'
            | '#'
            | '&'
            | '*'
            | '!'
            | '|'
            | '>'
            | '\''
            | '"'
            | '%'
            | '@'
            | '`'
    ) || first.is_whitespace()
    {
        return true;
    }
    let last = text.chars().next_back().unwrap_or(first);
    if last.is_whitespace() || last == ':' {
        return true;
    }
    if text.contains(": ") || text.contains(" #") || text.contains(":\t") || text.contains("\t#") {
        return true;
    }
    text.chars().any(|c| needs_escape(c) || c == '\u{a0}')
}

/// Words some YAML reader takes as null or a boolean, plus the YAML 1.1 merge
/// key and value indicator.
fn is_special_word(text: &str) -> bool {
    const WORDS: &[&str] = &[
        "null", "~", "true", "false", "y", "n", "yes", "no", "on", "off",
    ];
    text == "<<" || text == "=" || WORDS.iter().any(|w| text.eq_ignore_ascii_case(w))
}

/// True when YAML 1.2 core or YAML 1.1 would read the text as a number.
fn looks_numeric(text: &str) -> bool {
    let unsigned = text
        .strip_prefix('+')
        .or_else(|| text.strip_prefix('-'))
        .unwrap_or(text);
    if unsigned.is_empty() {
        return false;
    }
    let lower = unsigned.to_ascii_lowercase();
    if lower == ".inf" || lower == ".nan" {
        return true;
    }
    let all = |s: &str, ok: fn(char) -> bool| !s.is_empty() && s.chars().all(ok);
    if let Some(rest) = lower.strip_prefix("0x") {
        return all(rest, |c| c.is_ascii_hexdigit() || c == '_');
    }
    if let Some(rest) = lower.strip_prefix("0o") {
        return all(rest, |c| c.is_ascii_digit() || c == '_');
    }
    if let Some(rest) = lower.strip_prefix("0b") {
        return all(rest, |c| c.is_ascii_digit() || c == '_');
    }
    let first_digit = unsigned.starts_with(|c: char| c.is_ascii_digit());
    // Decimal and leading-zero octal integers, with optional underscores.
    if first_digit && all(unsigned, |c| c.is_ascii_digit() || c == '_') {
        return true;
    }
    if first_digit && unsigned.contains(':') && is_sexagesimal(unsigned) {
        return true;
    }
    is_float(unsigned)
}

/// `[0-9][0-9_]*(:[0-5]?[0-9])+(\.[0-9_]*)?`
fn is_sexagesimal(text: &str) -> bool {
    let (body, fraction) = match text.split_once('.') {
        Some((body, fraction)) => (body, Some(fraction)),
        None => (text, None),
    };
    if let Some(fraction) = fraction
        && !fraction.chars().all(|c| c.is_ascii_digit() || c == '_')
    {
        return false;
    }
    let mut parts = body.split(':');
    let head = parts.next().unwrap_or("");
    if !head.starts_with(|c: char| c.is_ascii_digit())
        || !head.chars().all(|c| c.is_ascii_digit() || c == '_')
    {
        return false;
    }
    let mut count = 0;
    for part in parts {
        count += 1;
        let ok = match part.as_bytes() {
            [d] => d.is_ascii_digit(),
            [a, b] => (b'0'..=b'5').contains(a) && b.is_ascii_digit(),
            _ => false,
        };
        if !ok {
            return false;
        }
    }
    count > 0
}

/// An unsigned float in YAML 1.2 core or YAML 1.1 form:
/// `(\.[0-9_]+|[0-9][0-9_]*(\.[0-9_]*)?)([eE][-+]?[0-9]+)?`, where the form
/// without a dot needs an exponent (plain digits are integers).
fn is_float(text: &str) -> bool {
    let (mantissa, exponent) = match text.find(['e', 'E']) {
        Some(at) => (&text[..at], Some(&text[at + 1..])),
        None => (text, None),
    };
    if let Some(exponent) = exponent {
        let digits = exponent
            .strip_prefix('+')
            .or_else(|| exponent.strip_prefix('-'))
            .unwrap_or(exponent);
        if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
    }
    let digit_or_underscore = |c: char| c.is_ascii_digit() || c == '_';
    match mantissa.split_once('.') {
        Some((whole, fraction)) => {
            let whole_ok = whole.is_empty()
                || (whole.starts_with(|c: char| c.is_ascii_digit())
                    && whole.chars().all(digit_or_underscore));
            let fraction_ok = fraction.chars().all(digit_or_underscore);
            let has_digit = whole.chars().any(|c| c.is_ascii_digit())
                || fraction.chars().any(|c| c.is_ascii_digit());
            whole_ok && fraction_ok && has_digit
        }
        None => {
            exponent.is_some()
                && mantissa.starts_with(|c: char| c.is_ascii_digit())
                && mantissa.chars().all(digit_or_underscore)
        }
    }
}

/// Writes `contents` to `path` atomically: a temp file `.<file name>.<pid>.tmp`
/// in the same directory, write, fsync, rename. On any failure the temp file is
/// removed and an existing `path` is untouched. Stage `output`, location = path
/// as given: "cannot be written: <io error>".
pub fn write_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    let display = path.display().to_string();
    let fail = |message: String| ProfilerError::at(Stage::Output, display.clone(), message);
    let Some(file_name) = path.file_name() else {
        return Err(fail(
            "cannot be written: the path does not name a file".to_owned(),
        ));
    };
    if path.is_dir() {
        return Err(fail("cannot be written: it is a directory".to_owned()));
    }
    let dir = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => Path::new(".").to_path_buf(),
    };
    let mut temp_name = std::ffi::OsString::from(".");
    temp_name.push(file_name);
    temp_name.push(format!(".{}.tmp", std::process::id()));
    let temp = dir.join(temp_name);

    let mut created = false;
    let result = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temp)?;
        created = true;
        file.write_all(contents)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)
    })();
    match result {
        Ok(()) => {
            // Make the rename durable where the platform allows syncing a directory.
            if let Ok(handle) = std::fs::File::open(&dir) {
                let _ = handle.sync_all();
            }
            Ok(())
        }
        Err(error) => {
            if created {
                let _ = std::fs::remove_file(&temp);
            }
            Err(fail(format!("cannot be written: {error}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(text: &str) -> Value {
        Value::String(text.to_owned())
    }

    fn map(entries: Vec<(&str, Value)>) -> Value {
        Value::Map(
            entries
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v))
                .collect(),
        )
    }

    #[test]
    fn writes_a_profile_in_block_style() {
        let doc = map(vec![
            ("apiVersion", s("runtimeconditions.io/v1alpha1")),
            ("kind", s("RuntimeConditionsProfile")),
            ("metadata", map(vec![("name", s("demo-app"))])),
            (
                "workload",
                map(vec![
                    ("uri", s("https://example.com/demo-app")),
                    ("version", s("1.0.0")),
                ]),
            ),
            (
                "extensions",
                Value::Seq(vec![
                    s("https://runtimeconditions.io/conformance/additive-field:1.0.0"),
                    s("https://runtimeconditions.io/conformance/owned-kind-interface:1.0.0"),
                ]),
            ),
            (
                "conditions",
                Value::Seq(vec![map(vec![
                    ("kind", s("service")),
                    (
                        "interface",
                        map(vec![
                            ("type", s("http")),
                            (
                                "routes",
                                Value::Seq(vec![map(vec![
                                    ("method", s("GET")),
                                    ("path", s("/items/{id}")),
                                    (
                                        "response",
                                        map(vec![("done", s("boolean")), ("id", s("integer"))]),
                                    ),
                                ])]),
                            ),
                            (
                                "spec",
                                map(vec![
                                    ("format", s("openapi")),
                                    ("uri", s("catalog://api/default/demo-api")),
                                    ("version", s("1.0.0")),
                                ]),
                            ),
                        ]),
                    ),
                    (
                        "settings",
                        map(vec![(
                            "alternatives",
                            Value::Seq(vec![map(vec![(
                                "env",
                                Value::Seq(vec![
                                    map(vec![
                                        ("name", s("DEMO_HOST")),
                                        ("property", s("hostname")),
                                    ]),
                                    map(vec![
                                        ("name", s("DEMO_PORT")),
                                        ("property", s("port")),
                                        ("required", Value::Bool(true)),
                                    ]),
                                ]),
                            )])]),
                        )]),
                    ),
                ])]),
            ),
        ]);
        let expected = "\
apiVersion: runtimeconditions.io/v1alpha1
kind: RuntimeConditionsProfile
metadata:
  name: demo-app
workload:
  uri: https://example.com/demo-app
  version: 1.0.0
extensions:
  - https://runtimeconditions.io/conformance/additive-field:1.0.0
  - https://runtimeconditions.io/conformance/owned-kind-interface:1.0.0
conditions:
  - kind: service
    interface:
      type: http
      routes:
        - method: GET
          path: /items/{id}
          response:
            done: boolean
            id: integer
      spec:
        format: openapi
        uri: catalog://api/default/demo-api
        version: 1.0.0
    settings:
      alternatives:
        - env:
            - name: DEMO_HOST
              property: hostname
            - name: DEMO_PORT
              property: port
              required: true
";
        assert_eq!(to_yaml(&doc), expected);
    }

    #[test]
    fn writes_scalars_and_empty_collections() {
        let doc = map(vec![
            ("null", Value::Null),
            ("yes", Value::Bool(false)),
            ("int", Value::Int(-42)),
            ("float", Value::Float(1048576.0)),
            ("small", Value::Float(0.5)),
            ("big", Value::Float(1e21)),
            ("tiny", Value::Float(1e-7)),
            ("seq", Value::Seq(vec![])),
            ("map", Value::Map(Map::new())),
        ]);
        assert_eq!(
            to_yaml(&doc),
            "'null': null\n'yes': false\nint: -42\nfloat: 1048576.0\nsmall: 0.5\nbig: 1e21\ntiny: 1e-7\nseq: []\nmap: {}\n"
        );
    }

    #[test]
    fn writes_nested_sequences_on_the_dash_line() {
        let doc = map(vec![(
            "matrix",
            Value::Seq(vec![
                Value::Seq(vec![Value::Int(1), Value::Int(2)]),
                Value::Seq(vec![]),
                map(vec![("a", Value::Seq(vec![s("x")]))]),
                map(vec![
                    ("b", map(vec![("c", Value::Null)])),
                    ("d", Value::Int(4)),
                ]),
            ]),
        )]);
        assert_eq!(
            to_yaml(&doc),
            "matrix:\n  - - 1\n    - 2\n  - []\n  - a:\n      - x\n  - b:\n      c: null\n    d: 4\n"
        );
    }

    #[test]
    fn writes_root_scalars_and_sequences() {
        assert_eq!(to_yaml(&s("x")), "x\n");
        assert_eq!(to_yaml(&Value::Map(Map::new())), "{}\n");
        assert_eq!(
            to_yaml(&Value::Seq(vec![s("a"), Value::Int(1)])),
            "- a\n- 1\n"
        );
    }

    #[test]
    fn plain_strings_stay_plain() {
        for text in [
            "api",
            "1.0.0",
            "/items/{id}",
            "catalog://api/default/demo-api",
            "https://example.com/x?y=1#frag",
            "key_value",
            "a:b",
            "a#b",
            "DEMO_API_URL",
            "v1alpha1",
            "1.2.3-rc.1",
            "^1.2.0",
            "café",
            "e5",
            "0x",
            "1e",
            "1_a",
            "12:60",
            "nullable",
            "Yesterday",
            "it's",
        ] {
            assert!(!needs_quotes(text), "{text:?} should be plain");
        }
    }

    #[test]
    fn strings_that_read_as_other_types_are_quoted() {
        for text in [
            "", "null", "Null", "NULL", "~", "true", "True", "FALSE", "y", "Y", "n", "yes", "No",
            "on", "OFF", "123", "-1", "+7", "0o17", "0x1F", "0b101", "0755", "1_000", "1:20",
            "1:20:30", "1:20.5", "1.5", "-.5", ".5", "1.", "1e5", "1E+5", "2.5e-3", ".inf",
            "-.Inf", ".NaN", "1_0.5", "<<", "=",
        ] {
            assert!(needs_quotes(text), "{text:?} should be quoted");
        }
    }

    #[test]
    fn strings_with_indicators_or_spaces_are_quoted() {
        for text in [
            "-x",
            "- x",
            "?x",
            ":x",
            ",x",
            "[x",
            "]x",
            "{x",
            "}x",
            "#x",
            "&x",
            "*x",
            "!x",
            "|x",
            ">x",
            "'x",
            "\"x",
            "%x",
            "@x",
            "`x",
            " x",
            "x ",
            "x:",
            "a: b",
            "a #b",
            "\tx",
            "a\nb",
            "a\tb",
            "a\u{7}b",
            "a\u{85}b",
            "a\u{2028}b",
            "\u{feff}x",
            "a\u{a0}",
        ] {
            assert!(needs_quotes(text), "{text:?} should be quoted");
        }
    }

    #[test]
    fn quoting_styles() {
        assert_eq!(string("it's"), "it's");
        assert_eq!(string("'it's'"), "'''it''s'''");
        assert_eq!(string("a: b"), "'a: b'");
        assert_eq!(string("1.5"), "'1.5'");
        assert_eq!(string(""), "''");
        assert_eq!(string("a\nb"), "\"a\\nb\"");
        assert_eq!(
            string("tab\there \"q\" \\"),
            "\"tab\\there \\\"q\\\" \\\\\""
        );
        assert_eq!(
            string("\u{1}\u{7f}\u{2029}\u{feff}"),
            "\"\\x01\\x7F\\P\\uFEFF\""
        );
        assert_eq!(string("a\u{a0}"), "'a\u{a0}'");
    }

    #[test]
    fn keys_follow_the_same_rules() {
        let doc = map(vec![
            ("a: b", Value::Int(1)),
            ("on", Value::Int(2)),
            ("x\ny", Value::Int(3)),
        ]);
        assert_eq!(to_yaml(&doc), "'a: b': 1\n'on': 2\n\"x\\ny\": 3\n");
    }

    #[test]
    fn output_is_deterministic() {
        let doc = map(vec![("b", s("1")), ("a", Value::Seq(vec![s("x"), s("y")]))]);
        assert_eq!(to_yaml(&doc), to_yaml(&doc.clone()));
        assert_eq!(to_yaml(&doc), "b: '1'\na:\n  - x\n  - 'y'\n");
    }

    #[test]
    fn every_string_reads_back_unchanged() {
        let texts = [
            "",
            "plain",
            "1.0.0",
            "1",
            "-1",
            "0o7",
            "0x1f",
            "1e5",
            "1.",
            ".5",
            "null",
            "~",
            "yes",
            "on",
            "true",
            "False",
            "1:20",
            "1_000",
            "a: b",
            "a #b",
            "x:",
            " lead",
            "trail ",
            "-",
            "- x",
            "?",
            ":",
            "[a]",
            "{a}",
            "#c",
            "&a",
            "*a",
            "!t",
            "|",
            ">",
            "'q'",
            "\"q\"",
            "%d",
            "@a",
            "`a",
            "it's",
            "a\nb",
            "a\tb",
            "\u{1}",
            "\u{7f}",
            "\u{85}",
            "\u{2028}",
            "\u{feff}",
            "a\u{a0}",
            "café",
            "日本",
            "\\",
            "a\\nb",
            "/items/{id}",
            "<<",
            "=",
            "line\r\nbreak",
            "---",
            "...",
            "a,b",
            "a]b",
        ];
        let doc = Value::Map(
            texts
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    (
                        format!("{t}{i}"),
                        Value::Seq(vec![s(t), map(vec![(t, s(t))])]),
                    )
                })
                .collect(),
        );
        let written = to_yaml(&doc);
        let read = crate::yaml::parse(
            &written,
            "test",
            Stage::Internal,
            &crate::yaml::Limits::NO_ALIASES,
        )
        .unwrap_or_else(|e| panic!("{e}\n{written}"));
        assert_eq!(read, doc, "{written}");
    }

    #[test]
    fn numbers_read_back_with_their_type() {
        let doc = map(vec![
            ("i", Value::Int(i64::MIN)),
            ("j", Value::Int(i64::MAX)),
            ("f", Value::Float(1048576.0)),
            ("g", Value::Float(-0.000001)),
            ("h", Value::Float(1.5e300)),
            ("b", Value::Bool(true)),
            ("n", Value::Null),
            ("e", Value::Seq(vec![])),
            ("m", Value::Map(Map::new())),
        ]);
        let written = to_yaml(&doc);
        let read = crate::yaml::parse(
            &written,
            "test",
            Stage::Internal,
            &crate::yaml::Limits::NO_ALIASES,
        )
        .unwrap();
        assert_eq!(read, doc, "{written}");
    }

    #[test]
    fn write_atomic_replaces_the_file_and_leaves_no_temp() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("profile.yaml");
        std::fs::write(&target, "old").unwrap();
        write_atomic(&target, b"new\n").unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new\n");
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("profile.yaml")]);
    }

    #[test]
    fn write_atomic_fails_without_touching_anything() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("no-such-dir").join("profile.yaml");
        let error = write_atomic(&missing, b"x").unwrap_err();
        assert_eq!(error.stage, Stage::Output);
        assert_eq!(
            error.location.as_deref(),
            Some(missing.display().to_string().as_str())
        );
        assert!(
            error.message.starts_with("cannot be written: "),
            "{}",
            error.message
        );

        let error = write_atomic(dir.path(), b"x").unwrap_err();
        assert!(error.message.starts_with("cannot be written: "));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
