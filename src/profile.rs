//! Assembles the profile document and runs the whole `generate` pipeline.

use std::collections::BTreeSet;
use std::path::PathBuf;

use crate::catalog::{BindingId, Catalog};
use crate::error::{ProfilerError, Result, Stage};
use crate::extractor::ExtractedCondition;
use crate::yaml::{Limits, Map, Value};

/// `apiVersion` of the profile.
pub const PROFILE_API_VERSION: &str = "runtimeconditions.io/v1alpha1";
/// `kind` of the profile.
pub const PROFILE_KIND: &str = "RuntimeConditionsProfile";

/// What `generate` needs from the command line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub project: PathBuf,
    pub name: String,
    pub workload_uri: String,
    /// Left out of the profile when `None`.
    pub workload_version: Option<String>,
}

/// Runs the pipeline and returns the YAML text:
/// 1. [`crate::schema::check_core_pin`];
/// 2. [`crate::discovery::load_project`];
/// 3. [`Catalog::load`];
/// 4. [`crate::source::load_crates`];
/// 5. [`crate::extractor::extract`]; none found: stage `extract`,
///    "no declaration from a binding crate was found in the project";
/// 6. [`crate::validator::vocabulary`] gives the direct extensions;
/// 7. [`build_document`];
/// 8. [`crate::validator::validate_document`];
/// 9. [`crate::writer::to_yaml`];
/// 10. the text is read back with the strict loader (which rejects duplicate
///     keys) and must give the same document (stage `internal` otherwise).
pub fn generate(request: &Request) -> Result<String> {
    crate::schema::check_core_pin()?;
    let project = crate::discovery::load_project(&request.project)?;
    let catalog = Catalog::load(&project)?;
    let crates = crate::source::load_crates(&project)?;
    let conditions = crate::extractor::extract(&catalog, &crates)?;
    if conditions.is_empty() {
        return Err(ProfilerError::new(
            Stage::Extract,
            "no declaration from a binding crate was found in the project",
        ));
    }
    let direct = crate::validator::vocabulary(&catalog, &conditions)?;
    let document = build_document(request, &catalog, &conditions, &direct);
    crate::validator::validate_document(&catalog, &document, &conditions, &direct)?;
    let text = crate::writer::to_yaml(&document);
    check_read_back(&text, &document)?;
    Ok(text)
}

/// Reads the written YAML back and compares it with the document it came from.
pub fn check_read_back(text: &str, document: &Value) -> Result<()> {
    let read = crate::yaml::parse(text, "profile", Stage::Internal, &Limits::NO_ALIASES)?;
    if &read != document {
        return Err(ProfilerError::new(
            Stage::Internal,
            "the written profile does not read back as the same document",
        ));
    }
    Ok(())
}

/// The profile document. Keys in this order: apiVersion, kind,
/// metadata {name}, workload {uri[, version]}, extensions, conditions.
/// `extensions` = [`extension_reference`] of every crate in `direct`, sorted by
/// (extension id, version) and deduplicated. `conditions` = [`condition_value`]
/// of each condition, in the given order.
pub fn build_document(
    request: &Request,
    catalog: &Catalog,
    conditions: &[ExtractedCondition],
    direct: &BTreeSet<BindingId>,
) -> Value {
    let extensions: BTreeSet<(String, String)> = direct
        .iter()
        .map(|&id| {
            let binding = catalog.get(id);
            (
                binding.extension_id.clone(),
                binding.extension_version.clone(),
            )
        })
        .collect();
    document_from(request, &extensions, conditions)
}

/// [`build_document`] with the extensions already given as sorted
/// (extension id, version) pairs.
pub fn document_from(
    request: &Request,
    extensions: &BTreeSet<(String, String)>,
    conditions: &[ExtractedCondition],
) -> Value {
    let mut references: Vec<Value> = Vec::new();
    for (id, version) in extensions {
        let reference = Value::String(extension_reference(id, version));
        if !references.contains(&reference) {
            references.push(reference);
        }
    }

    let mut metadata = Map::new();
    metadata.insert("name", Value::String(request.name.clone()));
    let mut workload = Map::new();
    workload.insert("uri", Value::String(request.workload_uri.clone()));
    if let Some(version) = &request.workload_version {
        workload.insert("version", Value::String(version.clone()));
    }

    let mut document = Map::new();
    document.insert("apiVersion", Value::String(PROFILE_API_VERSION.to_owned()));
    document.insert("kind", Value::String(PROFILE_KIND.to_owned()));
    document.insert("metadata", Value::Map(metadata));
    document.insert("workload", Value::Map(workload));
    document.insert("extensions", Value::Seq(references));
    document.insert(
        "conditions",
        Value::Seq(conditions.iter().map(condition_value).collect()),
    );
    Value::Map(document)
}

/// One Condition: `kind`, then `interface` (type first, then its fields as
/// extracted), then the other fields sorted by key (UTF-8 bytes).
pub fn condition_value(condition: &ExtractedCondition) -> Value {
    let mut interface = Map::new();
    interface.insert("type", Value::String(condition.interface_type.clone()));
    for (key, value) in condition.interface.iter() {
        if key != "type" {
            interface.insert(key.clone(), value.clone());
        }
    }

    let mut fields: Vec<(&String, &Value)> = condition
        .fields
        .iter()
        .filter(|(key, _)| key.as_str() != "kind" && key.as_str() != "interface")
        .collect();
    fields.sort_by(|a, b| a.0.cmp(b.0));

    let mut out = Map::new();
    out.insert("kind", Value::String(condition.kind.clone()));
    out.insert("interface", Value::Map(interface));
    for (key, value) in fields {
        out.insert(key.clone(), value.clone());
    }
    Value::Map(out)
}

/// The short extension reference written to `extensions`: when `id` starts
/// with `https://` and ends with `/<version>/runtimeconditions.extension.yaml`,
/// that tail is removed and `:<version>` added
/// (`https://example.com/extensions/demo:v1`). An id that already ends with
/// `:<version>` is written whole; any other id becomes `<id>:<version>`.
pub fn extension_reference(id: &str, version: &str) -> String {
    if id
        .strip_suffix(version)
        .is_some_and(|prefix| prefix.ends_with(':'))
    {
        return id.to_owned();
    }
    let tail = format!("/{version}/runtimeconditions.extension.yaml");
    match id.strip_suffix(&tail) {
        Some(prefix) if id.starts_with("https://") && !prefix.is_empty() => {
            format!("{prefix}:{version}")
        }
        _ => format!("{id}:{version}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_reference_shortens_https_ids() {
        assert_eq!(
            extension_reference(
                "https://example.com/extensions/demo/v1/runtimeconditions.extension.yaml",
                "v1"
            ),
            "https://example.com/extensions/demo:v1"
        );
        assert_eq!(extension_reference("urn:x", "1.0.0"), "urn:x:1.0.0");
        assert_eq!(
            extension_reference("http://x/v1/runtimeconditions.extension.yaml", "v1"),
            "http://x/v1/runtimeconditions.extension.yaml:v1"
        );
        assert_eq!(
            extension_reference("https:///v1/runtimeconditions.extension.yaml", "v1"),
            "https://:v1"
        );
    }

    #[test]
    fn extension_reference_keeps_an_id_that_ends_with_its_version() {
        assert_eq!(
            extension_reference(
                "https://runtimeconditions.io/conformance/owned-kind-interface:1.0.0",
                "1.0.0"
            ),
            "https://runtimeconditions.io/conformance/owned-kind-interface:1.0.0"
        );
        assert_eq!(extension_reference("urn:x:1.0.0", "1.0.0"), "urn:x:1.0.0");
        // The version must follow a `:`; a longer version is not a match.
        assert_eq!(
            extension_reference("https://example.com/demo:11.0.0", "1.0.0"),
            "https://example.com/demo:11.0.0:1.0.0"
        );
        assert_eq!(
            extension_reference("https://example.com/demo-1.0.0", "1.0.0"),
            "https://example.com/demo-1.0.0:1.0.0"
        );
    }

    fn s(text: &str) -> Value {
        Value::String(text.to_owned())
    }

    fn map(entries: Vec<(&str, Value)>) -> Map {
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect()
    }

    fn obj(entries: Vec<(&str, Value)>) -> Value {
        Value::Map(map(entries))
    }

    fn condition(
        kind: &str,
        interface_type: &str,
        interface: Map,
        fields: Map,
    ) -> ExtractedCondition {
        ExtractedCondition {
            pos: crate::source::SourcePos {
                file: "src/lib.rs".to_owned(),
                line: 3,
                column: 5,
            },
            owner: 0,
            declaration: 0,
            kind: kind.to_owned(),
            interface_type: interface_type.to_owned(),
            interface,
            fields,
            contributors: BTreeSet::from([0]),
            element_positions: Vec::new(),
        }
    }

    fn request(version: Option<&str>) -> Request {
        Request {
            project: PathBuf::from("."),
            name: "demo-app".to_owned(),
            workload_uri: "https://example.com/demo-app".to_owned(),
            workload_version: version.map(str::to_owned),
        }
    }

    const OWNED: &str = "https://runtimeconditions.io/conformance/owned-kind-interface:1.0.0";
    const ADDITIVE: &str = "https://runtimeconditions.io/conformance/additive-field:1.0.0";
    const COLLECTIONS: &str = "https://runtimeconditions.io/conformance/collections-and-maps:1.0.0";

    #[test]
    fn condition_puts_kind_and_interface_first_and_sorts_the_rest() {
        let c = condition(
            "service",
            "http",
            map(vec![("endpoint", s("/v1")), ("type", s("ignored"))]),
            map(vec![
                ("region", s("eu-west")),
                ("credential", obj(vec![("token", s("t"))])),
                ("optional", Value::Bool(true)),
            ]),
        );
        let value = condition_value(&c);
        let keys: Vec<&String> = value.as_map().unwrap().keys().collect();
        assert_eq!(
            keys,
            ["kind", "interface", "credential", "optional", "region"]
        );
        let interface = value.get("interface").unwrap().as_map().unwrap();
        assert_eq!(interface.keys().collect::<Vec<_>>(), ["type", "endpoint"]);
        assert_eq!(interface.get("type"), Some(&s("http")));
    }

    #[test]
    fn document_has_the_profile_layout() {
        let service = condition(
            "service",
            "http",
            map(vec![("type", s("http")), ("endpoint", s("/v1/{id}"))]),
            map(vec![
                ("region", s("eu-west")),
                ("credential", obj(vec![("token", s("demo-token"))])),
            ]),
        );
        let collection = condition(
            "collection",
            "items",
            map(vec![("type", s("items"))]),
            map(vec![
                ("tags", Value::Seq(vec![s("a"), s("b")])),
                (
                    "entries",
                    Value::Seq(vec![obj(vec![("key", s("one")), ("value", Value::Int(1))])]),
                ),
                ("labels", obj(vec![("team", s("core"))])),
            ]),
        );
        let extensions = BTreeSet::from([
            (OWNED.to_owned(), "1.0.0".to_owned()),
            (COLLECTIONS.to_owned(), "1.0.0".to_owned()),
            (ADDITIVE.to_owned(), "1.0.0".to_owned()),
        ]);
        let doc = document_from(&request(Some("1.0.0")), &extensions, &[service, collection]);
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
  - https://runtimeconditions.io/conformance/collections-and-maps:1.0.0
  - https://runtimeconditions.io/conformance/owned-kind-interface:1.0.0
conditions:
  - kind: service
    interface:
      type: http
      endpoint: /v1/{id}
    credential:
      token: demo-token
    region: eu-west
  - kind: collection
    interface:
      type: items
    entries:
      - key: one
        value: 1
    labels:
      team: core
    tags:
      - a
      - b
";
        assert_eq!(crate::writer::to_yaml(&doc), expected);
    }

    #[test]
    fn workload_version_is_left_out_when_not_given() {
        let doc = document_from(&request(None), &BTreeSet::new(), &[]);
        let workload = doc.get("workload").unwrap().as_map().unwrap();
        assert_eq!(workload.keys().collect::<Vec<_>>(), ["uri"]);
        assert_eq!(
            doc.as_map().unwrap().keys().collect::<Vec<_>>(),
            [
                "apiVersion",
                "kind",
                "metadata",
                "workload",
                "extensions",
                "conditions"
            ]
        );
    }

    #[test]
    fn extension_references_are_deduplicated() {
        let extensions = BTreeSet::from([
            ("https://a".to_owned(), "v1".to_owned()),
            (
                "https://a/v1/runtimeconditions.extension.yaml".to_owned(),
                "v1".to_owned(),
            ),
            ("https://a:v1".to_owned(), "v1".to_owned()),
        ]);
        let doc = document_from(&request(None), &extensions, &[]);
        assert_eq!(
            doc.get("extensions"),
            Some(&Value::Seq(vec![s("https://a:v1")]))
        );
    }
}
