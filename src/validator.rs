//! Checks the extracted Conditions against vocabulary ownership, the core
//! profile schema, Condition names, and every applicable extension schema.

use std::collections::{BTreeMap, BTreeSet};

use crate::binding::{BindingCrate, Role};
use crate::catalog::{BindingId, Catalog};
use crate::error::{ProfilerError, Result, Stage};
use crate::extractor::ExtractedCondition;
use crate::schema::{Bundled, SchemaIssue, Validator};
use crate::yaml::Value;

/// Core Condition fields that need no extension owner.
pub const CORE_FIELDS: &[&str] = &["kind", "interface", "name", "optional", "extension"];

/// How many schema issues a message lists.
const MAX_ISSUES: usize = 3;

/// The extension closure used for validation: the given crates plus every
/// crate reached through `extension.spec.dependencies`, sorted. A missing
/// supplier or a cycle is an error (stage `validate`).
pub fn extension_closure(
    catalog: &Catalog,
    direct: &BTreeSet<BindingId>,
) -> Result<BTreeSet<BindingId>> {
    closure_of(&catalog.crates, direct)
}

/// [`extension_closure`] over a plain list of crates (indexes are [`BindingId`]s).
pub fn closure_of(
    crates: &[BindingCrate],
    roots: &BTreeSet<BindingId>,
) -> Result<BTreeSet<BindingId>> {
    fn visit(
        crates: &[BindingCrate],
        id: BindingId,
        done: &mut BTreeSet<BindingId>,
        path: &mut Vec<BindingId>,
    ) -> Result<()> {
        if done.contains(&id) {
            return Ok(());
        }
        let binding = &crates[id];
        if path.contains(&id) {
            return Err(ProfilerError::at(
                Stage::Validate,
                binding.label.clone(),
                format!(
                    "the extension dependencies form a cycle through {}",
                    binding.extension_id
                ),
            ));
        }
        path.push(id);
        let spec = binding.extension.get("spec");
        let dependencies = spec.map(|s| s.get_seq("dependencies")).unwrap_or(&[]);
        for dependency in dependencies {
            let Some(dependency) = dependency.as_str() else {
                continue;
            };
            let supplier = crates
                .iter()
                .position(|c| c.extension_id == dependency)
                .ok_or_else(|| {
                    ProfilerError::at(
                        Stage::Validate,
                        binding.label.clone(),
                        format!(
                            "the dependency {dependency} of {} has no binding crate in the project",
                            binding.label
                        ),
                    )
                })?;
            visit(crates, supplier, done, path)?;
        }
        path.pop();
        done.insert(id);
        Ok(())
    }

    let mut done = BTreeSet::new();
    for &id in roots {
        visit(crates, id, &mut done, &mut Vec::new())?;
    }
    Ok(done)
}

/// Vocabulary ownership, per Condition (stage `validate`, location = the call
/// position, message prefixed by the Condition path such as `interface/engine`).
/// Uses the closure of all contributors of all Conditions and each closure
/// crate's `extension.spec`:
/// - `kinds[].name == kind`: exactly one owner;
/// - `interfaceTypes[]` with `name == interface.type` and `targetKind == kind`:
///   exactly one owner;
/// - every Condition field not in [`CORE_FIELDS`]: owners from `conditionFields[]`
///   (name, appliesToKinds contains kind, appliesToInterfaceTypes absent/empty or
///   contains the type); if none, crates with a rootBinding for that kind/type
///   whose `path[0].name` is the field; if none, crates whose applicable schema
///   has `properties.<field>`; exactly one owner;
/// - every interface field other than `type`: the same with `interfaceFields[]`
///   (name, targetKind, targetType), rootBindings with path `[interface]` whose
///   type has a field with that sourceName, then schemas `properties.interface.properties.<f>`;
/// - `fieldValues[]` with targetKind == kind and targetType absent or equal: for each
///   `field` path (dotted, `[]` = every array item) that has values, exactly one
///   owner, and every value strictly equal (same type) to an allowed value
///   ("value <v> is outside the domain owned by <id>");
/// - every contributor of the Condition must be among the owners found
///   ("<id> contributes to this Condition but owns none of its vocabulary").
///
/// Returns the direct extensions: every owner found plus every contributor.
pub fn vocabulary(
    catalog: &Catalog,
    conditions: &[ExtractedCondition],
) -> Result<BTreeSet<BindingId>> {
    vocabulary_of(&catalog.crates, conditions)
}

/// [`vocabulary`] over a plain list of crates (indexes are [`BindingId`]s).
pub fn vocabulary_of(
    crates: &[BindingCrate],
    conditions: &[ExtractedCondition],
) -> Result<BTreeSet<BindingId>> {
    let contributors: BTreeSet<BindingId> = conditions
        .iter()
        .flat_map(|c| c.contributors.iter().copied())
        .collect();
    let closure = closure_of(crates, &contributors)?;
    let mut direct = contributors;
    for condition in conditions {
        let owners = condition_owners(crates, &closure, condition)?;
        direct.extend(owners);
    }
    Ok(direct)
}

/// The spec map of a crate's extension definition.
fn spec(binding: &BindingCrate) -> Option<&Value> {
    binding.extension.get("spec")
}

/// A list under `spec`; empty when absent.
fn spec_list<'a>(binding: &'a BindingCrate, key: &str) -> &'a [Value] {
    spec(binding).map(|s| s.get_seq(key)).unwrap_or(&[])
}

/// True when the optional string `key` of `entry` is absent or equal to `want`.
fn absent_or(entry: &Value, key: &str, want: &str) -> bool {
    match entry.get(key) {
        None | Some(Value::Null) => true,
        Some(value) => value.as_str() == Some(want),
    }
}

/// True when `entry[key]` is a list of strings containing `want`.
fn list_has(entry: &Value, key: &str, want: &str) -> bool {
    entry
        .get_seq(key)
        .iter()
        .any(|item| item.as_str() == Some(want))
}

/// The schemas of the closure that apply to a Condition of this kind and
/// interface type: (owner, index in `spec.schemas`, entry).
fn applicable_schemas<'a>(
    crates: &'a [BindingCrate],
    closure: &BTreeSet<BindingId>,
    kind: &str,
    interface_type: &str,
) -> Vec<(BindingId, usize, &'a Value)> {
    let mut found = Vec::new();
    for &id in closure {
        for (index, entry) in spec_list(&crates[id], "schemas").iter().enumerate() {
            if absent_or(entry, "appliesToKind", kind)
                && absent_or(entry, "appliesToInterfaceType", interface_type)
            {
                found.push((id, index, entry));
            }
        }
    }
    found
}

/// Follows `properties.<name>` for each name in `path` from a schema root.
fn schema_has_property(schema: &Value, path: &[&str]) -> bool {
    let mut current = schema;
    for name in path {
        match current.get("properties").and_then(|p| p.get(name)) {
            Some(next) => current = next,
            None => return false,
        }
    }
    true
}

/// Every value found at a dotted field path; a segment ending in `[]` steps
/// into every item of an array.
fn path_values<'a>(root: &'a Value, path: &str) -> Vec<&'a Value> {
    let mut current = vec![root];
    for segment in path.split('.') {
        let (key, array) = match segment.strip_suffix("[]") {
            Some(key) => (key, true),
            None => (segment, false),
        };
        let mut next = Vec::new();
        for value in current {
            let Some(child) = value.get(key) else {
                continue;
            };
            if array {
                if let Some(items) = child.as_seq() {
                    next.extend(items.iter());
                }
            } else {
                next.push(child);
            }
        }
        current = next;
    }
    current
}

/// The vocabulary owners of one Condition (see [`vocabulary`]).
fn condition_owners(
    crates: &[BindingCrate],
    closure: &BTreeSet<BindingId>,
    condition: &ExtractedCondition,
) -> Result<BTreeSet<BindingId>> {
    let location = condition.pos.to_string();
    let fail = |path: &str, text: String| {
        ProfilerError::at(Stage::Validate, location.clone(), format!("{path}: {text}"))
    };
    let kind = condition.kind.as_str();
    let interface_type = condition.interface_type.as_str();
    let value = crate::profile::condition_value(condition);
    let mut owners: BTreeSet<BindingId> = BTreeSet::new();

    // Kind.
    let kind_owners: BTreeSet<BindingId> = closure
        .iter()
        .copied()
        .filter(|&id| {
            spec_list(&crates[id], "kinds")
                .iter()
                .any(|k| k.get_str("name") == Some(kind))
        })
        .collect();
    if kind_owners.len() != 1 {
        return Err(fail(
            "kind",
            format!("kind \"{kind}\" must have exactly one vocabulary owner"),
        ));
    }
    owners.extend(kind_owners);

    // Interface type.
    let type_owners: BTreeSet<BindingId> = closure
        .iter()
        .copied()
        .filter(|&id| {
            spec_list(&crates[id], "interfaceTypes").iter().any(|t| {
                t.get_str("name") == Some(interface_type) && t.get_str("targetKind") == Some(kind)
            })
        })
        .collect();
    if type_owners.len() != 1 {
        return Err(fail(
            "interface/type",
            format!("interface type \"{interface_type}\" must have exactly one vocabulary owner"),
        ));
    }
    owners.extend(type_owners);

    let schemas = applicable_schemas(crates, closure, kind, interface_type);
    let schema_owners = |path: &[&str]| -> BTreeSet<BindingId> {
        schemas
            .iter()
            .filter(|(_, _, entry)| {
                entry
                    .get("schema")
                    .is_some_and(|schema| schema_has_property(schema, path))
            })
            .map(|(id, _, _)| *id)
            .collect()
    };
    let binding_in_scope = |rb: &crate::binding::RootBinding| {
        rb.scope_kind == kind
            && rb
                .scope_interface_type
                .as_deref()
                .is_none_or(|t| t == interface_type)
    };

    // Condition fields.
    if let Some(map) = value.as_map() {
        for field in map.keys() {
            if CORE_FIELDS.contains(&field.as_str()) {
                continue;
            }
            let mut found: BTreeSet<BindingId> = closure
                .iter()
                .copied()
                .filter(|&id| {
                    spec_list(&crates[id], "conditionFields").iter().any(|f| {
                        f.get_str("name") == Some(field.as_str())
                            && list_has(f, "appliesToKinds", kind)
                            && (f.get_seq("appliesToInterfaceTypes").is_empty()
                                || list_has(f, "appliesToInterfaceTypes", interface_type))
                    })
                })
                .collect();
            if found.is_empty() {
                found = closure
                    .iter()
                    .copied()
                    .filter(|&id| {
                        crates[id].root_bindings.iter().any(|rb| {
                            rb.role != Role::Interface
                                && binding_in_scope(rb)
                                && rb.path.first().is_some_and(|p| &p.name == field)
                        })
                    })
                    .collect();
            }
            if found.is_empty() {
                found = schema_owners(&[field.as_str()]);
            }
            if found.len() != 1 {
                return Err(fail(
                    field,
                    format!("condition field \"{field}\" must have exactly one owner"),
                ));
            }
            owners.extend(found);
        }
    }

    // Interface fields.
    if let Some(interface) = value.get("interface").and_then(Value::as_map) {
        for field in interface.keys() {
            if field == "type" {
                continue;
            }
            let mut found: BTreeSet<BindingId> = closure
                .iter()
                .copied()
                .filter(|&id| {
                    spec_list(&crates[id], "interfaceFields").iter().any(|f| {
                        f.get_str("name") == Some(field.as_str())
                            && f.get_str("targetKind") == Some(kind)
                            && f.get_str("targetType") == Some(interface_type)
                    })
                })
                .collect();
            if found.is_empty() {
                found = closure
                    .iter()
                    .copied()
                    .filter(|&id| {
                        let binding = &crates[id];
                        binding.root_bindings.iter().any(|rb| {
                            binding_in_scope(rb)
                                && rb.path.len() == 1
                                && rb.path[0].name == "interface"
                                && binding.type_entry(&rb.value_type).is_some_and(|t| {
                                    t.fields.iter().any(|f| &f.source_name == field)
                                })
                        })
                    })
                    .collect();
            }
            if found.is_empty() {
                found = schema_owners(&["interface", field.as_str()]);
            }
            if found.len() != 1 {
                return Err(fail(
                    &format!("interface/{field}"),
                    format!("interface field \"{field}\" must have exactly one owner"),
                ));
            }
            owners.extend(found);
        }
    }

    // Field value domains.
    let mut domains: BTreeMap<String, Vec<(BindingId, &Value)>> = BTreeMap::new();
    for &id in closure {
        for entry in spec_list(&crates[id], "fieldValues") {
            if entry.get_str("targetKind") == Some(kind)
                && absent_or(entry, "targetType", interface_type)
                && let Some(path) = entry.get_str("field")
            {
                domains
                    .entry(path.to_owned())
                    .or_default()
                    .push((id, entry));
            }
        }
    }
    for (path, entries) in &domains {
        let values = path_values(&value, path);
        if values.is_empty() {
            continue;
        }
        if entries.len() != 1 {
            return Err(fail(
                path,
                "field value domain must have exactly one owner".to_owned(),
            ));
        }
        let (owner, entry) = entries[0];
        let allowed = entry.get_seq("values");
        for found in values {
            if !allowed.contains(found) {
                return Err(fail(
                    path,
                    format!(
                        "value {} is outside the domain owned by {}",
                        found.to_json(),
                        crates[owner].extension_id
                    ),
                ));
            }
        }
        owners.insert(owner);
    }

    // Every contributor must own some of the vocabulary.
    for &contributor in &condition.contributors {
        if !owners.contains(&contributor) {
            return Err(ProfilerError::at(
                Stage::Validate,
                location.clone(),
                format!(
                    "{} contributes to this Condition but owns none of its vocabulary",
                    crates[contributor].extension_id
                ),
            ));
        }
    }
    Ok(owners)
}

/// Final checks on the built document (stage `validate`):
/// 1. core schema 0.4.0: "the profile does not match the core profile schema: <issues>"
///    (at the call position when the first issue is inside a Condition);
/// 2. duplicate Condition `name`: "condition <n> has duplicate name \"<name>\"" at the call;
/// 3. extension schemas: for each closure crate (of `direct`) and each
///    `extension.spec.schemas[]` entry whose `appliesToKind` is absent or equal to
///    the kind and `appliesToInterfaceType` absent or equal to the interface type,
///    compile `schema` (only local refs) and validate the Condition:
///    "condition <n> (<kind>) does not satisfy <extension id>#schema:<schema id>: <issues>"
///    at the call position. A schema that does not compile is an error naming it.
///
/// `<n>` counts from 1. At most three issues are listed.
pub fn validate_document(
    catalog: &Catalog,
    document: &Value,
    conditions: &[ExtractedCondition],
    direct: &BTreeSet<BindingId>,
) -> Result<()> {
    validate_document_of(&catalog.crates, document, conditions, direct)
}

/// [`validate_document`] over a plain list of crates (indexes are [`BindingId`]s).
pub fn validate_document_of(
    crates: &[BindingCrate],
    document: &Value,
    conditions: &[ExtractedCondition],
    direct: &BTreeSet<BindingId>,
) -> Result<()> {
    let position = |index: usize| conditions.get(index).map(|c| c.pos.to_string());

    // 1. Core schema.
    let core = Validator::bundled(Bundled::Core)?;
    let issues = core.issues(document);
    if !issues.is_empty() {
        let message = format!(
            "the profile does not match the core profile schema: {}",
            summary(&issues)
        );
        let location = condition_index(&issues[0].path).and_then(position);
        return Err(match location {
            Some(location) => ProfilerError::at(Stage::Validate, location, message),
            None => ProfilerError::new(Stage::Validate, message),
        });
    }

    // 2. Duplicate names.
    let profile_conditions = document.get_seq("conditions");
    let mut names = BTreeSet::new();
    for (index, condition) in profile_conditions.iter().enumerate() {
        if let Some(name) = condition.get_str("name")
            && !names.insert(name)
        {
            let message = format!("condition {} has duplicate name \"{name}\"", index + 1);
            return Err(match position(index) {
                Some(location) => ProfilerError::at(Stage::Validate, location, message),
                None => ProfilerError::new(Stage::Validate, message),
            });
        }
    }

    // 3. Extension schemas. Every schema of the closure must compile.
    let closure = closure_of(crates, direct)?;
    let mut compiled: BTreeMap<(BindingId, usize), (String, Validator)> = BTreeMap::new();
    for &id in &closure {
        let binding = &crates[id];
        for (index, entry) in spec_list(binding, "schemas").iter().enumerate() {
            let name = format!(
                "{}#schema:{}",
                binding.extension_id,
                entry.get_str("id").unwrap_or("?")
            );
            let schema = entry.get("schema").ok_or_else(|| {
                ProfilerError::at(
                    Stage::Validate,
                    binding.label.clone(),
                    format!("{name} has no schema"),
                )
            })?;
            let validator = Validator::compile(schema, &name, Stage::Validate)
                .map_err(|e| e.or_location(binding.label.clone()))?;
            compiled.insert((id, index), (name, validator));
        }
    }
    for (index, condition) in profile_conditions.iter().enumerate() {
        let kind = condition.get_str("kind").unwrap_or("");
        let interface_type = condition
            .get("interface")
            .and_then(|i| i.get_str("type"))
            .unwrap_or("");
        for (id, schema_index, _) in applicable_schemas(crates, &closure, kind, interface_type) {
            let Some((name, validator)) = compiled.get(&(id, schema_index)) else {
                continue;
            };
            let issues = validator.issues(condition);
            if !issues.is_empty() {
                let message = format!(
                    "condition {} ({kind}) does not satisfy {name}: {}",
                    index + 1,
                    summary(&issues)
                );
                return Err(match position(index) {
                    Some(location) => ProfilerError::at(Stage::Validate, location, message),
                    None => ProfilerError::new(Stage::Validate, message),
                });
            }
        }
    }
    Ok(())
}

/// The first few issues, described.
fn summary(issues: &[SchemaIssue]) -> String {
    crate::schema::describe(&issues[..issues.len().min(MAX_ISSUES)])
}

/// The Condition index of a JSON pointer such as `/conditions/2/interface`.
fn condition_index(pointer: &str) -> Option<usize> {
    let rest = pointer.strip_prefix("/conditions/")?;
    rest.split('/').next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binding::{Construct, FieldEntry, PathSegment, RootBinding, TypeEntry, ValueRef};
    use crate::source::SourcePos;
    use crate::yaml::Map;
    use serde_json::json;
    use std::path::PathBuf;

    const OWNED: &str = "https://runtimeconditions.io/conformance/owned-kind-interface:1.0.0";
    const SCOPED: &str = "https://runtimeconditions.io/conformance/scoped-domains-collisions:1.0.0";
    const ADDITIVE: &str = "https://runtimeconditions.io/conformance/additive-field:1.0.0";
    const DOCUMENTED: &str = "https://runtimeconditions.io/conformance/documented-extension:1.0.0";
    const SCHEMA_ONLY: &str =
        "https://runtimeconditions.io/conformance/dependency-schema-only-dependency:1.0.0";

    /// A binding crate with the given extension spec, and no declarations.
    fn crate_with(
        name: &str,
        extension_id: &str,
        spec: serde_json::Value,
        root_bindings: Vec<RootBinding>,
        types: Vec<TypeEntry>,
    ) -> BindingCrate {
        BindingCrate {
            package_id: format!("path+file:///x/{name}#{name}@1.0.0"),
            package_name: name.to_owned(),
            lib_name: name.replace('-', "_"),
            version: "1.0.0".to_owned(),
            dir: PathBuf::from(format!("/x/{name}")),
            label: format!("{name}@1.0.0"),
            manifest: Value::Map(Map::new()),
            model: Value::Map(Map::new()),
            extension: Value::from_json(&json!({
                "apiVersion": "runtimeconditions.io/v1alpha1",
                "kind": "RuntimeConditionsExtensionDefinition",
                "metadata": {"id": extension_id, "version": "1.0.0"},
                "spec": spec,
            })),
            extension_id: extension_id.to_owned(),
            extension_version: "1.0.0".to_owned(),
            extension_sha256: String::new(),
            model_sha256: String::new(),
            declarations: Vec::new(),
            imported: Vec::new(),
            root_bindings,
            types: types
                .into_iter()
                .map(|t| (t.native_name.clone(), t))
                .collect(),
            has_json_value: false,
            reexports: Vec::new(),
        }
    }

    /// The conformance crate `testdata/crates/<key>`, with the extension
    /// definition read from its resources.
    fn conformance(key: &str) -> BindingCrate {
        let path = crate::discovery::testkit::fixture(key)
            .join("runtimeconditions")
            .join("runtimeconditions.extension.yaml");
        let text = std::fs::read_to_string(&path).unwrap();
        let extension = crate::yaml::parse(
            &text,
            "extension",
            Stage::Internal,
            &crate::yaml::Limits::NO_ALIASES,
        )
        .unwrap();
        let id = extension
            .get("metadata")
            .and_then(|m| m.get_str("id"))
            .unwrap();
        let spec = extension.get("spec").unwrap().to_json();
        crate_with(
            &format!("rc-conformance-{key}"),
            id,
            spec,
            Vec::new(),
            Vec::new(),
        )
    }

    fn load(keys: &[&str]) -> Vec<BindingCrate> {
        keys.iter().map(|key| conformance(key)).collect()
    }

    fn pos() -> SourcePos {
        SourcePos {
            file: "src/main.rs".to_owned(),
            line: 7,
            column: 5,
        }
    }

    fn condition(
        kind: &str,
        interface_type: &str,
        interface: serde_json::Value,
        fields: serde_json::Value,
        contributors: &[BindingId],
    ) -> ExtractedCondition {
        let as_map = |v: serde_json::Value| match Value::from_json(&v) {
            Value::Map(m) => m,
            _ => Map::new(),
        };
        ExtractedCondition {
            pos: pos(),
            owner: 0,
            declaration: 0,
            kind: kind.to_owned(),
            interface_type: interface_type.to_owned(),
            interface: as_map(interface),
            fields: as_map(fields),
            contributors: contributors.iter().copied().collect(),
            element_positions: Vec::new(),
        }
    }

    #[test]
    fn conformance_crates_carry_their_extension_ids() {
        let crates = load(&["owned-kind-interface", "additive-field"]);
        assert_eq!(crates[0].extension_id, OWNED);
        assert_eq!(crates[1].extension_id, ADDITIVE);
        assert_eq!(crates[1].label, "rc-conformance-additive-field@1.0.0");
    }

    #[test]
    fn closure_follows_dependencies() {
        let crates = load(&["transitive-leaf", "transitive-middle", "transitive-root"]);
        assert_eq!(
            closure_of(&crates, &BTreeSet::from([2])).unwrap(),
            BTreeSet::from([0, 1, 2])
        );
        assert_eq!(
            closure_of(&crates, &BTreeSet::from([1])).unwrap(),
            BTreeSet::from([0, 1])
        );
        assert_eq!(
            closure_of(&crates, &BTreeSet::from([0])).unwrap(),
            BTreeSet::from([0])
        );
    }

    #[test]
    fn closure_reports_missing_suppliers_and_cycles() {
        let crates = load(&["transitive-middle"]);
        let error = closure_of(&crates, &BTreeSet::from([0])).unwrap_err();
        assert_eq!(error.stage, Stage::Validate);
        assert_eq!(
            error.location.as_deref(),
            Some("rc-conformance-transitive-middle@1.0.0")
        );
        assert!(
            error.message.contains("has no binding crate"),
            "{}",
            error.message
        );

        // A missing supplier further down the chain names the crate that needs it.
        let crates = load(&["transitive-root", "transitive-middle"]);
        let error = closure_of(&crates, &BTreeSet::from([0])).unwrap_err();
        assert_eq!(
            error.location.as_deref(),
            Some("rc-conformance-transitive-middle@1.0.0")
        );

        let a = crate_with(
            "a",
            "urn:a",
            json!({"dependencies": ["urn:b"]}),
            vec![],
            vec![],
        );
        let b = crate_with(
            "b",
            "urn:b",
            json!({"dependencies": ["urn:a"]}),
            vec![],
            vec![],
        );
        let error = closure_of(&[a, b], &BTreeSet::from([0])).unwrap_err();
        assert!(error.message.contains("cycle"), "{}", error.message);
    }

    #[test]
    fn vocabulary_adds_owners_of_condition_fields() {
        let crates = load(&["additive-field-base", "additive-field"]);
        let c = condition(
            "service",
            "http",
            json!({"type": "http"}),
            json!({"credential": {"token": "t"}}),
            &[0, 1],
        );
        assert_eq!(
            vocabulary_of(&crates, &[c]).unwrap(),
            BTreeSet::from([0, 1])
        );

        // The owner of the kind is added even when it did not contribute.
        let c = condition(
            "service",
            "http",
            json!({"type": "http"}),
            json!({"credential": {"token": "t"}}),
            &[1],
        );
        assert_eq!(
            vocabulary_of(&crates, &[c]).unwrap(),
            BTreeSet::from([0, 1])
        );
    }

    #[test]
    fn vocabulary_leaves_out_schema_only_dependencies() {
        let crates = load(&[
            "dependency-schema-only-dependency",
            "dependency-schema-only-root",
        ]);
        let c = condition(
            "job",
            "process",
            json!({"type": "process"}),
            json!({"command": "run"}),
            &[1],
        );
        assert_eq!(vocabulary_of(&crates, &[c]).unwrap(), BTreeSet::from([1]));
    }

    #[test]
    fn vocabulary_reports_values_outside_the_domain() {
        let crates = load(&["scoped-domains-collisions"]);
        // The domain of `mode` depends on the interface type.
        let c = condition(
            "service",
            "grpc",
            json!({"type": "grpc"}),
            json!({"mode": "streaming"}),
            &[0],
        );
        assert_eq!(vocabulary_of(&crates, &[c]).unwrap(), BTreeSet::from([0]));
        let c = condition(
            "service",
            "http",
            json!({"type": "http"}),
            json!({"mode": "streaming"}),
            &[0],
        );
        let error = vocabulary_of(&crates, &[c]).unwrap_err();
        assert_eq!(error.location.as_deref(), Some("src/main.rs:7:5"));
        assert_eq!(
            error.message,
            format!("mode: value \"streaming\" is outside the domain owned by {SCOPED}")
        );

        // Dotted paths reach into the interface, and `[]` into every array item.
        let crates = load(&["documented-extension"]);
        let c = condition(
            "api",
            "http",
            json!({"type": "http", "spec": {"format": "other", "uri": "u"}}),
            json!({}),
            &[0],
        );
        let error = vocabulary_of(&crates, &[c]).unwrap_err();
        assert_eq!(
            error.message,
            format!(
                "interface.spec.format: value \"other\" is outside the domain owned by {DOCUMENTED}"
            )
        );
        let c = condition(
            "api",
            "http",
            json!({"type": "http", "operations": [{"method": "GET"}, {"method": "get"}]}),
            json!({}),
            &[0],
        );
        let error = vocabulary_of(&crates, &[c]).unwrap_err();
        assert!(
            error
                .message
                .starts_with("interface.operations[].method: value \"get\""),
            "{}",
            error.message
        );

        // Values must have the same type as an allowed value.
        let c = condition(
            "service",
            "http",
            json!({"type": "http"}),
            json!({"mode": 1}),
            &[0],
        );
        let error = vocabulary_of(&load(&["scoped-domains-collisions"]), &[c]).unwrap_err();
        assert!(
            error.message.starts_with("mode: value 1 is outside"),
            "{}",
            error.message
        );
    }

    #[test]
    fn vocabulary_requires_one_owner_for_kind_type_and_fields() {
        let crates = load(&["owned-kind-interface", "scoped-domains-collisions"]);
        let c = condition("queue", "amqp", json!({"type": "amqp"}), json!({}), &[0]);
        let error = vocabulary_of(&crates, &[c]).unwrap_err();
        assert_eq!(
            error.message,
            "kind: kind \"queue\" must have exactly one vocabulary owner"
        );

        // Two crates in the closure both own the kind.
        let c = condition(
            "service",
            "http",
            json!({"type": "http"}),
            json!({}),
            &[0, 1],
        );
        let error = vocabulary_of(&crates, &[c]).unwrap_err();
        assert_eq!(
            error.message,
            "kind: kind \"service\" must have exactly one vocabulary owner"
        );

        let crates = load(&["owned-kind-interface"]);
        let c = condition("service", "grpc", json!({"type": "grpc"}), json!({}), &[0]);
        let error = vocabulary_of(&crates, &[c]).unwrap_err();
        assert_eq!(
            error.message,
            "interface/type: interface type \"grpc\" must have exactly one vocabulary owner"
        );

        let c = condition(
            "service",
            "http",
            json!({"type": "http", "endpoint": "/v1", "port": 3}),
            json!({"region": "eu-west"}),
            &[0],
        );
        let error = vocabulary_of(&crates, &[c]).unwrap_err();
        assert_eq!(
            error.message,
            "interface/port: interface field \"port\" must have exactly one owner"
        );

        // `base_url` applies to the http interface type only.
        let crates = load(&["scoped-domains-collisions"]);
        let c = condition(
            "service",
            "grpc",
            json!({"type": "grpc"}),
            json!({"base_url": "https://example.com"}),
            &[0],
        );
        let error = vocabulary_of(&crates, &[c]).unwrap_err();
        assert_eq!(
            error.message,
            "base_url: condition field \"base_url\" must have exactly one owner"
        );
    }

    #[test]
    fn vocabulary_skips_core_fields() {
        let crates = load(&["scoped-domains-collisions"]);
        let c = condition(
            "service",
            "http",
            json!({"type": "http"}),
            json!({"name": "main", "optional": true}),
            &[0],
        );
        assert_eq!(vocabulary_of(&crates, &[c]).unwrap(), BTreeSet::from([0]));
    }

    #[test]
    fn vocabulary_rejects_contributors_that_own_nothing() {
        let crates = load(&["additive-field-base", "additive-field"]);
        let c = condition(
            "service",
            "http",
            json!({"type": "http"}),
            json!({}),
            &[0, 1],
        );
        let error = vocabulary_of(&crates, &[c]).unwrap_err();
        assert_eq!(
            error.message,
            format!("{ADDITIVE} contributes to this Condition but owns none of its vocabulary")
        );
    }

    #[test]
    fn vocabulary_falls_back_to_root_bindings_and_schemas() {
        let ty = |name: &str, fields: &[&str]| TypeEntry {
            native_name: name.to_owned(),
            source_name: name.to_owned(),
            construct: Construct::Object,
            fields: fields
                .iter()
                .map(|f| FieldEntry {
                    native_name: f.to_string(),
                    source_name: f.to_string(),
                    required: false,
                    value: ValueRef::Builtin(crate::binding::Builtin::String),
                    synthetic: false,
                })
                .collect(),
            members: Vec::new(),
            element: None,
            variants: Vec::new(),
            underlying: None,
            implements: Vec::new(),
        };
        let rb = |role: Role, path: &str, value_type: &str| RootBinding {
            role,
            declaration_coordinate: "kind:widget".to_owned(),
            scope_kind: "widget".to_owned(),
            scope_interface_type: Some("http".to_owned()),
            source_name: value_type.to_owned(),
            path: vec![PathSegment {
                name: path.to_owned(),
                array: false,
            }],
            value_type: value_type.to_owned(),
            fixed_interface_type: None,
            schema_coordinate: None,
            vocabulary_coordinate: None,
        };
        let owner = crate_with(
            "owner",
            "urn:owner",
            json!({
                "kinds": [{"name": "widget"}],
                "interfaceTypes": [{"name": "http", "targetKind": "widget"}]
            }),
            vec![rb(Role::Interface, "interface", "Http")],
            vec![ty("Http", &["spec"])],
        );
        let extra = crate_with(
            "extra",
            "urn:extra",
            json!({
                "schemas": [{"id": "s", "appliesToKind": "widget",
                    "schema": {"properties": {"timeouts": {}}}}]
            }),
            vec![rb(Role::ConditionField, "retries", "Retries")],
            vec![ty("Retries", &[])],
        );
        let crates = vec![owner, extra];
        let c = condition(
            "widget",
            "http",
            json!({"type": "http", "spec": {}}),
            json!({"retries": 2, "timeouts": 1}),
            &[0, 1],
        );
        assert_eq!(
            vocabulary_of(&crates, &[c]).unwrap(),
            BTreeSet::from([0, 1])
        );
    }

    #[test]
    fn path_values_walks_arrays() {
        let doc = Value::from_json(&json!({
            "interface": {"operations": [{"method": "GET"}, {"path": "/"}, {"method": "PUT"}]}
        }));
        let found = path_values(&doc, "interface.operations[].method");
        assert_eq!(
            found,
            vec![
                &Value::String("GET".to_owned()),
                &Value::String("PUT".to_owned())
            ]
        );
        assert!(path_values(&doc, "interface.engine").is_empty());
        assert_eq!(path_values(&doc, "interface.operations[]").len(), 3);
    }

    #[test]
    fn condition_index_reads_json_pointers() {
        assert_eq!(condition_index("/conditions/2/interface"), Some(2));
        assert_eq!(condition_index("/conditions/10"), Some(10));
        assert_eq!(condition_index("/metadata/name"), None);
        assert_eq!(condition_index(""), None);
    }

    fn document(extension: &str, conditions: serde_json::Value) -> Value {
        Value::from_json(&json!({
            "apiVersion": "runtimeconditions.io/v1alpha1",
            "kind": "RuntimeConditionsProfile",
            "metadata": {"name": "svc"},
            "workload": {"uri": "https://example.com/svc"},
            "extensions": [extension],
            "conditions": conditions,
        }))
    }

    fn service_http() -> ExtractedCondition {
        condition(
            "service",
            "http",
            json!({"type": "http", "endpoint": "/v1"}),
            json!({"region": "eu-west"}),
            &[0],
        )
    }

    #[test]
    fn document_checks_pass_for_a_valid_profile() {
        let crates = load(&["owned-kind-interface"]);
        let doc = document(
            OWNED,
            json!([{"kind": "service", "interface": {"type": "http", "endpoint": "/v1"},
                    "region": "eu-west"}]),
        );
        validate_document_of(&crates, &doc, &[service_http()], &BTreeSet::from([0])).unwrap();
    }

    #[test]
    fn document_checks_report_duplicate_names() {
        let crates = load(&["owned-kind-interface"]);
        let doc = document(
            OWNED,
            json!([
                {"kind": "service", "interface": {"type": "http", "endpoint": "/a"},
                 "region": "eu-west", "name": "a"},
                {"kind": "service", "interface": {"type": "http", "endpoint": "/b"},
                 "region": "eu-west", "name": "a"}
            ]),
        );
        let c = service_http();
        let error =
            validate_document_of(&crates, &doc, &[c.clone(), c], &BTreeSet::from([0])).unwrap_err();
        assert_eq!(error.message, "condition 2 has duplicate name \"a\"");
        assert_eq!(error.location.as_deref(), Some("src/main.rs:7:5"));
    }

    #[test]
    fn document_checks_report_core_schema_failures() {
        let crates = load(&["owned-kind-interface"]);
        let doc = document(OWNED, json!([{"kind": "service"}]));
        let error = validate_document_of(&crates, &doc, &[service_http()], &BTreeSet::from([0]))
            .unwrap_err();
        assert_eq!(error.stage, Stage::Validate);
        assert!(
            error
                .message
                .starts_with("the profile does not match the core profile schema: "),
            "{}",
            error.message
        );
        assert_eq!(error.location.as_deref(), Some("src/main.rs:7:5"));
    }

    #[test]
    fn document_checks_apply_extension_schemas() {
        // scoped-domains-collisions has one schema for http and one for grpc;
        // only the one for the Condition's interface type applies.
        let crates = load(&["scoped-domains-collisions"]);
        let c = condition(
            "service",
            "http",
            json!({"type": "http"}),
            json!({"mode": "proxy"}),
            &[0],
        );
        let good = document(
            SCOPED,
            json!([{"kind": "service", "interface": {"type": "http"}, "mode": "proxy"}]),
        );
        validate_document_of(
            &crates,
            &good,
            std::slice::from_ref(&c),
            &BTreeSet::from([0]),
        )
        .unwrap();

        let bad = document(
            SCOPED,
            json!([{"kind": "service", "interface": {"type": "http"}, "mode": "streaming"}]),
        );
        let error = validate_document_of(&crates, &bad, &[c], &BTreeSet::from([0])).unwrap_err();
        assert!(
            error.message.starts_with(&format!(
                "condition 1 (service) does not satisfy {SCOPED}#schema:service-http: /mode"
            )),
            "{}",
            error.message
        );
        assert_eq!(error.location.as_deref(), Some("src/main.rs:7:5"));
    }

    #[test]
    fn document_checks_apply_schemas_of_dependencies() {
        // The dependency owns no vocabulary, but its schema still limits the
        // length of `command` for every Condition.
        let crates = load(&[
            "dependency-schema-only-dependency",
            "dependency-schema-only-root",
        ]);
        let c = condition(
            "job",
            "process",
            json!({"type": "process"}),
            json!({"command": "run"}),
            &[1],
        );
        let good = document(
            "https://runtimeconditions.io/conformance/dependency-schema-only-root:1.0.0",
            json!([{"kind": "job", "interface": {"type": "process"}, "command": "run"}]),
        );
        validate_document_of(
            &crates,
            &good,
            std::slice::from_ref(&c),
            &BTreeSet::from([1]),
        )
        .unwrap();

        let bad = document(
            "https://runtimeconditions.io/conformance/dependency-schema-only-root:1.0.0",
            json!([{"kind": "job", "interface": {"type": "process"}, "command": "too-long"}]),
        );
        let error = validate_document_of(&crates, &bad, &[c], &BTreeSet::from([1])).unwrap_err();
        assert!(
            error.message.starts_with(&format!(
                "condition 1 (job) does not satisfy {SCHEMA_ONLY}#schema:command-limit: /command"
            )),
            "{}",
            error.message
        );
    }
}
