//! One verified binding crate: its manifest, model and extension definition,
//! checked against each other and against cargo's package data, plus indexes
//! the extractor uses.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::cargo::{Package, PackageId};
use crate::discovery::{EXTENSION_FILE, MANIFEST_FILE, MODEL_FILE, RESOURCE_DIR, Resources};
use crate::error::{ProfilerError, Result, Stage};
use crate::schema::{self, Bundled, Validator};
use crate::semantic;
use crate::yaml::Value;

/// A binding crate that passed every per-crate check.
#[derive(Clone, Debug, PartialEq)]
pub struct BindingCrate {
    pub package_id: PackageId,
    /// Cargo package name, equal to `manifest.package.coordinate`.
    pub package_name: String,
    /// Library name, equal to `manifest.package.name`.
    pub lib_name: String,
    /// Cargo package version, equal to `manifest.package.version`.
    pub version: String,
    /// The package directory.
    pub dir: PathBuf,
    /// `<name>@<version>`, used as the location of errors about this crate.
    pub label: String,

    pub manifest: Value,
    pub model: Value,
    pub extension: Value,

    /// `model.rootExtension.id`.
    pub extension_id: String,
    /// `model.rootExtension.version`.
    pub extension_version: String,
    /// The recomputed extension digest (equal to `model.rootExtension.semanticSha256`).
    pub extension_sha256: String,
    /// The recomputed model digest.
    pub model_sha256: String,

    /// `manifest.declarations`, in manifest order.
    pub declarations: Vec<Declaration>,
    /// `manifest.importedMarkerContracts`, in manifest order.
    pub imported: Vec<ImportedContract>,
    /// `manifest.rootBindings`, in manifest order.
    pub root_bindings: Vec<RootBinding>,
    /// `manifest.types`, by nativeName.
    pub types: BTreeMap<String, TypeEntry>,
    /// True when some reference in the manifest uses `builtin: JsonValue`,
    /// so the crate defines `pub enum JsonValue`.
    pub has_json_value: bool,
    /// Every `pub use <crate>::<name>;` in `src/bindings.rs`, in source order.
    /// The catalog checks them against the resolved imported contracts.
    pub reexports: Vec<Reexport>,
}

/// One `pub use <crate>::<name>;` line of `src/bindings.rs`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reexport {
    /// The extern crate name (a dependency's lib name).
    pub krate: String,
    pub name: String,
}

/// A declaration function the crate defines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Declaration {
    /// `modelRef.coordinate`, for example `kind:api`.
    pub coordinate: String,
    /// Extension id that owns the kind.
    pub owner: String,
    /// The kind name, for example `api`. Becomes the Condition `kind`.
    pub source_name: String,
    /// Function name, for example `api`.
    pub function: String,
    /// Marker trait, for example `ApiField`.
    pub marker_interface: String,
    /// Marker method, for example `rc_marker_79b12c78ec719300`.
    pub marker_method: String,
}

/// A declaration the crate re-exports from a dependency (`pub use dep::f; pub use dep::FField;`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportedContract {
    pub coordinate: String,
    pub owner: String,
    pub source_name: String,
    pub marker_interface: String,
    pub marker_method: String,
    /// Cargo package name of the dependency it comes from.
    pub provider_package: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    Interface,
    ConditionField,
    SchemaField,
}

/// Connects a generated type to a place in a Condition of one kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RootBinding {
    pub role: Role,
    /// Equal to a declaration or imported contract `coordinate`.
    pub declaration_coordinate: String,
    /// `scope.kind`: the declaration `source_name` this binding belongs to.
    pub scope_kind: String,
    /// `scope.interfaceType`, when the binding applies to one interface only.
    pub scope_interface_type: Option<String>,
    pub source_name: String,
    /// Where the value goes in the Condition. For `Interface` it is exactly `[interface]`.
    pub path: Vec<PathSegment>,
    /// The generated type (`value.type`). Root bindings never use builtins.
    pub value_type: String,
    pub fixed_interface_type: Option<String>,
    pub schema_coordinate: Option<String>,
    pub vocabulary_coordinate: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathSegment {
    pub name: String,
    pub array: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Construct {
    /// A closed string domain: a Rust enum with unit members.
    Scalar,
    /// A struct with named `pub` fields.
    Object,
    /// A newtype over `Vec<T>`.
    Collection,
    /// A newtype over `BTreeMap<String, T>`.
    Map,
    /// An enum with `Variant<n>(T)` members, n starting at 1, in `variants` order.
    Union,
    /// Any JSON value.
    Any,
    /// A struct with one synthetic field (Rust: `pub value: T`); it stands for that value.
    Wrapper,
}

/// One entry of `manifest.types`.
#[derive(Clone, Debug, PartialEq)]
pub struct TypeEntry {
    pub native_name: String,
    pub source_name: String,
    pub construct: Construct,
    /// Object and wrapper fields, in manifest order.
    pub fields: Vec<FieldEntry>,
    /// Scalar members, in manifest order.
    pub members: Vec<MemberEntry>,
    /// Collection item or map value.
    pub element: Option<ValueRef>,
    /// Union alternatives; `variants[n-1]` is `Variant<n>`.
    pub variants: Vec<ValueRef>,
    /// `underlying` of a scalar, when given.
    pub underlying: Option<String>,
    pub implements: Vec<Implements>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldEntry {
    /// Rust field name as written in the manifest (it may be a raw identifier
    /// such as `r#type`; compare with the `r#` prefix removed).
    pub native_name: String,
    /// The key written to the profile.
    pub source_name: String,
    /// `false` means the Rust field is `Option<T>`.
    pub required: bool,
    pub value: ValueRef,
    pub synthetic: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MemberEntry {
    /// The Rust enum member, for example `Direct`.
    pub native_name: String,
    /// The value written to the profile, for example `direct`.
    pub value: Value,
}

/// A reference to a generated type of the same crate or to a builtin.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ValueRef {
    Type(String),
    Builtin(Builtin),
}

/// Rust builtins the manifest can name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Builtin {
    /// `String`
    String,
    /// `bool`
    Bool,
    /// `i64`
    I64,
    /// `f64`
    F64,
    /// `()`
    Unit,
    /// The crate's own `JsonValue` enum.
    JsonValue,
}

impl Builtin {
    /// Maps the manifest `builtin` value. Only the Rust names are accepted:
    /// `String`, `bool`, `i64`, `f64`, `()`, `JsonValue`.
    pub fn from_manifest(name: &str) -> Option<Builtin> {
        match name {
            "String" => Some(Builtin::String),
            "bool" => Some(Builtin::Bool),
            "i64" => Some(Builtin::I64),
            "f64" => Some(Builtin::F64),
            "()" => Some(Builtin::Unit),
            "JsonValue" => Some(Builtin::JsonValue),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Implements {
    pub declaration_coordinate: String,
    pub marker_method: String,
}

impl TypeEntry {
    /// The field with this Rust name (raw-identifier prefixes ignored on both sides).
    pub fn field(&self, native_name: &str) -> Option<&FieldEntry> {
        let want = native_name.strip_prefix("r#").unwrap_or(native_name);
        self.fields
            .iter()
            .find(|f| f.native_name.strip_prefix("r#").unwrap_or(&f.native_name) == want)
    }

    pub fn member(&self, native_name: &str) -> Option<&MemberEntry> {
        self.members.iter().find(|m| m.native_name == native_name)
    }

    /// True when this type takes part in the declaration with this
    /// coordinate and marker method.
    pub fn implements(&self, coordinate: &str, marker_method: &str) -> bool {
        self.implements
            .iter()
            .any(|i| i.declaration_coordinate == coordinate && i.marker_method == marker_method)
    }
}

impl BindingCrate {
    pub fn declaration_by_function(&self, function: &str) -> Option<(usize, &Declaration)> {
        self.declarations
            .iter()
            .enumerate()
            .find(|(_, d)| d.function == function)
    }

    pub fn type_entry(&self, native_name: &str) -> Option<&TypeEntry> {
        self.types.get(native_name)
    }
}

/// Checks one crate and builds its indexes (stage `bindings`, location
/// `<name>@<version>` unless a more exact one is known). Order:
/// 1. schema-validate the manifest (binding-manifest) , the model (binding-model)
///    and the extension (extension-semantic);
/// 2. `model.coreProfileSchema` must satisfy [`crate::schema::is_pinned_core`];
/// 3. identity: `package.language == rust`, `coordinate == package.name`,
///    `name ==` lib target name (a lib target must exist and its src_path must be
///    `<dir>/src/lib.rs`), `version == package.version`, and
///    `minimumRustVersion ==` cargo `rust_version` when cargo reports one;
/// 4. model digest: recomputed == `model.metadata.semanticSha256` ==
///    `manifest.model.semanticSha256`; `manifest.model.apiVersion == model.apiVersion`;
/// 5. extension digest: recomputed; `{id: extension.metadata.id, version:
///    extension.metadata.version, semanticSha256}` == `model.rootExtension`;
///    `manifest.extension == {id, semanticSha256}` of the same; `model.extensions[]`
///    has exactly one entry with the root id, with equal version and digest;
/// 6. manifest graph: declaration functions, marker traits and type native
///    names unique and not overlapping; every `ValueRef::Type` names an entry in
///    `types`; every builtin is a Rust builtin; every root binding names a type
///    whose `implements` has its declarationCoordinate and the marker method of the
///    declaration or imported contract with that coordinate; every declaration
///    `owner` equals the root extension id; every rootBinding/implements coordinate
///    matches a declaration or imported contract of this manifest;
/// 7. symbols: [`check_symbols`].
pub fn verify(package: &Package, resources: Resources) -> Result<BindingCrate> {
    let Resources {
        label,
        manifest,
        model,
        extension,
        lib_rs,
        bindings_rs,
    } = resources;
    let fail = |message: String| ProfilerError::at(Stage::Bindings, &label, message);

    // 1. Schemas.
    check_schema(&label, &manifest, Bundled::BindingManifest, MANIFEST_FILE)?;
    check_schema(&label, &model, Bundled::BindingModel, MODEL_FILE)?;
    check_schema(
        &label,
        &extension,
        Bundled::ExtensionSemantic,
        EXTENSION_FILE,
    )?;

    // 2. Core profile schema pin.
    if !model
        .get("coreProfileSchema")
        .is_some_and(schema::is_pinned_core)
    {
        return Err(fail(format!(
            "{RESOURCE_DIR}/{MODEL_FILE} was generated for a core profile schema other than {}",
            schema::CORE_VERSION
        )));
    }

    // 3. Identity against cargo.
    let identity = manifest.get("package").unwrap_or(&Value::Null);
    let language = text(identity, "language");
    if language != "rust" {
        return Err(fail(format!(
            "the binding manifest is for the language \"{language}\", not rust"
        )));
    }
    let coordinate = text(identity, "coordinate");
    if coordinate != package.name {
        return Err(fail(format!(
            "the binding manifest names the crate \"{coordinate}\", but cargo reports the package \"{}\"",
            package.name
        )));
    }
    let Some(lib) = package.lib_target() else {
        return Err(fail("the package has no library target".to_owned()));
    };
    let lib_name = text(identity, "name");
    if lib_name != lib.name {
        return Err(fail(format!(
            "the binding manifest names the library \"{lib_name}\", but cargo reports the library \"{}\"",
            lib.name
        )));
    }
    if !same_path(&lib.src_path, &package.dir().join("src").join("lib.rs")) {
        return Err(fail(format!(
            "the library target must be src/lib.rs, but cargo reports {}",
            lib.src_path.display()
        )));
    }
    let version = text(identity, "version");
    if version != package.version {
        return Err(fail(format!(
            "the binding manifest has the version \"{version}\", but cargo reports the version \"{}\"",
            package.version
        )));
    }
    if let Some(cargo_rust) = &package.rust_version {
        let manifest_rust = text(identity, "minimumRustVersion");
        if manifest_rust != cargo_rust {
            return Err(fail(format!(
                "the binding manifest has the minimum Rust version \"{manifest_rust}\", but cargo reports rust-version \"{cargo_rust}\""
            )));
        }
    }

    // 4. Model digest.
    let model_sha256 = semantic::model_digest(&model);
    let model_meta = model.get("metadata").unwrap_or(&Value::Null);
    let recorded = text(model_meta, "semanticSha256");
    if recorded != model_sha256 {
        return Err(fail(format!(
            "{RESOURCE_DIR}/{MODEL_FILE} records the digest {recorded}, but its content gives {model_sha256}"
        )));
    }
    let manifest_model = manifest.get("model").unwrap_or(&Value::Null);
    let named = text(manifest_model, "semanticSha256");
    if named != model_sha256 {
        return Err(fail(format!(
            "the binding manifest names the model digest {named}, but the model has {model_sha256}"
        )));
    }
    if text(manifest_model, "apiVersion") != text(&model, "apiVersion") {
        return Err(fail(format!(
            "the binding manifest names the model apiVersion \"{}\", but the model has \"{}\"",
            text(manifest_model, "apiVersion"),
            text(&model, "apiVersion")
        )));
    }

    // 5. Extension digest and identity.
    let extension_sha256 = semantic::extension_digest(&extension)
        .map_err(|e| e.or_location(format!("{label}/{RESOURCE_DIR}/{EXTENSION_FILE}")))?;
    let ext_meta = extension.get("metadata").unwrap_or(&Value::Null);
    let extension_id = text(ext_meta, "id").to_owned();
    let extension_version = text(ext_meta, "version").to_owned();
    let root = model.get("rootExtension").unwrap_or(&Value::Null);
    if text(root, "id") != extension_id
        || text(root, "version") != extension_version
        || text(root, "semanticSha256") != extension_sha256
    {
        return Err(fail(format!(
            "the model root extension {} {} ({}) does not match the extension definition {extension_id} {extension_version} ({extension_sha256})",
            text(root, "id"),
            text(root, "version"),
            text(root, "semanticSha256")
        )));
    }
    let manifest_ext = manifest.get("extension").unwrap_or(&Value::Null);
    if text(manifest_ext, "id") != extension_id
        || text(manifest_ext, "semanticSha256") != extension_sha256
        || manifest_ext
            .get_str("version")
            .is_some_and(|v| v != extension_version)
    {
        return Err(fail(format!(
            "the binding manifest names the extension {} ({}), but the extension definition is {extension_id} ({extension_sha256})",
            text(manifest_ext, "id"),
            text(manifest_ext, "semanticSha256")
        )));
    }
    let root_entries: Vec<&Value> = model
        .get_seq("extensions")
        .iter()
        .filter(|e| e.get_str("id") == Some(extension_id.as_str()))
        .collect();
    match root_entries.as_slice() {
        [entry]
            if text(entry, "version") == extension_version
                && text(entry, "semanticSha256") == extension_sha256 => {}
        [_] => {
            return Err(fail(format!(
                "the model lists the root extension {extension_id} with a different version or digest"
            )));
        }
        _ => {
            return Err(fail(format!(
                "the model must list the root extension {extension_id} exactly once in extensions, found {}",
                root_entries.len()
            )));
        }
    }

    // 6. Manifest graph.
    let parsed = ParsedManifest::read(&manifest).map_err(fail)?;
    parsed.check(&extension_id).map_err(fail)?;
    let ParsedManifest {
        declarations,
        imported,
        root_bindings,
        types,
        has_json_value,
    } = parsed;

    let mut binding = BindingCrate {
        package_id: package.id.clone(),
        package_name: package.name.clone(),
        lib_name: lib.name.clone(),
        version: package.version.clone(),
        dir: package.dir().to_path_buf(),
        label: label.clone(),
        manifest,
        model,
        extension,
        extension_id,
        extension_version,
        extension_sha256,
        model_sha256,
        declarations,
        imported,
        root_bindings,
        types,
        has_json_value,
        reexports: Vec::new(),
    };

    // 7. Symbols.
    binding.reexports = check_symbols(&binding, &lib_rs, &bindings_rs)?;
    Ok(binding)
}

fn check_schema(label: &str, value: &Value, which: Bundled, file: &str) -> Result<()> {
    let issues = Validator::bundled(which)?.issues(value);
    if issues.is_empty() {
        return Ok(());
    }
    Err(ProfilerError::at(
        Stage::Bindings,
        label,
        format!(
            "{RESOURCE_DIR}/{file} does not match its schema: {}",
            schema::describe(&issues[..issues.len().min(3)])
        ),
    ))
}

/// A string field, or "" when absent (the schemas make the fields used here required).
fn text<'v>(value: &'v Value, key: &str) -> &'v str {
    value.get_str(key).unwrap_or("")
}

fn same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// The manifest lists, read into typed form.
struct ParsedManifest {
    declarations: Vec<Declaration>,
    imported: Vec<ImportedContract>,
    root_bindings: Vec<RootBinding>,
    types: BTreeMap<String, TypeEntry>,
    has_json_value: bool,
}

type Plain<T> = std::result::Result<T, String>;

fn need<'v>(value: &'v Value, key: &str, what: &str) -> Plain<&'v str> {
    value
        .get_str(key)
        .ok_or_else(|| format!("the binding manifest has {what} without a string {key}"))
}

fn model_coordinate(value: &Value, what: &str) -> Plain<String> {
    value
        .get("modelRef")
        .and_then(|r| r.get_str("coordinate"))
        .map(str::to_owned)
        .ok_or_else(|| format!("the binding manifest has {what} without modelRef.coordinate"))
}

impl ParsedManifest {
    fn read(manifest: &Value) -> Plain<ParsedManifest> {
        let mut has_json_value = false;
        let mut value_ref = |value: Option<&Value>, what: &str| -> Plain<ValueRef> {
            let value = value.ok_or_else(|| format!("{what} has no value"))?;
            if value.get("pointer").is_some() || value.get("nullable").is_some() {
                return Err(format!(
                    "{what} uses pointer or nullable, which Rust bindings never use"
                ));
            }
            match (value.get_str("type"), value.get_str("builtin")) {
                (Some(name), None) => Ok(ValueRef::Type(name.to_owned())),
                (None, Some(name)) => {
                    let builtin = Builtin::from_manifest(name).ok_or_else(|| {
                        format!("{what} uses the builtin \"{name}\", which is not a Rust builtin")
                    })?;
                    if builtin == Builtin::JsonValue {
                        has_json_value = true;
                    }
                    Ok(ValueRef::Builtin(builtin))
                }
                _ => Err(format!("{what} must name exactly one type or builtin")),
            }
        };

        let mut declarations = Vec::new();
        for d in manifest.get_seq("declarations") {
            let what = "a declaration";
            declarations.push(Declaration {
                coordinate: model_coordinate(d, what)?,
                owner: need(d, "owner", what)?.to_owned(),
                source_name: need(d, "sourceName", what)?.to_owned(),
                function: need(d, "function", what)?.to_owned(),
                marker_interface: need(d, "markerInterface", what)?.to_owned(),
                marker_method: need(d, "markerMethod", what)?.to_owned(),
            });
        }

        let mut imported = Vec::new();
        for c in manifest.get_seq("importedMarkerContracts") {
            let what = "an imported marker contract";
            imported.push(ImportedContract {
                coordinate: model_coordinate(c, what)?,
                owner: need(c, "owner", what)?.to_owned(),
                source_name: need(c, "sourceName", what)?.to_owned(),
                marker_interface: need(c, "markerInterface", what)?.to_owned(),
                marker_method: need(c, "markerMethod", what)?.to_owned(),
                provider_package: need(c, "providerPackage", what)?.to_owned(),
            });
        }

        let mut root_bindings = Vec::new();
        for b in manifest.get_seq("rootBindings") {
            let what = "a root binding";
            let role = match need(b, "role", what)? {
                "interface" => Role::Interface,
                "condition-field" => Role::ConditionField,
                "schema-field" => Role::SchemaField,
                other => return Err(format!("a root binding has the unknown role \"{other}\"")),
            };
            let source_name = need(b, "sourceName", what)?.to_owned();
            let what = format!("the root binding {source_name}");
            let scope = b.get("scope").unwrap_or(&Value::Null);
            let path = b
                .get_seq("path")
                .iter()
                .map(|segment| {
                    Ok(PathSegment {
                        name: need(segment, "name", "a root binding path segment")?.to_owned(),
                        array: segment.get("array").and_then(Value::as_bool) == Some(true),
                    })
                })
                .collect::<Plain<Vec<_>>>()?;
            let value_type = match value_ref(b.get("value"), &what)? {
                ValueRef::Type(name) => name,
                ValueRef::Builtin(_) => {
                    return Err(format!(
                        "{what} binds a builtin; root bindings must name a generated type"
                    ));
                }
            };
            root_bindings.push(RootBinding {
                role,
                declaration_coordinate: need(b, "declarationCoordinate", &what)?.to_owned(),
                scope_kind: need(scope, "kind", &what)?.to_owned(),
                scope_interface_type: scope.get_str("interfaceType").map(str::to_owned),
                source_name,
                path,
                value_type,
                fixed_interface_type: b.get_str("fixedInterfaceType").map(str::to_owned),
                schema_coordinate: b.get_str("schemaCoordinate").map(str::to_owned),
                vocabulary_coordinate: b.get_str("vocabularyCoordinate").map(str::to_owned),
            });
        }

        let mut types = BTreeMap::new();
        for t in manifest.get_seq("types") {
            let native_name = need(t, "nativeName", "a type")?.to_owned();
            let what = format!("the type {native_name}");
            let construct = match need(t, "construct", &what)? {
                "scalar" => Construct::Scalar,
                "object" => Construct::Object,
                "collection" => Construct::Collection,
                "map" => Construct::Map,
                "union" => Construct::Union,
                "any" => Construct::Any,
                "wrapper" => Construct::Wrapper,
                other => return Err(format!("{what} has the unknown construct \"{other}\"")),
            };
            let mut fields = Vec::new();
            for f in t.get_seq("fields") {
                let field_name = need(f, "nativeName", &format!("a field of {what}"))?.to_owned();
                let field_what = format!("the field {native_name}.{field_name}");
                fields.push(FieldEntry {
                    source_name: need(f, "sourceName", &field_what)?.to_owned(),
                    required: f
                        .get("required")
                        .and_then(Value::as_bool)
                        .ok_or_else(|| format!("{field_what} has no boolean required"))?,
                    value: value_ref(f.get("value"), &field_what)?,
                    synthetic: f.get("synthetic").and_then(Value::as_bool) == Some(true),
                    native_name: field_name,
                });
            }
            let mut members = Vec::new();
            for m in t.get_seq("members") {
                let member_what = format!("a member of {what}");
                members.push(MemberEntry {
                    native_name: need(m, "nativeName", &member_what)?.to_owned(),
                    value: Value::String(need(m, "value", &member_what)?.to_owned()),
                });
            }
            let element = match t.get("element") {
                Some(element) => Some(value_ref(
                    element.get("value"),
                    &format!("the element of {what}"),
                )?),
                None => None,
            };
            let variants = t
                .get_seq("variants")
                .iter()
                .enumerate()
                .map(|(i, v)| value_ref(v.get("value"), &format!("Variant{} of {what}", i + 1)))
                .collect::<Plain<Vec<_>>>()?;
            let implements = t
                .get_seq("implements")
                .iter()
                .map(|i| {
                    Ok(Implements {
                        declaration_coordinate: need(
                            i,
                            "declarationCoordinate",
                            &format!("an implements entry of {what}"),
                        )?
                        .to_owned(),
                        marker_method: need(
                            i,
                            "markerMethod",
                            &format!("an implements entry of {what}"),
                        )?
                        .to_owned(),
                    })
                })
                .collect::<Plain<Vec<_>>>()?;
            let entry = TypeEntry {
                native_name: native_name.clone(),
                source_name: need(t, "sourceName", &what)?.to_owned(),
                construct,
                fields,
                members,
                element,
                variants,
                underlying: t.get_str("underlying").map(str::to_owned),
                implements,
            };
            if types.insert(native_name.clone(), entry).is_some() {
                return Err(format!(
                    "the binding manifest lists the type {native_name} twice"
                ));
            }
        }

        Ok(ParsedManifest {
            declarations,
            imported,
            root_bindings,
            types,
            has_json_value,
        })
    }

    /// Step 6 of [`verify`]: names, references, owners and marker edges.
    fn check(&self, root_id: &str) -> Plain<()> {
        // Every public name is unique, and reserved names are not used by types.
        let mut names = BTreeSet::new();
        let mut add = |name: &str| -> Plain<()> {
            if !names.insert(name.to_owned()) {
                return Err(format!(
                    "the binding manifest uses the name {name} for more than one generated item"
                ));
            }
            Ok(())
        };
        for d in &self.declarations {
            add(&d.function)?;
            add(&d.marker_interface)?;
        }
        for c in &self.imported {
            add(&c.marker_interface)?;
        }
        for name in self.types.keys() {
            if name == "Declaration" || name == "JsonValue" {
                return Err(format!(
                    "the binding manifest uses the reserved name {name} for a type"
                ));
            }
            add(name)?;
        }

        // Declarations and imported contracts by coordinate: (marker method, kind).
        let mut contracts: BTreeMap<&str, (&str, &str)> = BTreeMap::new();
        for d in &self.declarations {
            if d.owner != root_id {
                return Err(format!(
                    "the declaration {} is owned by {}, not by the root extension {root_id}",
                    d.function, d.owner
                ));
            }
            if contracts
                .insert(&d.coordinate, (&d.marker_method, &d.source_name))
                .is_some()
            {
                return Err(format!(
                    "the binding manifest lists the declaration coordinate {} twice",
                    d.coordinate
                ));
            }
        }
        for c in &self.imported {
            if contracts
                .insert(&c.coordinate, (&c.marker_method, &c.source_name))
                .is_some()
            {
                return Err(format!(
                    "the binding manifest lists the declaration coordinate {} twice",
                    c.coordinate
                ));
            }
        }

        // Type references.
        for t in self.types.values() {
            let refs = t
                .fields
                .iter()
                .map(|f| &f.value)
                .chain(t.element.iter())
                .chain(t.variants.iter());
            for r in refs {
                if let ValueRef::Type(name) = r
                    && !self.types.contains_key(name)
                {
                    return Err(format!(
                        "the type {} refers to {name}, which is not in the binding manifest types",
                        t.native_name
                    ));
                }
            }
            let shape_ok = match t.construct {
                Construct::Object => {
                    t.element.is_none() && t.variants.is_empty() && t.members.is_empty()
                }
                Construct::Wrapper => {
                    t.fields.len() == 1
                        && t.fields[0].synthetic
                        && t.element.is_none()
                        && t.variants.is_empty()
                }
                Construct::Collection | Construct::Map => {
                    t.element.is_some()
                        && t.fields.is_empty()
                        && t.variants.is_empty()
                        && t.members.is_empty()
                }
                Construct::Union => {
                    !t.variants.is_empty() && t.fields.is_empty() && t.element.is_none()
                }
                Construct::Scalar => {
                    t.fields.is_empty() && t.element.is_none() && t.variants.is_empty()
                }
                Construct::Any => {
                    t.fields.is_empty() && t.element.is_none() && t.variants.is_empty()
                }
            };
            if !shape_ok {
                return Err(format!(
                    "the type {} has parts that do not fit its construct",
                    t.native_name
                ));
            }
            for i in &t.implements {
                match contracts.get(i.declaration_coordinate.as_str()) {
                    None => {
                        return Err(format!(
                            "the type {} implements the declaration {}, which this crate neither declares nor imports",
                            t.native_name, i.declaration_coordinate
                        ));
                    }
                    Some((marker, _)) if *marker != i.marker_method => {
                        return Err(format!(
                            "the type {} implements {} with the marker method {}, but the declaration uses {marker}",
                            t.native_name, i.declaration_coordinate, i.marker_method
                        ));
                    }
                    Some(_) => {}
                }
            }
        }

        // Root bindings.
        for b in &self.root_bindings {
            let Some((marker, kind)) = contracts.get(b.declaration_coordinate.as_str()) else {
                return Err(format!(
                    "the root binding {} ({}) names the declaration {}, which this crate neither declares nor imports",
                    b.source_name, b.value_type, b.declaration_coordinate
                ));
            };
            if b.scope_kind != *kind {
                return Err(format!(
                    "the root binding {} ({}) has the scope kind {}, but its declaration is for the kind {kind}",
                    b.source_name, b.value_type, b.scope_kind
                ));
            }
            let Some(t) = self.types.get(&b.value_type) else {
                return Err(format!(
                    "the root binding {} names the type {}, which is not in the binding manifest types",
                    b.source_name, b.value_type
                ));
            };
            if !t.implements(&b.declaration_coordinate, marker) {
                return Err(format!(
                    "the type {} is bound to {} but does not implement its marker method {marker}",
                    b.value_type, b.declaration_coordinate
                ));
            }
            if b.role == Role::Interface
                && (b.fixed_interface_type.is_none()
                    || b.path.len() != 1
                    || b.path[0].name != "interface"
                    || b.path[0].array)
            {
                return Err(format!(
                    "the interface root binding {} must have the path [interface] and a fixed interface type",
                    b.value_type
                ));
            }
        }
        Ok(())
    }
}

/// Parses `src/lib.rs` and `src/bindings.rs` with syn and checks:
/// - lib.rs has only docs and lint attributes, `mod bindings;` and `pub use bindings::*;`;
/// - bindings.rs has no macro items (including `macro_rules!`), no modules, no
///   `cfg`/`cfg_attr`/`path` attributes, and only `use`, struct, enum, trait, fn
///   and impl items;
/// - for each declaration: `pub fn <function>(fields: &[&dyn <MarkerInterface>]) -> Declaration`
///   and `pub trait <MarkerInterface>` with method `<markerMethod>(&self)`;
///   `pub struct Declaration` exists exactly when the crate has declarations of its own;
/// - `pub enum JsonValue` exists exactly when the manifest uses the `JsonValue` builtin;
/// - for each type: a `pub struct` or `pub enum` named `<nativeName>` in the shape of
///   its construct (object/wrapper: the manifest's named `pub` fields, optional ones
///   `Option<..>`; collection/map: a newtype over `Vec`/`BTreeMap`; scalar: unit
///   members with the manifest names; union: `Variant1(..)`..`Variant<n>(..)`), and
///   for each `implements` entry an `impl <Trait> for <nativeName>` with the marker method;
/// - nothing else is public: every `pub` struct, enum, trait and fn is listed;
/// - every `pub use` is exactly `pub use <crate>::<name>;`; they are returned so
///   the catalog can match them with the resolved imported contracts (the trait
///   and the function of each contract, from the provider's lib).
///
/// Error: "src/bindings.rs does not define <what>" at `<name>@<version>/src/bindings.rs`.
pub fn check_symbols(
    binding: &BindingCrate,
    lib_rs: &str,
    bindings_rs: &str,
) -> Result<Vec<Reexport>> {
    let lib_at = format!("{}/src/lib.rs", binding.label);
    let at = format!("{}/src/bindings.rs", binding.label);
    let lib_fail = |message: &str| ProfilerError::at(Stage::Bindings, &lib_at, message);
    let fail = |message: String| ProfilerError::at(Stage::Bindings, &at, message);
    let missing = |what: String| fail(format!("src/bindings.rs does not define {what}"));

    // src/lib.rs: docs, `mod bindings;` and `pub use bindings::*;` only.
    let lib = parse_rust(lib_rs, &lib_at)?;
    check_inner_attributes(&lib.attrs, &lib_at)?;
    let mut has_mod = false;
    let mut has_glob = false;
    for item in &lib.items {
        let ok = match item {
            syn::Item::Mod(m) => {
                let ok = !has_mod
                    && m.ident == "bindings"
                    && m.content.is_none()
                    && matches!(m.vis, syn::Visibility::Inherited)
                    && only_docs(&m.attrs);
                has_mod = true;
                ok
            }
            syn::Item::Use(u) => {
                let ok = !has_glob
                    && matches!(u.vis, syn::Visibility::Public(_))
                    && u.leading_colon.is_none()
                    && only_docs(&u.attrs)
                    && matches!(&u.tree, syn::UseTree::Path(p)
                        if p.ident == "bindings" && matches!(*p.tree, syn::UseTree::Glob(_)));
                has_glob = true;
                ok
            }
            _ => false,
        };
        if !ok {
            return Err(ProfilerError::at(
                Stage::Bindings,
                span_location(&lib_at, item),
                "src/lib.rs may contain only `mod bindings;` and `pub use bindings::*;`",
            ));
        }
    }
    if !has_mod || !has_glob {
        return Err(lib_fail(
            "src/lib.rs must contain `mod bindings;` and `pub use bindings::*;`",
        ));
    }

    // src/bindings.rs: collect the public items.
    let file = parse_rust(bindings_rs, &at)?;
    check_inner_attributes(&file.attrs, &at)?;
    let mut structs: BTreeMap<String, &syn::ItemStruct> = BTreeMap::new();
    let mut enums: BTreeMap<String, &syn::ItemEnum> = BTreeMap::new();
    let mut traits: BTreeMap<String, &syn::ItemTrait> = BTreeMap::new();
    let mut fns: BTreeMap<String, &syn::ItemFn> = BTreeMap::new();
    let mut impls: Vec<&syn::ItemImpl> = Vec::new();
    let mut reexports = Vec::new();
    for item in &file.items {
        let unexpected = |what: &str| {
            ProfilerError::at(
                Stage::Bindings,
                span_location(&at, item),
                format!("src/bindings.rs contains {what}, which generated bindings never have"),
            )
        };
        if item_attrs(item).iter().any(|a| {
            a.path().is_ident("cfg") || a.path().is_ident("cfg_attr") || a.path().is_ident("path")
        }) {
            return Err(unexpected("a cfg or path attribute"));
        }
        let duplicate = |name: &str| fail(format!("src/bindings.rs defines {name} twice"));
        match item {
            syn::Item::Use(u) => {
                if matches!(u.vis, syn::Visibility::Inherited) {
                    continue;
                }
                let reexport = match (&u.vis, u.leading_colon, &u.tree) {
                    (syn::Visibility::Public(_), None, syn::UseTree::Path(p)) => match &*p.tree {
                        syn::UseTree::Name(n)
                            if !matches!(
                                p.ident.to_string().as_str(),
                                "crate" | "self" | "super" | "std" | "core" | "alloc"
                            ) =>
                        {
                            Some(Reexport {
                                krate: p.ident.to_string(),
                                name: n.ident.to_string(),
                            })
                        }
                        _ => None,
                    },
                    _ => None,
                };
                match reexport {
                    Some(r) => reexports.push(r),
                    None => {
                        return Err(ProfilerError::at(
                            Stage::Bindings,
                            span_location(&at, item),
                            "every public use in src/bindings.rs must be `pub use <crate>::<name>;`",
                        ));
                    }
                }
            }
            syn::Item::Struct(i) if is_pub(&i.vis) => {
                let name = i.ident.to_string();
                if structs.contains_key(&name) || enums.contains_key(&name) {
                    return Err(duplicate(&name));
                }
                structs.insert(name, i);
            }
            syn::Item::Enum(i) if is_pub(&i.vis) => {
                let name = i.ident.to_string();
                if structs.contains_key(&name) || enums.contains_key(&name) {
                    return Err(duplicate(&name));
                }
                enums.insert(name, i);
            }
            syn::Item::Trait(i) if is_pub(&i.vis) => {
                if traits.insert(i.ident.to_string(), i).is_some() {
                    return Err(duplicate(&i.ident.to_string()));
                }
            }
            syn::Item::Fn(i) if is_pub(&i.vis) => {
                if fns.insert(i.sig.ident.to_string(), i).is_some() {
                    return Err(duplicate(&i.sig.ident.to_string()));
                }
            }
            syn::Item::Struct(_) | syn::Item::Enum(_) | syn::Item::Trait(_) | syn::Item::Fn(_) => {
                return Err(unexpected("a restricted or private item"));
            }
            syn::Item::Impl(i) => impls.push(i),
            syn::Item::Macro(_) => return Err(unexpected("a macro")),
            syn::Item::Mod(_) => return Err(unexpected("a module")),
            _ => return Err(unexpected("this kind of item")),
        }
    }

    // Declarations: function, marker trait and the Declaration struct.
    let markers: BTreeMap<&str, &str> = binding
        .declarations
        .iter()
        .map(|d| (d.coordinate.as_str(), d.marker_interface.as_str()))
        .chain(
            binding
                .imported
                .iter()
                .map(|c| (c.coordinate.as_str(), c.marker_interface.as_str())),
        )
        .collect();
    for d in &binding.declarations {
        let wanted = format!(
            "pub fn {}(fields: &[&dyn {}]) -> Declaration",
            d.function, d.marker_interface
        );
        if !fns
            .get(&d.function)
            .is_some_and(|f| is_declaration_fn(f, &d.marker_interface))
        {
            return Err(missing(wanted));
        }
        if !traits
            .get(&d.marker_interface)
            .is_some_and(|t| is_marker_trait(t, &d.marker_method))
        {
            return Err(missing(format!(
                "pub trait {} with fn {}(&self)",
                d.marker_interface, d.marker_method
            )));
        }
    }
    let wants_declaration = !binding.declarations.is_empty();
    if wants_declaration && !structs.contains_key("Declaration") {
        return Err(missing("pub struct Declaration".to_owned()));
    }
    if binding.has_json_value && !enums.contains_key("JsonValue") {
        return Err(missing("pub enum JsonValue".to_owned()));
    }

    // Types: shape and marker trait impls.
    for t in binding.types.values() {
        let name = &t.native_name;
        let shape_ok = match t.construct {
            Construct::Object | Construct::Wrapper => structs
                .get(name)
                .is_some_and(|s| struct_has_fields(s, &t.fields)),
            Construct::Collection => structs.get(name).is_some_and(|s| is_newtype_over(s, "Vec")),
            Construct::Map => structs
                .get(name)
                .is_some_and(|s| is_newtype_over(s, "BTreeMap")),
            Construct::Scalar => enums
                .get(name)
                .is_some_and(|e| enum_has_members(e, &t.members)),
            Construct::Union => enums
                .get(name)
                .is_some_and(|e| enum_has_variants(e, t.variants.len())),
            Construct::Any => structs.contains_key(name) || enums.contains_key(name),
        };
        if !shape_ok {
            return Err(missing(format!(
                "{name} in the shape the binding manifest gives (construct {})",
                construct_name(t.construct)
            )));
        }
        for i in &t.implements {
            let Some(trait_name) = markers.get(i.declaration_coordinate.as_str()) else {
                return Err(fail(format!(
                    "the type {name} implements an unknown declaration {}",
                    i.declaration_coordinate
                )));
            };
            if !impls
                .iter()
                .any(|imp| is_marker_impl(imp, trait_name, name, &i.marker_method))
            {
                return Err(missing(format!(
                    "impl {trait_name} for {name} with fn {}(&self)",
                    i.marker_method
                )));
            }
        }
    }

    // Nothing public beyond what the manifest lists.
    for name in structs.keys().chain(enums.keys()) {
        let listed = binding.types.contains_key(name)
            || (name == "Declaration" && wants_declaration && structs.contains_key(name))
            || (name == "JsonValue" && binding.has_json_value && enums.contains_key(name));
        if !listed {
            return Err(fail(format!(
                "src/bindings.rs defines pub {name}, which the binding manifest does not list"
            )));
        }
    }
    for name in traits.keys() {
        if !binding
            .declarations
            .iter()
            .any(|d| &d.marker_interface == name)
        {
            return Err(fail(format!(
                "src/bindings.rs defines pub trait {name}, which the binding manifest does not list"
            )));
        }
    }
    for name in fns.keys() {
        if !binding.declarations.iter().any(|d| &d.function == name) {
            return Err(fail(format!(
                "src/bindings.rs defines pub fn {name}, which the binding manifest does not list"
            )));
        }
    }
    for r in &reexports {
        if structs.contains_key(&r.name)
            || enums.contains_key(&r.name)
            || traits.contains_key(&r.name)
            || fns.contains_key(&r.name)
        {
            return Err(fail(format!(
                "src/bindings.rs re-exports {}, which it also defines",
                r.name
            )));
        }
    }
    Ok(reexports)
}

fn parse_rust(text: &str, at: &str) -> Result<syn::File> {
    crate::read::check_nesting(text, at, Stage::Bindings)?;
    syn::parse_file(text).map_err(|e| {
        let start = e.span().start();
        ProfilerError::at(
            Stage::Bindings,
            format!("{at}:{}:{}", start.line, start.column + 1),
            format!("cannot be parsed: {e}"),
        )
    })
}

fn span_location(at: &str, item: &syn::Item) -> String {
    use syn::spanned::Spanned;
    let start = item.span().start();
    format!("{at}:{}:{}", start.line, start.column + 1)
}

/// File-level attributes may only be docs and lint levels.
fn check_inner_attributes(attrs: &[syn::Attribute], at: &str) -> Result<()> {
    for attr in attrs {
        let path = attr.path();
        let ok = ["doc", "allow", "warn", "deny", "forbid", "expect"]
            .iter()
            .any(|name| path.is_ident(name));
        if !ok {
            return Err(ProfilerError::at(
                Stage::Bindings,
                at,
                "has a crate attribute other than docs and lint levels",
            ));
        }
    }
    Ok(())
}

fn only_docs(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().all(|a| a.path().is_ident("doc"))
}

fn is_pub(vis: &syn::Visibility) -> bool {
    matches!(vis, syn::Visibility::Public(_))
}

fn item_attrs(item: &syn::Item) -> &[syn::Attribute] {
    match item {
        syn::Item::Const(i) => &i.attrs,
        syn::Item::Enum(i) => &i.attrs,
        syn::Item::ExternCrate(i) => &i.attrs,
        syn::Item::Fn(i) => &i.attrs,
        syn::Item::ForeignMod(i) => &i.attrs,
        syn::Item::Impl(i) => &i.attrs,
        syn::Item::Macro(i) => &i.attrs,
        syn::Item::Mod(i) => &i.attrs,
        syn::Item::Static(i) => &i.attrs,
        syn::Item::Struct(i) => &i.attrs,
        syn::Item::Trait(i) => &i.attrs,
        syn::Item::TraitAlias(i) => &i.attrs,
        syn::Item::Type(i) => &i.attrs,
        syn::Item::Union(i) => &i.attrs,
        syn::Item::Use(i) => &i.attrs,
        _ => &[],
    }
}

/// The last identifier of a plain path type such as `Declaration` or `std::vec::Vec<T>`.
fn type_last_ident(ty: &syn::Type) -> Option<&syn::PathSegment> {
    match ty {
        syn::Type::Path(p) if p.qself.is_none() => p.path.segments.last(),
        _ => None,
    }
}

/// `pub fn <name>(<pat>: &[&dyn <Marker>]) -> Declaration`, not generic.
fn is_declaration_fn(f: &syn::ItemFn, marker: &str) -> bool {
    let sig = &f.sig;
    if sig.constness.is_some()
        || sig.asyncness.is_some()
        || sig.unsafety.is_some()
        || sig.abi.is_some()
        || sig.variadic.is_some()
        || !sig.generics.params.is_empty()
        || sig.generics.where_clause.is_some()
        || sig.inputs.len() != 1
    {
        return false;
    }
    let Some(syn::FnArg::Typed(arg)) = sig.inputs.first() else {
        return false;
    };
    let syn::Type::Reference(outer) = &*arg.ty else {
        return false;
    };
    let syn::Type::Slice(slice) = &*outer.elem else {
        return false;
    };
    let syn::Type::Reference(inner) = &*slice.elem else {
        return false;
    };
    let syn::Type::TraitObject(object) = &*inner.elem else {
        return false;
    };
    let trait_ok = outer.mutability.is_none()
        && inner.mutability.is_none()
        && object.dyn_token.is_some()
        && object.bounds.len() == 1
        && matches!(object.bounds.first(), Some(syn::TypeParamBound::Trait(t))
            if t.path.is_ident(marker));
    let output_ok = match &sig.output {
        syn::ReturnType::Type(_, ty) => {
            type_last_ident(ty).is_some_and(|s| s.ident == "Declaration" && s.arguments.is_none())
        }
        syn::ReturnType::Default => false,
    };
    trait_ok && output_ok
}

/// `pub trait <Marker> { fn <method>(&self); }`.
fn is_marker_trait(t: &syn::ItemTrait, method: &str) -> bool {
    t.generics.params.is_empty()
        && t.items.iter().any(|item| match item {
            syn::TraitItem::Fn(f) => f.sig.ident == method && takes_only_ref_self(&f.sig),
            _ => false,
        })
}

fn takes_only_ref_self(sig: &syn::Signature) -> bool {
    sig.inputs.len() == 1
        && matches!(sig.inputs.first(), Some(syn::FnArg::Receiver(r))
            if r.reference.is_some() && r.mutability.is_none())
}

/// `impl <Trait> for <Type> { fn <method>(&self) {} }`.
fn is_marker_impl(imp: &syn::ItemImpl, trait_name: &str, type_name: &str, method: &str) -> bool {
    let trait_ok = matches!(&imp.trait_, Some((None, path, _)) if path.is_ident(trait_name));
    let self_ok = type_last_ident(&imp.self_ty).is_some_and(|s| s.ident == type_name)
        && matches!(&*imp.self_ty, syn::Type::Path(p) if p.path.segments.len() == 1);
    let method_ok = imp.items.iter().any(|item| match item {
        syn::ImplItem::Fn(f) => f.sig.ident == method && takes_only_ref_self(&f.sig),
        _ => false,
    });
    trait_ok && self_ok && method_ok
}

/// Named `pub` fields equal to the manifest fields; optional ones are `Option<..>`.
fn struct_has_fields(s: &syn::ItemStruct, fields: &[FieldEntry]) -> bool {
    let syn::Fields::Named(named) = &s.fields else {
        return false;
    };
    if named.named.len() != fields.len() || !s.generics.params.is_empty() {
        return false;
    }
    named.named.iter().all(|field| {
        let Some(ident) = &field.ident else {
            return false;
        };
        let name = ident.to_string();
        let name = name.strip_prefix("r#").unwrap_or(&name);
        let Some(entry) = fields
            .iter()
            .find(|f| f.native_name.strip_prefix("r#").unwrap_or(&f.native_name) == name)
        else {
            return false;
        };
        let optional = type_last_ident(&field.ty).is_some_and(|s| s.ident == "Option");
        is_pub(&field.vis) && optional != entry.required
    })
}

/// `pub struct X(pub <Outer><..>);`
fn is_newtype_over(s: &syn::ItemStruct, outer: &str) -> bool {
    let syn::Fields::Unnamed(unnamed) = &s.fields else {
        return false;
    };
    unnamed.unnamed.len() == 1
        && s.generics.params.is_empty()
        && unnamed.unnamed.iter().all(|field| {
            is_pub(&field.vis) && type_last_ident(&field.ty).is_some_and(|s| s.ident == outer)
        })
}

/// Unit members with exactly the manifest member names.
fn enum_has_members(e: &syn::ItemEnum, members: &[MemberEntry]) -> bool {
    e.variants.len() == members.len()
        && e.generics.params.is_empty()
        && e.variants.iter().all(|v| {
            matches!(v.fields, syn::Fields::Unit)
                && v.discriminant.is_none()
                && members.iter().any(|m| v.ident == m.native_name.as_str())
        })
}

/// `Variant1(T)` .. `Variant<n>(T)`, in order.
fn enum_has_variants(e: &syn::ItemEnum, count: usize) -> bool {
    e.variants.len() == count
        && e.generics.params.is_empty()
        && e.variants.iter().enumerate().all(|(i, v)| {
            v.ident == format!("Variant{}", i + 1).as_str()
                && matches!(&v.fields, syn::Fields::Unnamed(f) if f.unnamed.len() == 1)
        })
}

fn construct_name(construct: Construct) -> &'static str {
    match construct {
        Construct::Scalar => "scalar",
        Construct::Object => "object",
        Construct::Collection => "collection",
        Construct::Map => "map",
        Construct::Union => "union",
        Construct::Any => "any",
        Construct::Wrapper => "wrapper",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::testkit::{Sandbox, fixture_keys, path_dependency};
    use crate::discovery::{binding_packages, read_resources};

    /// A crate that owns one kind, one interface and one condition field.
    const OWNED: &str = "owned-kind-interface";
    const OWNED_LABEL: &str = "rc-conformance-owned-kind-interface@1.0.0";

    /// Generated crates that verification rejects, with the reason.
    ///
    /// `transitive-middle` is a known emitter defect, not the behaviour we
    /// want. Its extension gives the interface type `process` no schema, and
    /// the Rust emitter then marks `Process`, which has no fields, as a
    /// wrapper and writes no interface root binding. A wrapper must have
    /// exactly one value field, so the crate is rejected. A field-less
    /// interface type should be an object with an interface root binding.
    /// When a fixed emitter regenerates the crate, remove this entry and add
    /// a workload that declares through `transitive-root`.
    const REJECTED: [(&str, &str); 1] = [(
        "transitive-middle",
        "the type Process has parts that do not fit its construct",
    )];

    /// A sandbox with every generated crate under `testdata/crates/`.
    fn sandbox() -> Sandbox {
        let keys = fixture_keys();
        let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
        let sandbox = Sandbox::new(&refs);
        let deps: String = keys.iter().map(|k| path_dependency(k)).collect();
        sandbox.workload(&deps);
        sandbox
    }

    fn inputs(sandbox: &Sandbox, key: &str) -> (Package, Resources) {
        let project = sandbox.project();
        let package = binding_packages(&project.metadata)
            .into_iter()
            .find(|p| p.name == format!("rc-conformance-{key}"))
            .unwrap()
            .clone();
        let resources = read_resources(&package).unwrap();
        (package, resources)
    }

    fn verified(sandbox: &Sandbox, key: &str) -> BindingCrate {
        let (package, resources) = inputs(sandbox, key);
        verify(&package, resources).unwrap()
    }

    /// Sets a value inside nested maps and sequences (sequence steps are indexes).
    fn set(value: &mut Value, path: &[&str], new: Value) {
        let mut at = value;
        for step in path {
            at = match at {
                Value::Map(map) => map.get_mut(step).unwrap(),
                Value::Seq(items) => &mut items[step.parse::<usize>().unwrap()],
                _ => panic!("cannot step into {step}"),
            };
        }
        *at = new;
    }

    fn s(text: &str) -> Value {
        Value::String(text.to_owned())
    }

    fn message(result: Result<BindingCrate>) -> String {
        result.unwrap_err().message
    }

    fn root_binding<'b>(b: &'b BindingCrate, value_type: &str) -> &'b RootBinding {
        b.root_bindings
            .iter()
            .find(|r| r.value_type == value_type)
            .unwrap()
    }

    #[test]
    fn verifies_every_fixture() {
        let sandbox = sandbox();
        for key in fixture_keys() {
            let (package, resources) = inputs(&sandbox, &key);
            let result = verify(&package, resources);
            if let Some((_, reason)) = REJECTED.iter().find(|(k, _)| *k == key) {
                assert_eq!(&message(result), reason, "{key}");
                continue;
            }
            let binding = result.unwrap_or_else(|e| panic!("{key}: {}", e.message));
            assert_eq!(binding.package_name, package.name);
            assert_eq!(binding.lib_name, package.name.replace('-', "_"));
            assert_eq!(
                binding.label,
                format!("{}@{}", package.name, package.version)
            );
            assert_eq!(
                binding.model_sha256,
                binding
                    .model
                    .get("metadata")
                    .unwrap()
                    .get_str("semanticSha256")
                    .unwrap()
            );
        }
    }

    #[test]
    fn indexes_owned_declarations_and_scoped_types() {
        let sandbox = sandbox();
        let b = verified(&sandbox, "scoped-domains-collisions");
        assert_eq!(
            b.extension_id,
            "https://runtimeconditions.io/conformance/scoped-domains-collisions:1.0.0"
        );
        assert_eq!(b.extension_version, "1.0.0");
        assert_eq!(
            b.extension_sha256,
            "f858b232636a8b4082ec50ebe05f80906728f358d91ada39f06bd898b27bb62f"
        );
        let functions: Vec<&str> = b.declarations.iter().map(|d| d.function.as_str()).collect();
        assert_eq!(functions, ["service"]);
        assert_eq!(
            b.declarations[0],
            Declaration {
                coordinate: "kind:service".to_owned(),
                owner: b.extension_id.clone(),
                source_name: "service".to_owned(),
                function: "service".to_owned(),
                marker_interface: "ServiceField".to_owned(),
                marker_method: "rc_marker_8df843de3938cf6f".to_owned(),
            }
        );
        assert!(b.imported.is_empty() && b.reexports.is_empty());
        assert!(!b.has_json_value);

        // One interface type per interface, each with the path [interface].
        for (native, interface) in [("Http", "http"), ("Grpc", "grpc")] {
            let t = b.type_entry(native).unwrap();
            assert_eq!(t.construct, Construct::Object);
            assert!(t.fields.is_empty());
            assert!(t.implements("kind:service", "rc_marker_8df843de3938cf6f"));
            let binding = root_binding(&b, native);
            assert_eq!(binding.role, Role::Interface);
            assert_eq!(binding.fixed_interface_type.as_deref(), Some(interface));
            assert_eq!(binding.scope_interface_type.as_deref(), Some(interface));
            assert_eq!(
                binding.path,
                [PathSegment {
                    name: "interface".to_owned(),
                    array: false
                }]
            );
        }

        // The field `mode` exists once per interface, each with its own domain.
        for (native, interface, members) in [
            (
                "HttpMode",
                "http",
                &[("Direct", "direct"), ("Proxy", "proxy")][..],
            ),
            ("GrpcMode", "grpc", &[("Streaming", "streaming")][..]),
        ] {
            let binding = root_binding(&b, native);
            assert_eq!(binding.role, Role::ConditionField);
            assert_eq!(binding.source_name, "mode");
            assert_eq!(binding.scope_kind, "service");
            assert_eq!(binding.scope_interface_type.as_deref(), Some(interface));
            assert_eq!(
                binding.vocabulary_coordinate.as_deref(),
                Some(&*format!("condition-field:service:{interface}:mode"))
            );
            let wrapper = b.type_entry(native).unwrap();
            assert_eq!(wrapper.construct, Construct::Wrapper);
            let value = format!("{native}Value");
            assert_eq!(wrapper.fields[0].value, ValueRef::Type(value.clone()));
            let domain = b.type_entry(&value).unwrap();
            assert_eq!(domain.construct, Construct::Scalar);
            assert_eq!(domain.underlying.as_deref(), Some("string"));
            assert_eq!(domain.members.len(), members.len());
            for (member, text) in members {
                assert_eq!(domain.member(member).unwrap().value, s(text));
            }
        }
        assert!(
            b.type_entry("HttpModeValue")
                .unwrap()
                .member("Streaming")
                .is_none()
        );
    }

    #[test]
    fn indexes_unions_and_object_fields() {
        let sandbox = sandbox();
        let b = verified(&sandbox, "heterogeneous-union");
        let union = b.type_entry("TargetValue").unwrap();
        assert_eq!(union.construct, Construct::Union);
        assert_eq!(
            union.variants,
            [
                ValueRef::Type("TargetValueVariant1".to_owned()),
                ValueRef::Builtin(Builtin::String)
            ]
        );
        let target = root_binding(&b, "TargetTarget");
        assert_eq!(target.role, Role::SchemaField);
        assert_eq!(target.vocabulary_coordinate, None);

        let b = verified(&sandbox, OWNED);
        let http = b.type_entry("Http").unwrap();
        assert_eq!(http.construct, Construct::Object);
        let names: Vec<&str> = http.fields.iter().map(|f| f.source_name.as_str()).collect();
        assert_eq!(names, ["endpoint"]);
        assert!(http.fields[0].required && !http.fields[0].synthetic);
    }

    #[test]
    fn indexes_imports() {
        let sandbox = sandbox();
        let b = verified(&sandbox, "additive-field");
        assert!(b.declarations.is_empty());
        let imported: Vec<(&str, &str)> = b
            .imported
            .iter()
            .map(|c| (c.source_name.as_str(), c.provider_package.as_str()))
            .collect();
        assert_eq!(
            imported,
            [("service", "rc-conformance-additive-field-base")]
        );
        assert_eq!(
            b.imported[0].owner,
            "https://runtimeconditions.io/conformance/additive-field-base:1.0.0"
        );
        let reexports: Vec<String> = b
            .reexports
            .iter()
            .map(|r| format!("{}::{}", r.krate, r.name))
            .collect();
        assert_eq!(
            reexports,
            [
                "rc_conformance_additive_field_base::ServiceField",
                "rc_conformance_additive_field_base::service"
            ]
        );
        let credential = root_binding(&b, "Credential");
        assert_eq!(credential.role, Role::ConditionField);
        assert_eq!(credential.declaration_coordinate, "kind:service");
        assert_eq!(credential.scope_kind, "service");
        assert_eq!(credential.scope_interface_type.as_deref(), Some("http"));
        assert_eq!(
            credential.vocabulary_coordinate.as_deref(),
            Some("condition-field:service:http:credential")
        );
        assert!(
            b.type_entry("Credential")
                .unwrap()
                .implements("kind:service", &b.imported[0].marker_method)
        );
    }

    #[test]
    fn json_value_and_wrappers() {
        let sandbox = sandbox();
        let (package, resources) = inputs(&sandbox, OWNED);
        let b = verify(&package, resources.clone()).unwrap();
        let region = b.type_entry("Region").unwrap();
        assert_eq!(region.construct, Construct::Wrapper);
        assert!(region.fields[0].synthetic);
        assert_eq!(region.fields[0].value, ValueRef::Builtin(Builtin::String));
        assert!(!b.has_json_value);

        // A field of any JSON value uses the builtin JsonValue, and the crate
        // then defines `pub enum JsonValue`.
        let enum_text = "\npub enum JsonValue {\n    Null,\n}\n";
        let mut changed = resources.clone();
        set(
            &mut changed.manifest,
            &["types", "1", "fields", "0", "value", "builtin"],
            s("JsonValue"),
        );
        changed.bindings_rs = changed
            .bindings_rs
            .replace("pub value: String,", "pub value: JsonValue,");
        changed.bindings_rs.push_str(enum_text);
        let b = verify(&package, changed.clone()).unwrap();
        assert!(b.has_json_value);
        assert_eq!(
            b.type_entry("Region").unwrap().fields[0].value,
            ValueRef::Builtin(Builtin::JsonValue)
        );

        let mut missing = changed;
        missing.bindings_rs = missing.bindings_rs.replace(enum_text, "");
        assert_eq!(
            message(verify(&package, missing)),
            "src/bindings.rs does not define pub enum JsonValue"
        );

        let mut unlisted = resources;
        unlisted.bindings_rs.push_str(enum_text);
        assert_eq!(
            message(verify(&package, unlisted)),
            "src/bindings.rs defines pub JsonValue, which the binding manifest does not list"
        );
    }

    #[test]
    fn identity_must_match_cargo() {
        let sandbox = sandbox();
        let (package, resources) = inputs(&sandbox, OWNED);

        let mut other = package.clone();
        other.version = "1.0.1".to_owned();
        assert_eq!(
            message(verify(&other, resources.clone())),
            "the binding manifest has the version \"1.0.0\", but cargo reports the version \"1.0.1\""
        );

        let mut other = package.clone();
        other.rust_version = Some("1.90".to_owned());
        assert_eq!(
            message(verify(&other, resources.clone())),
            "the binding manifest has the minimum Rust version \"1.85\", but cargo reports rust-version \"1.90\""
        );

        let mut other = package.clone();
        other.name = "renamed".to_owned();
        assert_eq!(
            message(verify(&other, resources.clone())),
            "the binding manifest names the crate \"rc-conformance-owned-kind-interface\", but cargo reports the package \"renamed\""
        );

        let mut other = package.clone();
        other.targets[0].name = "other_lib".to_owned();
        assert!(
            message(verify(&other, resources.clone()))
                .starts_with("the binding manifest names the library")
        );

        let mut other = package.clone();
        other.targets[0].src_path = other.dir().join("src/main.rs");
        assert!(
            message(verify(&other, resources.clone()))
                .starts_with("the library target must be src/lib.rs")
        );

        let mut other = package.clone();
        other.targets.clear();
        assert_eq!(
            message(verify(&other, resources)),
            "the package has no library target"
        );
    }

    #[test]
    fn digests_must_match() {
        let sandbox = sandbox();
        let (package, resources) = inputs(&sandbox, OWNED);

        let mut changed = resources.clone();
        set(
            &mut changed.model,
            &["extensions", "0", "version"],
            s("9.9.9"),
        );
        assert!(message(verify(&package, changed)).contains("records the digest"));

        let mut changed = resources.clone();
        set(
            &mut changed.manifest,
            &["model", "semanticSha256"],
            s(&"0".repeat(64)),
        );
        assert!(
            message(verify(&package, changed))
                .starts_with("the binding manifest names the model digest")
        );

        let mut changed = resources.clone();
        set(&mut changed.extension, &["metadata", "version"], s("9.9.9"));
        assert!(message(verify(&package, changed)).starts_with("the model root extension"));

        let mut changed = resources.clone();
        set(
            &mut changed.manifest,
            &["extension", "semanticSha256"],
            s(&"1".repeat(64)),
        );
        assert!(
            message(verify(&package, changed))
                .starts_with("the binding manifest names the extension")
        );
    }

    #[test]
    fn schemas_and_core_pin_are_checked() {
        let sandbox = sandbox();
        let (package, resources) = inputs(&sandbox, OWNED);

        let mut changed = resources.clone();
        set(&mut changed.manifest, &["kind"], s("Other"));
        let err = verify(&package, changed).unwrap_err();
        assert_eq!(err.location.as_deref(), Some(OWNED_LABEL));
        assert!(
            err.message.starts_with(
                "runtimeconditions/runtimeconditions.bindings.yaml does not match its schema: /kind"
            ),
            "{}",
            err.message
        );

        let mut changed = resources;
        set(
            &mut changed.model,
            &["coreProfileSchema", "semanticSha256"],
            s(&"a".repeat(64)),
        );
        assert_eq!(
            message(verify(&package, changed)),
            "runtimeconditions/runtimeconditions.binding-model.yaml was generated for a core profile schema other than 0.4.0"
        );
    }

    #[test]
    fn manifest_graph_is_checked() {
        let sandbox = sandbox();
        let (package, resources) = inputs(&sandbox, OWNED);
        let graph = |edit: &dyn Fn(&mut Value)| {
            let mut r = resources.clone();
            edit(&mut r.manifest);
            message(verify(&package, r))
        };
        let owner = |m: &mut Value| {
            set(
                m,
                &["declarations", "0", "owner"],
                s("https://example.com/other"),
            )
        };
        assert!(
            graph(&owner)
                .starts_with("the declaration service is owned by https://example.com/other")
        );
        let builtin = |m: &mut Value| {
            let types = m.get("types").unwrap().as_seq().unwrap().to_vec();
            let (i, f) = types
                .iter()
                .enumerate()
                .find_map(|(i, t)| {
                    t.get_seq("fields")
                        .iter()
                        .position(|f| {
                            f.get("value").and_then(|v| v.get_str("builtin")) == Some("String")
                        })
                        .map(|f| (i, f))
                })
                .unwrap();
            set(
                m,
                &[
                    "types",
                    &i.to_string(),
                    "fields",
                    &f.to_string(),
                    "value",
                    "builtin",
                ],
                s("string"),
            );
        };
        assert!(
            graph(&builtin).contains("uses the builtin \"string\", which is not a Rust builtin")
        );
        let marker = |m: &mut Value| {
            set(
                m,
                &["declarations", "0", "markerMethod"],
                s("rc_marker_0000000000000000"),
            )
        };
        assert!(graph(&marker).contains("but the declaration uses rc_marker_0000000000000000"));
        let unknown = |m: &mut Value| set(m, &["rootBindings", "0", "value", "type"], s("Nope"));
        assert!(
            graph(&unknown)
                .contains("names the type Nope, which is not in the binding manifest types")
        );
        let coordinate = |m: &mut Value| {
            set(
                m,
                &["rootBindings", "0", "declarationCoordinate"],
                s("kind:nope"),
            )
        };
        assert!(graph(&coordinate).contains("which this crate neither declares nor imports"));
        let twice = |m: &mut Value| set(m, &["declarations", "0", "markerInterface"], s("Http"));
        assert!(graph(&twice).contains("uses the name Http for more than one generated item"));
    }

    fn symbols(edit: impl Fn(&str) -> String, lib: bool) -> ProfilerError {
        let sandbox = sandbox();
        let (package, resources) = inputs(&sandbox, OWNED);
        let mut binding = verify(&package, resources.clone()).unwrap();
        binding.reexports.clear();
        let (lib_rs, bindings_rs) = if lib {
            (edit(&resources.lib_rs), resources.bindings_rs.clone())
        } else {
            (resources.lib_rs.clone(), edit(&resources.bindings_rs))
        };
        check_symbols(&binding, &lib_rs, &bindings_rs).unwrap_err()
    }

    #[test]
    fn symbols_are_checked() {
        let err = symbols(
            |t| t.replace("impl ServiceField for Http {", "impl OtherField for Http {"),
            false,
        );
        assert_eq!(
            err.location.as_deref(),
            Some(&*format!("{OWNED_LABEL}/src/bindings.rs"))
        );
        assert!(
            err.message
                .starts_with("src/bindings.rs does not define impl ServiceField for Http"),
            "{}",
            err.message
        );

        let err = symbols(
            |t| {
                t.replace(
                    "pub fn service(fields: &[&dyn ServiceField])",
                    "pub fn service(fields: &[&dyn OtherField])",
                )
            },
            false,
        );
        assert_eq!(
            err.message,
            "src/bindings.rs does not define pub fn service(fields: &[&dyn ServiceField]) -> Declaration"
        );

        let err = symbols(|t| format!("{t}\npub fn extra() {{}}\n"), false);
        assert_eq!(
            err.message,
            "src/bindings.rs defines pub fn extra, which the binding manifest does not list"
        );

        let err = symbols(|t| format!("{t}\nmacro_rules! m {{ () => {{}} }}\n"), false);
        assert!(err.message.contains("contains a macro"), "{}", err.message);
        assert!(err.location.unwrap().contains("/src/bindings.rs:"));

        let err = symbols(
            |t| {
                t.replace(
                    "    pub endpoint: String,",
                    "    pub endpoint: Option<String>,",
                )
            },
            false,
        );
        assert!(
            err.message
                .starts_with("src/bindings.rs does not define Http in the shape"),
            "{}",
            err.message
        );

        let err = symbols(|t| format!("{t}\npub use other::thing as alias;\n"), false);
        assert!(
            err.message
                .starts_with("every public use in src/bindings.rs"),
            "{}",
            err.message
        );

        let err = symbols(|t| format!("{t}\nfn broken( {{\n"), false);
        assert!(
            err.message.starts_with("cannot be parsed: "),
            "{}",
            err.message
        );

        let err = symbols(
            |t| t.replace("mod bindings;", "#[path = \"other.rs\"]\nmod bindings;"),
            true,
        );
        assert_eq!(
            err.location
                .as_deref()
                .map(|l| l.split(':').next().unwrap()),
            Some(&*format!("{OWNED_LABEL}/src/lib.rs"))
        );
        assert!(
            err.message.starts_with("src/lib.rs may contain only"),
            "{}",
            err.message
        );

        let err = symbols(|t| t.replace("pub use bindings::*;", ""), true);
        assert!(
            err.message.starts_with("src/lib.rs must contain"),
            "{}",
            err.message
        );
    }
}
