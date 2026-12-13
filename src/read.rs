//! Reading files with a size cap.

use std::path::Path;

use crate::error::{ProfilerError, Result, Stage};

/// The largest file the profiler reads: 64 MiB.
pub const MAX_INPUT_BYTES: u64 = 64 * 1024 * 1024;

/// Reads a whole file, refusing anything larger than [`MAX_INPUT_BYTES`].
///
/// `display` is the location used in errors (for example
/// `src/main.rs` or `runtimeconditions-x@0.1.0/runtimeconditions/runtimeconditions.bindings.yaml`).
/// Errors (all at `display`, with the given stage):
/// - "cannot be read: <io error>"
/// - "is larger than 64 MiB"
pub fn read_limited(path: &Path, display: &str, stage: Stage) -> Result<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path)
        .map_err(|e| ProfilerError::at(stage, display, format!("cannot be read: {e}")))?;
    let mut bytes = Vec::new();
    file.take(MAX_INPUT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| ProfilerError::at(stage, display, format!("cannot be read: {e}")))?;
    if bytes.len() as u64 > MAX_INPUT_BYTES {
        return Err(ProfilerError::at(stage, display, "is larger than 64 MiB"));
    }
    Ok(bytes)
}

/// Reads a whole UTF-8 text file with the same cap.
///
/// Extra errors: "is not valid UTF-8", and "starts with a byte order mark".
pub fn read_utf8(path: &Path, display: &str, stage: Stage) -> Result<String> {
    let bytes = read_limited(path, display, stage)?;
    utf8(bytes, display, stage)
}

/// Turns bytes into text with the same rules as [`read_utf8`].
pub fn utf8(bytes: Vec<u8>, display: &str, stage: Stage) -> Result<String> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Err(ProfilerError::at(
            stage,
            display,
            "starts with a byte order mark",
        ));
    }
    String::from_utf8(bytes).map_err(|_| ProfilerError::at(stage, display, "is not valid UTF-8"))
}

/// The deepest nesting of `()`, `[]` and `{}` that [`check_nesting`] accepts.
pub const MAX_NESTING: usize = 128;

/// The longest run of operators and prefix keywords (such as `!!!!x`,
/// `&mut &mut x` or `return return x`), and the deepest `<...>` nesting in
/// one statement, that [`check_nesting`] accepts.
pub const MAX_OPERATOR_RUN: usize = 256;

/// Checks that Rust source is not nested so deeply that parsing or reading it
/// could run out of stack. Run it before `syn::parse_file`. Source that does
/// not split into tokens passes, so the parser reports the syntax error.
///
/// Error (at `<display>:<line>:<col>`, with the given stage):
/// - "is nested too deeply to be read (more than 128 levels)"
pub fn check_nesting(text: &str, display: &str, stage: Stage) -> Result<()> {
    use proc_macro2::{Delimiter, Spacing, TokenTree};

    const PREFIX_KEYWORDS: &[&str] = &[
        "async", "box", "break", "const", "dyn", "impl", "let", "move", "mut", "ref", "return",
        "static", "unsafe", "yield",
    ];
    let Ok(tokens) = text.parse::<proc_macro2::TokenStream>() else {
        return Ok(());
    };
    let too_deep = |span: proc_macro2::Span| {
        let start = span.start();
        ProfilerError::at(
            stage,
            format!("{display}:{}:{}", start.line, start.column + 1),
            format!("is nested too deeply to be read (more than {MAX_NESTING} levels)"),
        )
    };
    // One entry per open group: its tokens, the current run of operators,
    // and the current `<` depth. The walk uses its own stack, never recursion.
    struct Level {
        tokens: proc_macro2::token_stream::IntoIter,
        run: usize,
        angles: usize,
        previous_joint_lt: bool,
    }
    let level = |tokens: proc_macro2::TokenStream| Level {
        tokens: tokens.into_iter(),
        run: 0,
        angles: 0,
        previous_joint_lt: false,
    };
    let mut stack = vec![level(tokens)];
    while let Some(top) = stack.last_mut() {
        let Some(token) = top.tokens.next() else {
            stack.pop();
            continue;
        };
        let joint_lt = top.previous_joint_lt;
        top.previous_joint_lt = false;
        match token {
            TokenTree::Group(group) => {
                top.run = 0;
                if group.delimiter() == Delimiter::Brace {
                    top.angles = 0;
                }
                if stack.len() > MAX_NESTING {
                    return Err(too_deep(group.span()));
                }
                stack.push(level(group.stream()));
            }
            TokenTree::Punct(punct) => {
                match punct.as_char() {
                    ';' => {
                        top.run = 0;
                        top.angles = 0;
                        continue;
                    }
                    ',' => {
                        top.run = 0;
                        continue;
                    }
                    // `<<` and `<=` are operators, not generic arguments.
                    '<' if joint_lt => top.angles = top.angles.saturating_sub(1),
                    '=' if joint_lt => top.angles = top.angles.saturating_sub(1),
                    '<' => {
                        top.angles += 1;
                        top.previous_joint_lt = punct.spacing() == Spacing::Joint;
                    }
                    '>' => top.angles = top.angles.saturating_sub(1),
                    _ => {}
                }
                top.run += 1;
                if top.run > MAX_OPERATOR_RUN || top.angles > MAX_OPERATOR_RUN {
                    return Err(too_deep(punct.span()));
                }
            }
            TokenTree::Ident(ident) => {
                if PREFIX_KEYWORDS.contains(&ident.to_string().as_str()) {
                    top.run += 1;
                    if top.run > MAX_OPERATOR_RUN {
                        return Err(too_deep(ident.span()));
                    }
                } else {
                    top.run = 0;
                }
            }
            TokenTree::Literal(_) => top.run = 0,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nested(open: &str, inner: &str, close: &str, depth: usize) -> String {
        format!(
            "fn z() -> u8 {{ {}{inner}{} }}\n",
            open.repeat(depth),
            close.repeat(depth)
        )
    }

    fn message(text: &str) -> Option<String> {
        check_nesting(text, "src/lib.rs", Stage::Extract)
            .err()
            .map(|e| format!("{}: {}", e.location.unwrap_or_default(), e.message))
    }

    #[test]
    fn ordinary_nesting_passes() {
        assert_eq!(message(&nested("(", "1", ")", 100)), None);
        assert_eq!(message(&nested("-", "1", "", 200)), None);
        assert_eq!(
            message("const A: u64 = 1 << 0; fn f(a: u8, b: u8) -> bool { a < b && a <= b }"),
            None
        );
        let flags: String = (0..300).map(|i| format!("A{i} = 1 << {i}, ")).collect();
        assert_eq!(message(&format!("enum E {{ {flags} }}")), None);
        let types = format!("type T = {}u8{};", "Vec<".repeat(100), ">".repeat(100));
        assert_eq!(message(&types), None);
        // Tokens that do not split are left to the parser.
        assert_eq!(message("fn f() { \"open"), None);
    }

    #[test]
    fn deep_nesting_is_an_error() {
        for depth in [1000, 50_000] {
            assert_eq!(
                message(&nested("(", "1", ")", depth)).unwrap(),
                "src/lib.rs:1:143: is nested too deeply to be read (more than 128 levels)"
            );
        }
        for (open, close) in [
            ("-", ""),
            ("!", ""),
            ("&mut ", ""),
            ("return ", ""),
            ("Vec<", ">"),
        ] {
            let text = nested(open, "1", close, 1000);
            assert!(message(&text).is_some(), "{open}");
        }
    }
}
