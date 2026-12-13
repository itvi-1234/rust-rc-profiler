//! The error type every stage returns, and the command name used in messages.

use std::fmt;

/// The command name used when `RC_COMMAND_PREFIX` is not set.
pub const DEFAULT_COMMAND_NAME: &str = "rc-profiler-rust";

/// Which part of the profiler failed. It is printed after `error:`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Stage {
    /// Bad command-line arguments. Exit code 2.
    Usage,
    /// `cargo metadata` could not be run or failed.
    Cargo,
    /// A binding crate is missing, changed, inconsistent, or incomplete.
    Bindings,
    /// A bundled schema does not match its pin or cannot be compiled.
    Schema,
    /// The project source cannot be read statically.
    Extract,
    /// The extracted profile breaks the core schema, vocabulary, or an extension schema.
    Validate,
    /// The profile cannot be written.
    Output,
    /// A bug in the profiler.
    Internal,
}

impl Stage {
    /// The lowercase name printed in messages and in the JSON error object.
    pub const fn as_str(self) -> &'static str {
        match self {
            Stage::Usage => "usage",
            Stage::Cargo => "cargo",
            Stage::Bindings => "bindings",
            Stage::Schema => "schema",
            Stage::Extract => "extract",
            Stage::Validate => "validate",
            Stage::Output => "output",
            Stage::Internal => "internal",
        }
    }
}

impl fmt::Display for Stage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A failure with the stage it belongs to and, when known, where it happened.
///
/// `location` is a source position `path:line:col` (path relative to
/// `--project`, `/` separators, 1-based line and column), a binding crate
/// `name@version`, or a binding resource `name@version/<relative file>[:line:col]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfilerError {
    pub stage: Stage,
    pub message: String,
    pub location: Option<String>,
}

/// The result type used across the crate.
pub type Result<T> = std::result::Result<T, ProfilerError>;

impl ProfilerError {
    /// An error without a location.
    pub fn new(stage: Stage, message: impl Into<String>) -> Self {
        ProfilerError {
            stage,
            message: message.into(),
            location: None,
        }
    }

    /// An error at a location.
    pub fn at(stage: Stage, location: impl Into<String>, message: impl Into<String>) -> Self {
        ProfilerError {
            stage,
            message: message.into(),
            location: Some(location.into()),
        }
    }

    /// A usage error (exit code 2).
    pub fn usage(message: impl Into<String>) -> Self {
        ProfilerError::new(Stage::Usage, message)
    }

    /// Sets the location when the error has none yet. An existing location is kept.
    pub fn or_location(mut self, location: impl Into<String>) -> Self {
        if self.location.is_none() {
            self.location = Some(location.into());
        }
        self
    }

    /// The text form, without a trailing newline:
    /// `<prefix>: error: <stage>: [<location>: ]<message>`.
    pub fn text(&self, prefix: &str) -> String {
        match &self.location {
            Some(location) => {
                format!(
                    "{prefix}: error: {}: {location}: {}",
                    self.stage, self.message
                )
            }
            None => format!("{prefix}: error: {}: {}", self.stage, self.message),
        }
    }

    /// The JSON form on one line, without a trailing newline:
    /// `{"error":{"stage":"..","message":"..","location":".."}}`.
    /// `location` is left out when there is none.
    pub fn json(&self) -> String {
        let quote = |s: &str| serde_json::Value::String(s.to_owned()).to_string();
        let mut out = format!(
            "{{\"error\":{{\"stage\":{},\"message\":{}",
            quote(self.stage.as_str()),
            quote(&self.message)
        );
        if let Some(location) = &self.location {
            out.push_str(&format!(",\"location\":{}", quote(location)));
        }
        out.push_str("}}");
        out
    }

    /// The process exit code for this error: 2 for usage errors, 1 otherwise.
    pub fn exit_code(&self) -> i32 {
        if self.stage == Stage::Usage { 2 } else { 1 }
    }
}

impl fmt::Display for ProfilerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.location {
            Some(location) => write!(f, "{}: {location}: {}", self.stage, self.message),
            None => write!(f, "{}: {}", self.stage, self.message),
        }
    }
}

impl std::error::Error for ProfilerError {}

/// The name that starts usage text and messages: `RC_COMMAND_PREFIX` when it
/// is set and not empty, otherwise `rc-profiler-rust`.
pub fn command_name() -> String {
    match std::env::var("RC_COMMAND_PREFIX") {
        Ok(prefix) if !prefix.is_empty() => prefix,
        _ => DEFAULT_COMMAND_NAME.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stages_print_lowercase() {
        let all = [
            (Stage::Usage, "usage"),
            (Stage::Cargo, "cargo"),
            (Stage::Bindings, "bindings"),
            (Stage::Schema, "schema"),
            (Stage::Extract, "extract"),
            (Stage::Validate, "validate"),
            (Stage::Output, "output"),
            (Stage::Internal, "internal"),
        ];
        for (stage, name) in all {
            assert_eq!(stage.to_string(), name);
        }
    }

    #[test]
    fn text_and_json_forms() {
        let plain = ProfilerError::new(Stage::Cargo, "cargo was not found");
        assert_eq!(plain.text("p"), "p: error: cargo: cargo was not found");
        assert_eq!(
            plain.json(),
            r#"{"error":{"stage":"cargo","message":"cargo was not found"}}"#
        );
        assert_eq!(plain.exit_code(), 1);

        let located = ProfilerError::at(Stage::Bindings, "x@0.1.0", "line\nbreak \u{1}");
        assert_eq!(
            located.text("p"),
            "p: error: bindings: x@0.1.0: line\nbreak \u{1}"
        );
        assert_eq!(
            located.json(),
            r#"{"error":{"stage":"bindings","message":"line\nbreak \u0001","location":"x@0.1.0"}}"#
        );
        assert_eq!(located.to_string(), "bindings: x@0.1.0: line\nbreak \u{1}");
        assert_eq!(ProfilerError::usage("u").exit_code(), 2);
    }

    #[test]
    fn or_location_keeps_an_existing_location() {
        let error = ProfilerError::new(Stage::Schema, "m").or_location("a");
        assert_eq!(error.location.as_deref(), Some("a"));
        let error = error.or_location("b");
        assert_eq!(error.location.as_deref(), Some("a"));
    }
}
