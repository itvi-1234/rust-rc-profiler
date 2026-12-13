//! Bundled schemas, the core profile schema pin, and a Draft 2020-12 validator.

use std::sync::OnceLock;

use crate::canonical::{canonical_sha256, sha256_hex};
use crate::error::{ProfilerError, Result, Stage};
use crate::yaml::{Limits, Value};

/// `$id` of the core profile schema the profiler validates against.
pub const CORE_ID: &str =
    "https://runtimeconditions.io/schemas/profile/0.4.0/runtimeconditions.profile.schema.yaml";
/// `x-runtimeconditions-version` of the core profile schema.
pub const CORE_VERSION: &str = "0.4.0";
/// sha256 of the raw bytes of `schemas/runtimeconditions.profile.schema.yaml`.
pub const CORE_SOURCE_SHA256: &str =
    "96d430c7936fcf7334aa9613f63bb306592e07cf56fe4154af57933d2c1480e6";
/// sha256 of the RFC 8785 form of the parsed core schema.
pub const CORE_SEMANTIC_SHA256: &str =
    "ed447dccefd7507d905b0b6177b1386d8ee96a1d053b731939a9a7ae973d5af1";

/// The core schema versions this profiler reports in `--version --json`.
pub const CORE_SCHEMAS: &[&str] = &[CORE_VERSION];

/// The schemas compiled into the binary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Bundled {
    /// The core profile schema 0.4.0.
    Core,
    /// `runtimeconditions.io/bindings/v1alpha2` binding manifest.
    BindingManifest,
    /// `runtimeconditions.io/binding-model/v1alpha1` binding model.
    BindingModel,
    /// Extension definition schema with `x-runtimeconditions-ordering` rules.
    ExtensionSemantic,
    /// `runtimeconditions.io/file-manifest/v1alpha1` file manifest.
    FileManifest,
}

impl Bundled {
    pub const ALL: [Bundled; 5] = [
        Bundled::Core,
        Bundled::BindingManifest,
        Bundled::BindingModel,
        Bundled::ExtensionSemantic,
        Bundled::FileManifest,
    ];

    /// File name under `schemas/`.
    pub const fn file_name(self) -> &'static str {
        match self {
            Bundled::Core => "runtimeconditions.profile.schema.yaml",
            Bundled::BindingManifest => "runtimeconditions.binding-manifest.schema.yaml",
            Bundled::BindingModel => "runtimeconditions.binding-model.schema.yaml",
            Bundled::ExtensionSemantic => "runtimeconditions.extension-semantic.schema.yaml",
            Bundled::FileManifest => "runtimeconditions.file-manifest.schema.yaml",
        }
    }

    /// The raw bytes, embedded at build time.
    pub const fn source(self) -> &'static [u8] {
        match self {
            Bundled::Core => include_bytes!("../schemas/runtimeconditions.profile.schema.yaml"),
            Bundled::BindingManifest => {
                include_bytes!("../schemas/runtimeconditions.binding-manifest.schema.yaml")
            }
            Bundled::BindingModel => {
                include_bytes!("../schemas/runtimeconditions.binding-model.schema.yaml")
            }
            Bundled::ExtensionSemantic => {
                include_bytes!("../schemas/runtimeconditions.extension-semantic.schema.yaml")
            }
            Bundled::FileManifest => {
                include_bytes!("../schemas/runtimeconditions.file-manifest.schema.yaml")
            }
        }
    }

    /// The pinned raw sha256 (checked by a unit test; the core pin is also
    /// checked at run time by [`check_core_pin`]).
    pub const fn source_sha256(self) -> &'static str {
        match self {
            Bundled::Core => CORE_SOURCE_SHA256,
            Bundled::BindingManifest => {
                "5289e6e55ca78010aaea08d80b98797ada41349c431b33775336a8980684a361"
            }
            Bundled::BindingModel => {
                "48c502647d0cdb40e4c1cf202afb768d56cae57d70a8771f78122e0563ab9362"
            }
            Bundled::ExtensionSemantic => {
                "e8ea81e2bc1fb74f47ab76dcd8f69cccac7db18ec95d4c432c6e9343c371c0cd"
            }
            Bundled::FileManifest => {
                "dc571473be1a3bfd8eb7d8f7aa81f9702c9c69be33d2d31ae299ebfdeae9ef5d"
            }
        }
    }
}

/// The parsed bundled schema, loaded once (stage `schema` on failure).
pub fn bundled_document(which: Bundled) -> Result<&'static Value> {
    static DOCUMENTS: [OnceLock<Result<Value>>; 5] = [const { OnceLock::new() }; 5];
    DOCUMENTS[which as usize]
        .get_or_init(|| {
            let origin = format!("schemas/{}", which.file_name());
            let text = std::str::from_utf8(which.source()).map_err(|_| {
                ProfilerError::at(Stage::Schema, origin.as_str(), "is not valid UTF-8")
            })?;
            crate::yaml::parse(text, &origin, Stage::Schema, &Limits::DEFAULT)
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// Checks the bundled core schema: raw sha256, semantic sha256, `$id` and
/// `x-runtimeconditions-version`. Stage `schema`, message
/// "the bundled core profile schema does not match its pinned identity and digests".
pub fn check_core_pin() -> Result<()> {
    let mismatch = || {
        ProfilerError::new(
            Stage::Schema,
            "the bundled core profile schema does not match its pinned identity and digests",
        )
    };
    if sha256_hex(Bundled::Core.source()) != CORE_SOURCE_SHA256 {
        return Err(mismatch());
    }
    let document = bundled_document(Bundled::Core).map_err(|_| mismatch())?;
    if canonical_sha256(document) != CORE_SEMANTIC_SHA256
        || document.get_str("$id") != Some(CORE_ID)
        || document.get_str("x-runtimeconditions-version") != Some(CORE_VERSION)
    {
        return Err(mismatch());
    }
    Ok(())
}

/// True when `reference` is exactly the map
/// `{id: CORE_ID, version: CORE_VERSION, semanticSha256: CORE_SEMANTIC_SHA256}`
/// (no other keys).
pub fn is_pinned_core(reference: &Value) -> bool {
    reference.as_map().is_some_and(|map| map.len() == 3)
        && reference.get_str("id") == Some(CORE_ID)
        && reference.get_str("version") == Some(CORE_VERSION)
        && reference.get_str("semanticSha256") == Some(CORE_SEMANTIC_SHA256)
}

/// Longest message kept for one issue; longer ones end with "...".
const MAX_ISSUE_MESSAGE: usize = 300;

/// Finds the first `$ref` or `$dynamicRef` whose value is a string that does
/// not start with `#`. Returns its JSON Pointer and value.
fn external_reference(schema: &Value, pointer: &mut String) -> Option<(String, String)> {
    match schema {
        Value::Map(map) => {
            for (key, item) in map.iter() {
                if let ("$ref" | "$dynamicRef", Value::String(target)) = (key.as_str(), item)
                    && !target.starts_with('#')
                {
                    return Some((format!("{pointer}/{}", escape_pointer(key)), target.clone()));
                }
                let length = pointer.len();
                pointer.push('/');
                pointer.push_str(&escape_pointer(key));
                let found = external_reference(item, pointer);
                pointer.truncate(length);
                if found.is_some() {
                    return found;
                }
            }
            None
        }
        Value::Seq(items) => {
            for (index, item) in items.iter().enumerate() {
                let length = pointer.len();
                pointer.push_str(&format!("/{index}"));
                let found = external_reference(item, pointer);
                pointer.truncate(length);
                if found.is_some() {
                    return found;
                }
            }
            None
        }
        _ => None,
    }
}

/// Escapes one JSON Pointer token (`~` → `~0`, `/` → `~1`).
pub fn escape_pointer(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

/// One JSON Schema failure.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SchemaIssue {
    /// JSON Pointer of the failing instance location; "" for the root.
    pub path: String,
    pub message: String,
}

/// Joins issues as `"<path or /> <message>"` separated by `"; "`.
pub fn describe(issues: &[SchemaIssue]) -> String {
    issues
        .iter()
        .map(|issue| {
            let path = if issue.path.is_empty() {
                "/"
            } else {
                issue.path.as_str()
            };
            format!("{path} {}", issue.message)
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// A compiled Draft 2020-12 schema. Formats are asserted. Only local `$ref`
/// (`#...`) is allowed; any other reference fails to compile.
pub struct Validator {
    inner: jsonschema::Validator,
}

impl Validator {
    /// Compiles a schema. `what` names it in errors
    /// ("<what> is not a valid JSON Schema: ..."), with the given stage.
    ///
    /// A `$ref` or `$dynamicRef` that does not start with `#` is refused
    /// ("<what> is not a valid JSON Schema: <pointer> refers outside the schema: <ref>"),
    /// so compiling never needs a file or the network.
    pub fn compile(schema: &Value, what: &str, stage: Stage) -> Result<Validator> {
        let invalid = |detail: String| {
            ProfilerError::new(
                stage,
                format!("{what} is not a valid JSON Schema: {detail}"),
            )
        };
        if let Some((pointer, target)) = external_reference(schema, &mut String::new()) {
            return Err(invalid(format!(
                "{pointer} refers outside the schema: {target}"
            )));
        }
        jsonschema::draft202012::options()
            .should_validate_formats(true)
            .build(&schema.to_json())
            .map(|inner| Validator { inner })
            .map_err(|e| invalid(shorten(e.to_string())))
    }

    /// The compiled bundled schema, cached for the life of the process.
    pub fn bundled(which: Bundled) -> Result<&'static Validator> {
        static VALIDATORS: [OnceLock<Result<Validator>>; 5] = [const { OnceLock::new() }; 5];
        VALIDATORS[which as usize]
            .get_or_init(|| {
                let document = bundled_document(which)?;
                Validator::compile(
                    document,
                    &format!("the bundled schema {}", which.file_name()),
                    Stage::Schema,
                )
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    /// Every failure, sorted by (path, message), without repeats. Empty when
    /// the instance is valid. Messages longer than 300 characters are cut.
    pub fn issues(&self, instance: &Value) -> Vec<SchemaIssue> {
        let json = instance.to_json();
        let mut issues: Vec<SchemaIssue> = self
            .inner
            .iter_errors(&json)
            .map(|error| SchemaIssue {
                path: error.instance_path().to_string(),
                message: shorten(error.to_string()),
            })
            .collect();
        issues.sort();
        issues.dedup();
        issues
    }

    pub fn is_valid(&self, instance: &Value) -> bool {
        self.inner.is_valid(&instance.to_json())
    }
}

/// Cuts a message to [`MAX_ISSUE_MESSAGE`] characters.
fn shorten(message: String) -> String {
    if message.chars().count() <= MAX_ISSUE_MESSAGE {
        return message;
    }
    let mut cut: String = message.chars().take(MAX_ISSUE_MESSAGE).collect();
    cut.push_str("...");
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_schemas_match_their_pins() {
        for which in Bundled::ALL {
            assert_eq!(
                crate::canonical::sha256_hex(which.source()),
                which.source_sha256(),
                "{}",
                which.file_name()
            );
        }
    }
}

#[cfg(test)]
mod core_tests {
    use super::*;
    use crate::yaml::{Limits, parse};

    fn yaml(text: &str) -> Value {
        parse(text, "t", Stage::Validate, &Limits::DEFAULT).unwrap()
    }

    #[test]
    fn core_pin_holds() {
        check_core_pin().unwrap();
        let core = bundled_document(Bundled::Core).unwrap();
        assert_eq!(canonical_sha256(core), CORE_SEMANTIC_SHA256);
        assert_eq!(core.get_str("$id"), Some(CORE_ID));
    }

    #[test]
    fn every_bundled_schema_parses_and_compiles() {
        for which in Bundled::ALL {
            bundled_document(which).unwrap();
            Validator::bundled(which).unwrap();
        }
    }

    #[test]
    fn pinned_core_reference_is_exact() {
        let good = format!(
            "id: {CORE_ID}\nversion: '{CORE_VERSION}'\nsemanticSha256: {CORE_SEMANTIC_SHA256}\n"
        );
        assert!(is_pinned_core(&yaml(&good)));
        assert!(!is_pinned_core(&yaml(&format!("{good}extra: 1\n"))));
        assert!(!is_pinned_core(&yaml(&good.replace("0.4.0'", "0.3.0'"))));
        assert!(!is_pinned_core(&Value::Null));
    }

    #[test]
    fn issues_are_sorted_and_formats_are_checked() {
        let schema = yaml(
            "$schema: https://json-schema.org/draft/2020-12/schema\n\
             type: object\n\
             required: [name]\n\
             additionalProperties: false\n\
             properties:\n\
             \x20 name: {type: string}\n\
             \x20 when: {type: string, format: date-time}\n\
             \x20 list: {type: array, items: {$ref: '#/$defs/count'}}\n\
             $defs:\n\
             \x20 count: {type: integer, minimum: 1}\n",
        );
        let validator = Validator::compile(&schema, "test schema", Stage::Validate).unwrap();
        assert!(validator.is_valid(&yaml("name: a\nlist: [1, 2]\n")));
        let issues = validator.issues(&yaml("when: yesterday\nlist: [0, x]\nother: 1\n"));
        let paths: Vec<_> = issues.iter().map(|i| i.path.as_str()).collect();
        assert_eq!(paths, ["", "", "/list/0", "/list/1", "/when"]);
        assert!(!validator.is_valid(&yaml("name: a\nwhen: yesterday\n")));
        let text = describe(&issues[..1]);
        assert!(text.starts_with("/ "), "{text}");
    }

    #[test]
    fn outside_references_do_not_compile() {
        let schema = yaml("properties:\n  a: {$ref: 'https://example.com/s.json'}\n");
        let error = Validator::compile(&schema, "the x schema", Stage::Validate)
            .err()
            .unwrap();
        assert_eq!(error.stage, Stage::Validate);
        assert_eq!(
            error.message,
            "the x schema is not a valid JSON Schema: /properties/a/$ref refers outside the schema: https://example.com/s.json"
        );
        let broken = yaml("type: 12\n");
        let error = Validator::compile(&broken, "the y schema", Stage::Bindings)
            .err()
            .unwrap();
        assert!(
            error
                .message
                .starts_with("the y schema is not a valid JSON Schema: ")
        );
    }
}
