//! Semantic digests of binding models and extension definitions.

use crate::canonical::{canonical_json, canonical_sha256};
use crate::error::{ProfilerError, Result, Stage};
use crate::schema::{Bundled, bundled_document, escape_pointer};
use crate::yaml::{Map, Value};

/// How many nested `oneOf` checks one value may go through. Real schemas use
/// a handful; the cap stops a schema whose `oneOf` refers back to itself.
const MAX_MATCH_DEPTH: usize = 64;

/// The binding model digest: sha256 of the RFC 8785 form of the model with
/// `metadata.semanticSha256` removed (every other key, including
/// `metadata.normalizer`, stays).
pub fn model_digest(model: &Value) -> String {
    let mut copy = model.clone();
    if let Value::Map(root) = &mut copy
        && let Some(Value::Map(metadata)) = root.get_mut("metadata")
    {
        metadata.remove("semanticSha256");
    }
    canonical_sha256(&copy)
}

/// The extension definition digest: sha256 of the RFC 8785 form of
/// [`normalize`]`(extension, extension-semantic schema)`.
/// Returns lowercase hex. Errors use stage `bindings` without a location;
/// the caller adds one with [`crate::error::ProfilerError::or_location`].
/// (A broken bundled schema is reported with stage `schema`.)
pub fn extension_digest(extension: &Value) -> Result<String> {
    let schema = bundled_document(Bundled::ExtensionSemantic)?;
    if extension.as_map().is_none() {
        return Err(failure("the extension definition must be a mapping", ""));
    }
    let normalized = normalize(extension, schema, schema)?;
    Ok(canonical_sha256(&normalized))
}

/// Normalizes `value` by walking `schema` (with `root` for local refs):
/// - `$ref` must be `#` or `#/<JSON Pointer>` into `root` (in practice
///   `#/$defs/<name>`); it is followed, and a ref seen twice in one chain is
///   an error;
/// - `oneOf`: exactly one branch must match (a branch matches when its
///   `const`, if any, equals the value and its `type`, if any, includes the
///   value's type, where an integer also matches "number"; a branch that has
///   its own `oneOf` matches when exactly one of its branches does); continue
///   with it ("semantic schema has ambiguous oneOf branch" otherwise);
/// - map: each key uses `properties[key]`, else `additionalProperties` when that
///   is a schema object; no rule is an error ("semantic schema has no rule for \"k\"");
/// - array: `x-runtimeconditions-ordering` must be `set` or `source` and `items`
///   must be a schema; items are normalized; `set` arrays are sorted by their
///   RFC 8785 bytes (equal items keep their order);
/// - scalars are kept.
///
/// Error messages end with ` at <JSON Pointer>` naming the value that failed.
pub fn normalize(value: &Value, schema: &Value, root: &Value) -> Result<Value> {
    normalize_at(value, schema, root, &mut String::new())
}

fn failure(message: &str, pointer: &str) -> ProfilerError {
    let at = if pointer.is_empty() { "/" } else { pointer };
    ProfilerError::new(Stage::Bindings, format!("{message} at {at}"))
}

fn normalize_at(
    value: &Value,
    schema: &Value,
    root: &Value,
    pointer: &mut String,
) -> Result<Value> {
    let selected = select(value, schema, root).map_err(|message| failure(&message, pointer))?;
    match value {
        Value::Map(map) => {
            let properties = selected.get("properties").and_then(Value::as_map);
            let additional = selected
                .get("additionalProperties")
                .filter(|schema| schema.as_map().is_some());
            let mut result = Map::new();
            for (key, item) in map.iter() {
                let rule = properties
                    .and_then(|properties| properties.get(key))
                    .filter(|schema| schema.as_map().is_some())
                    .or(additional);
                let Some(rule) = rule else {
                    return Err(failure(
                        &format!("semantic schema has no rule for \"{key}\""),
                        pointer,
                    ));
                };
                let length = pointer.len();
                pointer.push('/');
                pointer.push_str(&escape_pointer(key));
                let normalized = normalize_at(item, rule, root, pointer)?;
                pointer.truncate(length);
                result.push_new(key.clone(), normalized);
            }
            Ok(Value::Map(result))
        }
        Value::Seq(items) => {
            let ordering = selected.get_str("x-runtimeconditions-ordering");
            if !matches!(ordering, Some("set" | "source")) {
                return Err(failure(
                    "semantic array schema has no valid ordering annotation",
                    pointer,
                ));
            }
            let Some(item_schema) = selected.get("items").filter(|s| s.as_map().is_some()) else {
                return Err(failure("semantic array schema has no item schema", pointer));
            };
            let mut result = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                let length = pointer.len();
                pointer.push_str(&format!("/{index}"));
                result.push(normalize_at(item, item_schema, root, pointer)?);
                pointer.truncate(length);
            }
            if ordering == Some("set") {
                let mut keyed: Vec<(Vec<u8>, Value)> = result
                    .into_iter()
                    .map(|item| (canonical_json(&item), item))
                    .collect();
                keyed.sort_by(|a, b| a.0.cmp(&b.0));
                result = keyed.into_iter().map(|(_, item)| item).collect();
            }
            Ok(Value::Seq(result))
        }
        scalar => Ok(scalar.clone()),
    }
}

/// Follows `$ref`s from `schema` until a schema without one.
fn dereference<'s>(schema: &'s Value, root: &'s Value) -> std::result::Result<&'s Value, String> {
    let mut current = schema;
    let mut seen: Vec<&str> = Vec::new();
    while let Some(reference) = current.get_str("$ref") {
        if seen.contains(&reference) {
            return Err(format!(
                "semantic schema has a reference cycle at \"{reference}\""
            ));
        }
        seen.push(reference);
        current = resolve_local(root, reference)
            .ok_or_else(|| format!("semantic schema reference \"{reference}\" does not resolve"))?;
    }
    Ok(current)
}

/// Resolves `#` or `#/<pointer>` inside `root`; the target must be a map.
fn resolve_local<'s>(root: &'s Value, reference: &str) -> Option<&'s Value> {
    let mut current = root;
    if reference != "#" {
        for raw in reference.strip_prefix("#/")?.split('/') {
            let token = raw.replace("~1", "/").replace("~0", "~");
            current = current.as_map()?.get(&token)?;
        }
    }
    current.as_map().map(|_| current)
}

/// The schema that applies to `value`: `schema` itself, or the one `oneOf`
/// branch that matches.
fn select<'s>(
    value: &Value,
    schema: &'s Value,
    root: &'s Value,
) -> std::result::Result<&'s Value, String> {
    let selected = dereference(schema, root)?;
    let Some(branches) = selected.get("oneOf").and_then(Value::as_seq) else {
        return Ok(selected);
    };
    let mut found = None;
    let mut count = 0;
    for branch in branches.iter().filter(|b| b.as_map().is_some()) {
        let resolved = dereference(branch, root)?;
        if matches(value, resolved, root, 0) {
            count += 1;
            found = Some(resolved);
        }
    }
    match (count, found) {
        (1, Some(branch)) => Ok(branch),
        _ => Err("semantic schema has ambiguous oneOf branch".to_owned()),
    }
}

/// True when `value` fits `schema` by `oneOf`, `const` and `type` alone.
fn matches(value: &Value, schema: &Value, root: &Value, depth: usize) -> bool {
    if depth > MAX_MATCH_DEPTH {
        return false;
    }
    let Ok(resolved) = dereference(schema, root) else {
        return false;
    };
    if let Some(branches) = resolved.get("oneOf").and_then(Value::as_seq) {
        let count = branches
            .iter()
            .filter(|b| b.as_map().is_some() && matches(value, b, root, depth + 1))
            .count();
        return count == 1;
    }
    if let Some(constant) = resolved.get("const")
        && canonical_json(constant) != canonical_json(value)
    {
        return false;
    }
    let actual = value.type_name();
    let fits = |expected: &str| expected == actual || (expected == "number" && actual == "integer");
    match resolved.get("type") {
        Some(Value::String(expected)) => fits(expected),
        Some(Value::Seq(list)) => {
            let names: Vec<&str> = list.iter().filter_map(Value::as_str).collect();
            names.is_empty() || names.into_iter().any(fits)
        }
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::yaml::{Limits, parse};
    use std::path::{Path, PathBuf};

    fn yaml(text: &str) -> Value {
        parse(text, "t", Stage::Bindings, &Limits::DEFAULT).unwrap()
    }

    const SCHEMA: &str = "\
type: object
properties:
  tags: {type: array, x-runtimeconditions-ordering: set, items: {type: string}}
  steps: {type: array, x-runtimeconditions-ordering: source, items: {$ref: '#/$defs/step'}}
  any: {$ref: '#/$defs/value'}
  loop: {$ref: '#/$defs/a'}
$defs:
  step:
    type: object
    additionalProperties: {type: string}
  value:
    oneOf:
      - {type: string}
      - {type: number}
      - {type: array, x-runtimeconditions-ordering: set, items: {$ref: '#/$defs/value'}}
  a: {$ref: '#/$defs/b'}
  b: {$ref: '#/$defs/a'}
";

    fn run(text: &str) -> Result<Value> {
        let schema = yaml(SCHEMA);
        normalize(&yaml(text), &schema, &schema)
    }

    #[test]
    fn sets_are_sorted_and_sources_kept() {
        let value =
            run("tags: [b, a, c]\nsteps: [{z: '2'}, {a: '1'}]\nany: [3, x, 1.5, 2]\n").unwrap();
        assert_eq!(
            crate::canonical::json_text(&value, false),
            "{\"tags\":[\"a\",\"b\",\"c\"],\"steps\":[{\"z\":\"2\"},{\"a\":\"1\"}],\"any\":[\"x\",1.5,2,3]}"
        );
    }

    #[test]
    fn schema_gaps_are_errors() {
        let error = run("other: 1\n").unwrap_err();
        assert_eq!(error.stage, Stage::Bindings);
        assert_eq!(error.location, None);
        assert_eq!(
            error.message,
            "semantic schema has no rule for \"other\" at /"
        );
        assert_eq!(
            run("any: [true]\n").unwrap_err().message,
            "semantic schema has ambiguous oneOf branch at /any/0"
        );
        assert!(
            run("loop: 1\n")
                .unwrap_err()
                .message
                .starts_with("semantic schema has a reference cycle")
        );
        let schema = yaml("properties: {x: {type: array}}\n");
        assert_eq!(
            normalize(&yaml("x: [1]"), &schema, &schema)
                .unwrap_err()
                .message,
            "semantic array schema has no valid ordering annotation at /x"
        );
    }

    #[test]
    fn integer_matches_number_and_const_selects() {
        let schema = yaml(
            "oneOf:\n  - {const: a, type: string, properties: {}}\n  - {type: [number, 'null']}\n",
        );
        assert_eq!(
            normalize(&Value::Int(3), &schema, &schema).unwrap(),
            Value::Int(3)
        );
        assert_eq!(
            normalize(&Value::Null, &schema, &schema).unwrap(),
            Value::Null
        );
        assert!(normalize(&Value::String("b".into()), &schema, &schema).is_err());
    }

    #[test]
    fn model_digest_drops_only_its_own_field() {
        let a = yaml("metadata: {semanticSha256: x, normalizer: {name: n}}\nb: 1\n");
        let b = yaml("b: 1\nmetadata: {normalizer: {name: n}}\n");
        assert_eq!(model_digest(&a), model_digest(&b));
        let c = yaml("b: 1\nmetadata: {normalizer: {name: m}}\n");
        assert_ne!(model_digest(&a), model_digest(&c));
    }

    #[test]
    fn whole_numbers_written_as_floats_hash_as_integers() {
        // A generated model writes 1048576 as `1.048576e+06`; its digest must
        // treat it as the number 1048576.
        let float = yaml("metadata: {}\nmaximum: 1.048576e+06\n");
        let int = yaml("metadata: {}\nmaximum: 1048576\n");
        assert_eq!(model_digest(&float), model_digest(&int));
    }

    /// Directories holding generated binding crates: `testdata/crates/<key>`
    /// in this repository, and `RC_TEST_BINDINGS/<key>` or
    /// `RC_TEST_BINDINGS/<key>/rust` when that variable is set.
    fn crate_dirs() -> Vec<PathBuf> {
        let mut roots = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/crates")];
        if let Some(extra) = std::env::var_os("RC_TEST_BINDINGS") {
            roots.push(PathBuf::from(extra));
        }
        let mut dirs = Vec::new();
        for root in roots {
            let Ok(entries) = std::fs::read_dir(&root) else {
                continue;
            };
            for entry in entries.flatten() {
                for dir in [entry.path(), entry.path().join("rust")] {
                    if dir.join("runtimeconditions").is_dir() {
                        dirs.push(dir);
                    }
                }
            }
        }
        dirs.sort();
        dirs
    }

    #[test]
    fn digests_of_generated_crates_match_their_manifests() {
        let dirs = crate_dirs();
        if dirs.is_empty() {
            eprintln!("no generated binding crates found; set RC_TEST_BINDINGS to check more");
            return;
        }
        for dir in &dirs {
            let resources = dir.join("runtimeconditions");
            let load = |name: &str, limits: &Limits| {
                crate::yaml::load(&resources.join(name), name, Stage::Bindings, limits)
                    .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
            };
            let manifest = load("runtimeconditions.bindings.yaml", &Limits::NO_ALIASES);
            let model = load("runtimeconditions.binding-model.yaml", &Limits::NO_ALIASES);
            let extension = load("runtimeconditions.extension.yaml", &Limits::DEFAULT);
            let model_sha = model_digest(&model);
            assert_eq!(
                Some(model_sha.as_str()),
                model
                    .get("metadata")
                    .and_then(|m| m.get_str("semanticSha256")),
                "{}",
                dir.display()
            );
            assert_eq!(
                manifest
                    .get("model")
                    .and_then(|m| m.get_str("semanticSha256")),
                Some(model_sha.as_str()),
                "{}",
                dir.display()
            );
            let extension_sha = extension_digest(&extension).unwrap();
            assert_eq!(
                manifest
                    .get("extension")
                    .and_then(|m| m.get_str("semanticSha256")),
                Some(extension_sha.as_str()),
                "{}",
                dir.display()
            );
            assert_eq!(
                model
                    .get("rootExtension")
                    .and_then(|m| m.get_str("semanticSha256")),
                Some(extension_sha.as_str()),
                "{}",
                dir.display()
            );
            assert!(
                crate::schema::is_pinned_core(model.get("coreProfileSchema").unwrap()),
                "{}",
                dir.display()
            );
        }
        eprintln!("checked {} generated binding crates", dirs.len());
    }
}
