//! The last steps of `generate` (vocabulary, document, validation, YAML) on
//! the generated conformance crates, with Conditions built by hand.

use std::collections::BTreeSet;
use std::path::PathBuf;

use runtimeconditions_rust_profiler::catalog::{BindingId, Catalog};
use runtimeconditions_rust_profiler::error::Stage;
use runtimeconditions_rust_profiler::extractor::ExtractedCondition;
use runtimeconditions_rust_profiler::profile::{Request, build_document, check_read_back};
use runtimeconditions_rust_profiler::source::SourcePos;
use runtimeconditions_rust_profiler::yaml::{Map, Value};
use runtimeconditions_rust_profiler::{discovery, validator, writer};
use serde_json::json;

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn catalog() -> Catalog {
    static OFFLINE: std::sync::Once = std::sync::Once::new();
    // SAFETY: set once, before any test of this file starts cargo.
    OFFLINE.call_once(|| unsafe { std::env::set_var("CARGO_NET_OFFLINE", "true") });
    let project = discovery::load_project(&repo().join("testdata/workloads/documented")).unwrap();
    Catalog::load(&project).unwrap()
}

fn id(catalog: &Catalog, package: &str) -> BindingId {
    catalog
        .crates
        .iter()
        .position(|c| c.package_name == package)
        .unwrap()
}

fn map(value: serde_json::Value) -> Map {
    match Value::from_json(&value) {
        Value::Map(map) => map,
        other => panic!("not a map: {other:?}"),
    }
}

fn condition(
    line: usize,
    owner: BindingId,
    kind: &str,
    interface: serde_json::Value,
    fields: serde_json::Value,
    contributors: &[BindingId],
) -> ExtractedCondition {
    let interface = map(interface);
    ExtractedCondition {
        pos: SourcePos {
            file: "src/lib.rs".to_owned(),
            line,
            column: 5,
        },
        owner,
        declaration: 0,
        kind: kind.to_owned(),
        interface_type: interface.get("type").unwrap().as_str().unwrap().to_owned(),
        interface,
        fields: map(fields),
        contributors: contributors.iter().copied().collect(),
        element_positions: Vec::new(),
    }
}

fn request() -> Request {
    Request {
        project: repo().join("testdata/workloads/documented"),
        name: "documented".to_owned(),
        workload_uri: "https://example.com/documented".to_owned(),
        workload_version: Some("1.0.0".to_owned()),
    }
}

/// The Conditions the documented workload declares.
fn documented(catalog: &Catalog) -> Vec<ExtractedCondition> {
    let ext = id(catalog, "rc-conformance-documented-extension");
    let dep = id(catalog, "rc-conformance-documented-dependent");
    vec![
        condition(
            19,
            ext,
            "api",
            json!({
                "type": "http",
                "operations": [{
                    "method": "GET",
                    "path": "/items/{id}",
                    "responseSchema": {"done": "boolean", "id": "integer", "title": "string"}
                }],
                "spec": {
                    "format": "openapi",
                    "uri": "catalog://api/default/items-api",
                    "version": "1.0.0"
                }
            }),
            json!({"configuration": {"env": [
                {"name": "ITEMS_API_URL", "property": "baseUrl", "required": true}
            ]}}),
            &[ext, dep],
        ),
        condition(
            58,
            ext,
            "api",
            json!({"type": "smtp", "operations": ["send"]}),
            json!({}),
            &[ext],
        ),
        condition(
            61,
            ext,
            "cache",
            json!({"type": "key_value"}),
            json!({"configuration": {"alternatives": [
                {"env": [{"name": "CACHE_URL", "property": "url", "sensitive": true}]},
                {"env": [
                    {"name": "CACHE_HOST", "property": "hostname"},
                    {"name": "CACHE_PORT", "property": "port"}
                ]}
            ]}}),
            &[ext, dep],
        ),
    ]
}

#[test]
fn documented_profile_matches_the_expected_file() {
    let catalog = catalog();
    let conditions = documented(&catalog);
    let direct = validator::vocabulary(&catalog, &conditions).unwrap();
    assert_eq!(direct.len(), 2);
    let document = build_document(&request(), &catalog, &conditions, &direct);
    validator::validate_document(&catalog, &document, &conditions, &direct).unwrap();
    let text = writer::to_yaml(&document);
    check_read_back(&text, &document).unwrap();
    let expected =
        std::fs::read_to_string(repo().join("testdata/expected/documented.profile.yaml")).unwrap();
    assert_eq!(text, expected);
}

#[test]
fn a_cache_alone_lists_only_the_extension_that_owns_it() {
    let catalog = catalog();
    let ext = id(&catalog, "rc-conformance-documented-extension");
    let conditions = vec![condition(
        3,
        ext,
        "cache",
        json!({"type": "key_value"}),
        json!({}),
        &[ext],
    )];
    let direct = validator::vocabulary(&catalog, &conditions).unwrap();
    assert_eq!(direct, BTreeSet::from([ext]));
    let document = build_document(&request(), &catalog, &conditions, &direct);
    validator::validate_document(&catalog, &document, &conditions, &direct).unwrap();
    assert_eq!(
        document.get("extensions"),
        Some(&Value::Seq(vec![Value::String(
            "https://runtimeconditions.io/conformance/documented-extension:1.0.0".to_owned()
        )]))
    );
}

#[test]
fn values_outside_a_domain_are_rejected() {
    let catalog = catalog();
    let ext = id(&catalog, "rc-conformance-documented-extension");
    let conditions = vec![condition(
        9,
        ext,
        "cache",
        json!({"type": "key_value", "engine": "unknown-engine"}),
        json!({}),
        &[ext],
    )];
    let error = validator::vocabulary(&catalog, &conditions).unwrap_err();
    assert_eq!(error.stage, Stage::Validate);
    assert_eq!(error.location.as_deref(), Some("src/lib.rs:9:5"));
    assert!(
        error.message.starts_with(
            "interface.engine: value \"unknown-engine\" is outside the domain owned by "
        ),
        "{}",
        error.message
    );
}

#[test]
fn extension_schemas_are_applied() {
    let catalog = catalog();
    let ext = id(&catalog, "rc-conformance-documented-extension");
    // The uri of an http API spec must not be empty.
    let conditions = vec![condition(
        4,
        ext,
        "api",
        json!({"type": "http", "spec": {"format": "openapi", "uri": ""}}),
        json!({}),
        &[ext],
    )];
    let direct = validator::vocabulary(&catalog, &conditions).unwrap();
    let document = build_document(&request(), &catalog, &conditions, &direct);
    let error =
        validator::validate_document(&catalog, &document, &conditions, &direct).unwrap_err();
    assert_eq!(error.location.as_deref(), Some("src/lib.rs:4:5"));
    assert!(
        error.message.starts_with(
            "condition 1 (api) does not satisfy https://runtimeconditions.io/conformance/documented-extension:1.0.0#schema:api-http-interface: "
        ),
        "{}",
        error.message
    );
}

#[test]
fn duplicate_condition_names_are_rejected() {
    let catalog = catalog();
    let ext = id(&catalog, "rc-conformance-documented-extension");
    let one = |line| {
        let mut c = condition(
            line,
            ext,
            "cache",
            json!({"type": "key_value"}),
            json!({}),
            &[ext],
        );
        c.fields
            .insert("name", Value::String("sessions".to_owned()));
        c
    };
    let conditions = vec![one(3), one(8)];
    let direct = validator::vocabulary(&catalog, &conditions).unwrap();
    let document = build_document(&request(), &catalog, &conditions, &direct);
    let error =
        validator::validate_document(&catalog, &document, &conditions, &direct).unwrap_err();
    assert_eq!(error.message, "condition 2 has duplicate name \"sessions\"");
    assert_eq!(error.location.as_deref(), Some("src/lib.rs:8:5"));
}
