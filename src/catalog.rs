//! All verified binding crates of a project, the checks that need more than
//! one crate (duplicates, closure, re-exports), and the public names each
//! crate offers to user code.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::binding::BindingCrate;
use crate::cargo::Metadata;
use crate::discovery::Project;
use crate::error::{ProfilerError, Result, Stage};
use crate::yaml::{Map, Value};

/// Index of a crate in [`Catalog::crates`].
pub type BindingId = usize;

/// A name a binding crate makes public at its root (`<lib>::<name>`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Export {
    /// A declaration function. `owner` is the crate that defines it (after
    /// following re-exports), `index` is its position in `owner.declarations`.
    Declaration { owner: BindingId, index: usize },
    /// A marker trait, resolved the same way as its declaration.
    MarkerTrait { owner: BindingId, index: usize },
    /// A generated type of this crate (`types[].nativeName`).
    Type(String),
    /// The crate's `JsonValue` enum.
    JsonValue,
    /// The crate's `Declaration` struct.
    DeclarationStruct,
}

/// One line of `verify-bindings` output.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct VerifiedBinding {
    /// Cargo package name.
    pub package: String,
    pub version: String,
    /// Full extension id.
    pub extension: String,
    /// True when a workspace member under `--project` depends on it directly
    /// (any dependency kind).
    pub direct: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Catalog {
    /// Sorted by (package name, version, package id). Indexes are stable for one run.
    pub crates: Vec<BindingCrate>,
    by_package: BTreeMap<String, BindingId>,
    by_extension: BTreeMap<String, BindingId>,
    exports: Vec<BTreeMap<String, Export>>,
}

impl Catalog {
    /// Finds, reads and verifies every binding crate of the project, then runs
    /// the catalog-wide checks (stage `bindings`):
    /// 1. for each package of [`crate::discovery::binding_packages`]:
    ///    [`crate::discovery::read_resources`] then [`crate::binding::verify`];
    /// 2. two crates with the same extension id: "<id> is supplied by two binding
    ///    crates: <a>@<v> and <b>@<v>";
    /// 3. closure, for each crate B and each `model.extensions[]` entry E other than
    ///    B's root: a crate S supplies E.id ("the dependency <id> of <B> has no
    ///    binding crate in the project"); S's extension version and digest equal
    ///    E's ("<S> differs from the extension <id> that <B> was generated
    ///    against"); S is reachable from B through normal resolve dependencies
    ///    ("<S> is not a dependency of <B>"); E.dependencies (absent = empty)
    ///    equals S's `extension.spec.dependencies` as a set; `model.dependencyEdges`
    ///    equals {(E.id, d) for every entry E and d in E.dependencies}; no cycle;
    /// 4. imported contracts: for B's contract C, the provider is B's normal
    ///    dependency whose package name is C.providerPackage and which is a binding
    ///    crate; follow providers until a crate whose root extension id is C.owner
    ///    has exactly one declaration with equal (coordinate, owner, sourceName,
    ///    markerInterface, markerMethod); an intermediate crate must have exactly
    ///    one matching imported contract; a repeated crate is a cycle error;
    ///    B's `reexports` must contain `(<provider extern name>, <markerInterface>)`
    ///    and `(<provider extern name>, <resolved function>)`, and no other re-export
    ///    (the extern name is the resolve dependency name B uses for its direct
    ///    provider: the provider's lib name unless B's Cargo.toml renames it);
    /// 5. exports: see [`Catalog::exports`].
    pub fn load(project: &Project) -> Result<Catalog> {
        let mut crates = Vec::new();
        for package in crate::discovery::binding_packages(&project.metadata) {
            let resources = crate::discovery::read_resources(package)?;
            crates.push(crate::binding::verify(package, resources)?);
        }
        Catalog::from_crates(crates, &project.metadata)
    }

    /// Builds a catalog from crates that already passed [`crate::binding::verify`]
    /// and runs steps 2-5 of [`Catalog::load`]. Used by `load` and by tests.
    pub fn from_crates(mut crates: Vec<BindingCrate>, metadata: &Metadata) -> Result<Catalog> {
        crates.sort_by(|a, b| {
            (&a.package_name, &a.version, &a.package_id).cmp(&(
                &b.package_name,
                &b.version,
                &b.package_id,
            ))
        });
        let mut by_package = BTreeMap::new();
        let mut by_extension: BTreeMap<String, BindingId> = BTreeMap::new();
        for (id, binding) in crates.iter().enumerate() {
            if by_package.insert(binding.package_id.clone(), id).is_some() {
                return Err(ProfilerError::new(
                    Stage::Bindings,
                    format!("the package {} appears twice", binding.package_id),
                ));
            }
            if let Some(&other) = by_extension.get(&binding.extension_id) {
                return Err(ProfilerError::new(
                    Stage::Bindings,
                    format!(
                        "{} is supplied by two binding crates: {} and {}",
                        binding.extension_id, crates[other].label, binding.label
                    ),
                ));
            }
            by_extension.insert(binding.extension_id.clone(), id);
        }
        let mut catalog = Catalog {
            crates,
            by_package,
            by_extension,
            exports: Vec::new(),
        };
        for id in 0..catalog.crates.len() {
            catalog.check_closure(id, metadata)?;
        }
        let mut resolved = Vec::new();
        for id in 0..catalog.crates.len() {
            resolved.push(catalog.resolve_imports(id, metadata)?);
        }
        for (id, contracts) in resolved.iter().enumerate() {
            let exports = catalog.build_exports(id, contracts)?;
            catalog.exports.push(exports);
        }
        Ok(catalog)
    }

    pub fn get(&self, id: BindingId) -> &BindingCrate {
        &self.crates[id]
    }

    /// The binding crate for a cargo package id.
    pub fn by_package_id(&self, package_id: &str) -> Option<BindingId> {
        self.by_package.get(package_id).copied()
    }

    /// The binding crate whose root extension has this id.
    pub fn by_extension(&self, extension_id: &str) -> Option<BindingId> {
        self.by_extension.get(extension_id).copied()
    }

    /// The names `<lib>::<name>` of a crate: its own declaration functions and
    /// marker traits, re-exported functions and traits (resolved to the owning
    /// crate), every `types[].nativeName`, `Declaration`, and `JsonValue` when the
    /// crate defines it. Nothing else is public in a generated crate.
    pub fn exports(&self, id: BindingId) -> &BTreeMap<String, Export> {
        &self.exports[id]
    }

    /// Extension closure of some crates: the crates themselves plus every crate
    /// that supplies an entry of their `model.extensions`, sorted.
    pub fn model_closure(&self, roots: &BTreeSet<BindingId>) -> BTreeSet<BindingId> {
        let mut closure = BTreeSet::new();
        let mut queue: Vec<BindingId> = roots.iter().copied().collect();
        while let Some(id) = queue.pop() {
            if id >= self.crates.len() || !closure.insert(id) {
                continue;
            }
            for entry in self.crates[id].model.get_seq("extensions") {
                if let Some(supplier) = entry.get_str("id").and_then(|e| self.by_extension(e)) {
                    queue.push(supplier);
                }
            }
        }
        closure
    }

    /// The `verify-bindings` list, sorted by (package, version).
    pub fn summary(&self, project: &Project) -> Vec<VerifiedBinding> {
        let direct: BTreeSet<&str> = project
            .members
            .iter()
            .filter_map(|m| project.metadata.node(m))
            .flat_map(|node| node.deps.iter().map(|d| d.pkg.as_str()))
            .collect();
        let mut list: Vec<VerifiedBinding> = self
            .crates
            .iter()
            .map(|b| VerifiedBinding {
                package: b.package_name.clone(),
                version: b.version.clone(),
                extension: b.extension_id.clone(),
                direct: direct.contains(b.package_id.as_str()),
            })
            .collect();
        list.sort();
        list
    }

    /// Step 3 of [`Catalog::load`] for one crate.
    fn check_closure(&self, id: BindingId, metadata: &Metadata) -> Result<()> {
        let b = &self.crates[id];
        let fail = |message: String| ProfilerError::at(Stage::Bindings, &b.label, message);
        let entries = b.model.get_seq("extensions");
        let ids: BTreeSet<&str> = entries.iter().filter_map(|e| e.get_str("id")).collect();
        let mut expected_edges = BTreeSet::new();
        for entry in entries {
            let Some(ext_id) = entry.get_str("id") else {
                return Err(fail(
                    "the model has an extensions entry without an id".to_owned(),
                ));
            };
            let deps = string_set(entry.get("dependencies"));
            for dep in &deps {
                if !ids.contains(dep.as_str()) {
                    return Err(fail(format!(
                        "the model says {ext_id} depends on {dep}, which is not in the model extensions"
                    )));
                }
                expected_edges.insert((ext_id.to_owned(), dep.clone()));
            }
            let supplier = if ext_id == b.extension_id {
                id
            } else {
                let Some(s) = self.by_extension(ext_id) else {
                    return Err(fail(format!(
                        "the dependency {ext_id} of {} has no binding crate in the project",
                        b.label
                    )));
                };
                let supplier = &self.crates[s];
                if entry.get_str("version") != Some(supplier.extension_version.as_str())
                    || entry.get_str("semanticSha256") != Some(supplier.extension_sha256.as_str())
                {
                    return Err(fail(format!(
                        "{} differs from the extension {ext_id} that {} was generated against",
                        supplier.label, b.label
                    )));
                }
                if !reaches(metadata, &b.package_id, &supplier.package_id) {
                    return Err(fail(format!(
                        "{} is not a dependency of {}",
                        supplier.label, b.label
                    )));
                }
                s
            };
            let defined = string_set(
                self.crates[supplier]
                    .extension
                    .get("spec")
                    .and_then(|spec| spec.get("dependencies")),
            );
            if deps != defined {
                return Err(fail(format!(
                    "the model of {} lists dependencies for {ext_id} that differ from its extension definition",
                    b.label
                )));
            }
        }
        let mut edges = BTreeSet::new();
        for edge in b.model.get_seq("dependencyEdges") {
            let (Some(from), Some(to)) = (edge.get_str("from"), edge.get_str("to")) else {
                return Err(fail(
                    "the model has a dependency edge without from or to".to_owned(),
                ));
            };
            edges.insert((from.to_owned(), to.to_owned()));
        }
        if edges != expected_edges {
            return Err(fail(format!(
                "the dependencyEdges of the model of {} do not match the extension dependencies",
                b.label
            )));
        }
        if has_cycle(&edges) {
            return Err(fail(format!(
                "the extension dependencies in the model of {} form a cycle",
                b.label
            )));
        }
        Ok(())
    }

    /// Step 4 of [`Catalog::load`] for one crate: each imported contract
    /// resolved to (owner crate, declaration index, direct provider extern name).
    fn resolve_imports(
        &self,
        id: BindingId,
        metadata: &Metadata,
    ) -> Result<Vec<(BindingId, usize, String)>> {
        let b = &self.crates[id];
        let fail = |message: String| ProfilerError::at(Stage::Bindings, &b.label, message);
        let mut resolved = Vec::new();
        for contract in &b.imported {
            let (first, extern_name) = self
                .provider(id, &contract.provider_package, metadata)
                .map_err(|m| {
                    fail(format!(
                        "the imported declaration {} {m}",
                        contract.source_name
                    ))
                })?;
            let mut visited = BTreeSet::from([id]);
            let mut current = first;
            let found = loop {
                if !visited.insert(current) {
                    return Err(fail(format!(
                        "the imported declaration {} is re-exported in a cycle",
                        contract.source_name
                    )));
                }
                let c = &self.crates[current];
                if c.extension_id == contract.owner {
                    let matches: Vec<usize> = c
                        .declarations
                        .iter()
                        .enumerate()
                        .filter(|(_, d)| {
                            d.coordinate == contract.coordinate
                                && d.owner == contract.owner
                                && d.source_name == contract.source_name
                                && d.marker_interface == contract.marker_interface
                                && d.marker_method == contract.marker_method
                        })
                        .map(|(i, _)| i)
                        .collect();
                    match matches.as_slice() {
                        [index] => break (current, *index),
                        _ => {
                            return Err(fail(format!(
                                "the imported declaration {} is not declared the same way by {}",
                                contract.source_name, c.label
                            )));
                        }
                    }
                }
                let next: Vec<&crate::binding::ImportedContract> = c
                    .imported
                    .iter()
                    .filter(|i| {
                        i.coordinate == contract.coordinate
                            && i.owner == contract.owner
                            && i.source_name == contract.source_name
                            && i.marker_interface == contract.marker_interface
                            && i.marker_method == contract.marker_method
                    })
                    .collect();
                let [step] = next.as_slice() else {
                    return Err(fail(format!(
                        "the imported declaration {} is neither declared nor imported once by {}",
                        contract.source_name, c.label
                    )));
                };
                current = self
                    .provider(current, &step.provider_package, metadata)
                    .map_err(|m| {
                        ProfilerError::at(
                            Stage::Bindings,
                            &c.label,
                            format!("the imported declaration {} {m}", contract.source_name),
                        )
                    })?
                    .0;
            };
            resolved.push((found.0, found.1, extern_name));
        }

        // The re-exports in bindings.rs must be exactly the resolved contracts.
        let mut expected = BTreeSet::new();
        for (contract, (owner, index, extern_name)) in b.imported.iter().zip(&resolved) {
            let function = &self.crates[*owner].declarations[*index].function;
            expected.insert((extern_name.clone(), contract.marker_interface.clone()));
            expected.insert((extern_name.clone(), function.clone()));
        }
        let at = format!("{}/src/bindings.rs", b.label);
        let mut actual = BTreeSet::new();
        for r in &b.reexports {
            let key = (r.krate.clone(), r.name.clone());
            if !expected.contains(&key) {
                return Err(ProfilerError::at(
                    Stage::Bindings,
                    at,
                    format!(
                        "src/bindings.rs re-exports {}::{}, which is not an imported declaration of the binding manifest",
                        r.krate, r.name
                    ),
                ));
            }
            actual.insert(key);
        }
        if let Some((krate, name)) = expected.difference(&actual).next() {
            return Err(ProfilerError::at(
                Stage::Bindings,
                at,
                format!("src/bindings.rs does not re-export {krate}::{name}"),
            ));
        }
        Ok(resolved)
    }

    /// The binding crate that `id` depends on (normal dependency) with this
    /// package name, and the extern name `id` uses for it.
    fn provider(
        &self,
        id: BindingId,
        package_name: &str,
        metadata: &Metadata,
    ) -> std::result::Result<(BindingId, String), String> {
        let candidates: Vec<(BindingId, &str)> = metadata
            .normal_deps(&self.crates[id].package_id)
            .into_iter()
            .filter_map(|(extern_name, pkg)| {
                let provider = self.by_package_id(pkg)?;
                (self.crates[provider].package_name == package_name)
                    .then_some((provider, extern_name))
            })
            .collect();
        match candidates.as_slice() {
            [(provider, extern_name)] => Ok((*provider, (*extern_name).to_owned())),
            [] => Err(format!(
                "names the provider {package_name}, which is not a binding crate dependency of {}",
                self.crates[id].label
            )),
            _ => Err(format!(
                "names the provider {package_name}, which {} depends on more than once",
                self.crates[id].label
            )),
        }
    }

    /// Step 5 of [`Catalog::load`] for one crate.
    fn build_exports(
        &self,
        id: BindingId,
        contracts: &[(BindingId, usize, String)],
    ) -> Result<BTreeMap<String, Export>> {
        let b = &self.crates[id];
        let mut exports = BTreeMap::new();
        let mut add = |name: &str, export: Export| -> Result<()> {
            if exports.insert(name.to_owned(), export).is_some() {
                return Err(ProfilerError::at(
                    Stage::Bindings,
                    &b.label,
                    format!("{} exports the name {name} twice", b.label),
                ));
            }
            Ok(())
        };
        for (index, d) in b.declarations.iter().enumerate() {
            add(&d.function, Export::Declaration { owner: id, index })?;
            add(
                &d.marker_interface,
                Export::MarkerTrait { owner: id, index },
            )?;
        }
        for (contract, (owner, index, _)) in b.imported.iter().zip(contracts) {
            let function = &self.crates[*owner].declarations[*index].function;
            add(
                function,
                Export::Declaration {
                    owner: *owner,
                    index: *index,
                },
            )?;
            add(
                &contract.marker_interface,
                Export::MarkerTrait {
                    owner: *owner,
                    index: *index,
                },
            )?;
        }
        for name in b.types.keys() {
            add(name, Export::Type(name.clone()))?;
        }
        // check_symbols requires `pub struct Declaration` exactly when the crate
        // has declarations of its own.
        if !b.declarations.is_empty() {
            add("Declaration", Export::DeclarationStruct)?;
        }
        if b.has_json_value {
            add("JsonValue", Export::JsonValue)?;
        }
        Ok(exports)
    }
}

/// A sequence of strings as a set; absent or not a sequence gives an empty set.
fn string_set(value: Option<&Value>) -> BTreeSet<String> {
    value
        .and_then(Value::as_seq)
        .unwrap_or(&[])
        .iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect()
}

/// True when `to` is reachable from `from` through normal resolve dependencies.
fn reaches(metadata: &Metadata, from: &str, to: &str) -> bool {
    let mut seen = BTreeSet::new();
    let mut queue = vec![from];
    while let Some(id) = queue.pop() {
        if !seen.insert(id) {
            continue;
        }
        for (_, dep) in metadata.normal_deps(id) {
            if dep == to {
                return true;
            }
            queue.push(dep);
        }
    }
    false
}

fn has_cycle(edges: &BTreeSet<(String, String)>) -> bool {
    // Repeatedly remove nodes without outgoing edges; anything left is on a cycle.
    let mut remaining: BTreeSet<(&str, &str)> = edges
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    loop {
        let sources: BTreeSet<&str> = remaining.iter().map(|(a, _)| *a).collect();
        let before = remaining.len();
        remaining.retain(|(_, to)| sources.contains(to));
        if remaining.is_empty() {
            return false;
        }
        if remaining.len() == before {
            return true;
        }
    }
}

/// The result of `verify-bindings`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifyReport {
    /// The canonical project root.
    pub project: PathBuf,
    /// One entry per verified binding crate, sorted by (package, version).
    pub bindings: Vec<VerifiedBinding>,
}

impl VerifyReport {
    /// One line per crate:
    /// `<package>@<version> <extension id>[ (dependency)]`, each ending in a newline.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for b in &self.bindings {
            out.push_str(&format!("{}@{} {}", b.package, b.version, b.extension));
            if !b.direct {
                out.push_str(" (dependency)");
            }
            out.push('\n');
        }
        out
    }

    /// `{"project": "<root>", "bindings": [{"package", "version", "extension", "direct"}]}`,
    /// in that key order (print it with [`crate::canonical::json_text`]).
    pub fn json(&self) -> Value {
        let mut root = Map::new();
        root.insert(
            "project",
            Value::String(self.project.to_string_lossy().into_owned()),
        );
        let bindings = self
            .bindings
            .iter()
            .map(|b| {
                let mut entry = Map::new();
                entry.insert("package", Value::String(b.package.clone()));
                entry.insert("version", Value::String(b.version.clone()));
                entry.insert("extension", Value::String(b.extension.clone()));
                entry.insert("direct", Value::Bool(b.direct));
                Value::Map(entry)
            })
            .collect();
        root.insert("bindings", Value::Seq(bindings));
        Value::Map(root)
    }
}

/// The `verify-bindings` command without its output: checks the core schema
/// pin, loads the project, verifies every binding crate and the catalog-wide
/// rules, and lists the crates.
pub fn verify_bindings(project_dir: &Path) -> Result<VerifyReport> {
    crate::schema::check_core_pin()?;
    let project = crate::discovery::load_project(project_dir)?;
    let catalog = Catalog::load(&project)?;
    Ok(VerifyReport {
        bindings: catalog.summary(&project),
        project: project.root,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::testkit::{Sandbox, path_dependency};

    /// `additive-field` imports the declaration `service` from its base.
    const FIELD: &str = "rc-conformance-additive-field";
    const BASE: &str = "rc-conformance-additive-field-base";
    /// `documented-dependent` imports three declarations from
    /// `documented-extension`.
    const DEPENDENT: &str = "rc-conformance-documented-dependent";
    const DOCUMENTED: &str = "rc-conformance-documented-extension";

    const BASE_ID: &str = "https://runtimeconditions.io/conformance/additive-field-base:1.0.0";
    const DOCUMENTED_ID: &str =
        "https://runtimeconditions.io/conformance/documented-extension:1.0.0";

    /// A workload that uses `documented-dependent` directly and
    /// `documented-extension` only through it, plus `additive-field` under a
    /// renamed dependency (and its base only through it).
    fn sandbox() -> Sandbox {
        let sandbox = Sandbox::new(&[
            "additive-field-base",
            "additive-field",
            "documented-extension",
            "documented-dependent",
        ]);
        sandbox.workload(&format!(
            "{}svc = {{ package = \"{FIELD}\", path = \"../crates/additive-field\" }}\n",
            path_dependency("documented-dependent")
        ));
        sandbox
    }

    fn id_of(catalog: &Catalog, name: &str) -> BindingId {
        catalog
            .crates
            .iter()
            .position(|b| b.package_name == name)
            .unwrap()
    }

    fn verified(sandbox: &Sandbox) -> (Project, Vec<BindingCrate>) {
        let project = sandbox.project();
        let crates = Catalog::load(&project).unwrap().crates;
        (project, crates)
    }

    fn edit(
        crates: &[BindingCrate],
        name: &str,
        change: impl Fn(&mut BindingCrate),
    ) -> Vec<BindingCrate> {
        let mut crates = crates.to_vec();
        for b in crates.iter_mut().filter(|b| b.package_name == name) {
            change(b);
        }
        crates
    }

    #[test]
    fn loads_and_indexes() {
        let sandbox = sandbox();
        let project = sandbox.project();
        let catalog = Catalog::load(&project).unwrap();
        let names: Vec<&str> = catalog
            .crates
            .iter()
            .map(|b| b.package_name.as_str())
            .collect();
        assert_eq!(names, [FIELD, BASE, DEPENDENT, DOCUMENTED]);
        let documented = id_of(&catalog, DOCUMENTED);
        let dependent = id_of(&catalog, DEPENDENT);
        assert_eq!(
            catalog.by_package_id(&catalog.get(dependent).package_id),
            Some(dependent)
        );
        assert_eq!(catalog.by_extension(DOCUMENTED_ID), Some(documented));
        assert_eq!(catalog.by_extension("https://example.com/none"), None);

        // Re-exported declarations point at their position in the owning crate.
        let exports = catalog.exports(dependent);
        assert_eq!(
            exports["api"],
            Export::Declaration {
                owner: documented,
                index: 0
            }
        );
        assert_eq!(
            exports["datastore"],
            Export::Declaration {
                owner: documented,
                index: 2
            }
        );
        assert_eq!(
            exports["CacheField"],
            Export::MarkerTrait {
                owner: documented,
                index: 1
            }
        );
        assert_eq!(
            exports["HttpConfiguration"],
            Export::Type("HttpConfiguration".to_owned())
        );
        assert!(!exports.contains_key("Declaration"));
        assert!(!exports.contains_key("JsonValue"));

        let exports = catalog.exports(documented);
        assert_eq!(
            exports["api"],
            Export::Declaration {
                owner: documented,
                index: 0
            }
        );
        assert_eq!(
            exports["ApiField"],
            Export::MarkerTrait {
                owner: documented,
                index: 0
            }
        );
        assert_eq!(exports["Declaration"], Export::DeclarationStruct);
        assert_eq!(exports["Http"], Export::Type("Http".to_owned()));
        assert_eq!(
            exports.len(),
            catalog.get(documented).types.len()
                + 2 * catalog.get(documented).declarations.len()
                + 1
        );

        let field = id_of(&catalog, FIELD);
        let base = id_of(&catalog, BASE);
        assert_eq!(
            catalog.model_closure(&BTreeSet::from([dependent])),
            BTreeSet::from([documented, dependent])
        );
        assert_eq!(
            catalog.model_closure(&BTreeSet::from([documented])),
            BTreeSet::from([documented])
        );
        assert_eq!(
            catalog.model_closure(&BTreeSet::from([field, documented])),
            BTreeSet::from([field, base, documented])
        );
    }

    #[test]
    fn json_value_is_exported_when_the_crate_defines_it() {
        let sandbox = sandbox();
        let (project, crates) = verified(&sandbox);
        let changed = edit(&crates, BASE, |b| b.has_json_value = true);
        let catalog = Catalog::from_crates(changed, &project.metadata).unwrap();
        let base = id_of(&catalog, BASE);
        assert_eq!(catalog.exports(base)["JsonValue"], Export::JsonValue);
        assert!(
            !catalog
                .exports(id_of(&catalog, FIELD))
                .contains_key("JsonValue")
        );
    }

    #[test]
    fn summary_marks_direct_dependencies() {
        let sandbox = sandbox();
        let project = sandbox.project();
        let catalog = Catalog::load(&project).unwrap();
        let summary = catalog.summary(&project);
        let rows: Vec<(String, bool)> = summary
            .iter()
            .map(|b| (b.package.clone(), b.direct))
            .collect();
        assert_eq!(
            rows,
            [
                (FIELD.to_owned(), true),
                (BASE.to_owned(), false),
                (DEPENDENT.to_owned(), true),
                (DOCUMENTED.to_owned(), false)
            ]
        );
        assert_eq!(summary[1].extension, BASE_ID);
    }

    #[test]
    fn verify_bindings_reports_text_and_json() {
        let sandbox = sandbox();
        let report = verify_bindings(&sandbox.app()).unwrap();
        assert_eq!(report.project, sandbox.app().canonicalize().unwrap());
        assert_eq!(
            report.text(),
            "rc-conformance-additive-field@1.0.0 https://runtimeconditions.io/conformance/additive-field:1.0.0\n\
             rc-conformance-additive-field-base@1.0.0 https://runtimeconditions.io/conformance/additive-field-base:1.0.0 (dependency)\n\
             rc-conformance-documented-dependent@1.0.0 https://runtimeconditions.io/conformance/documented-dependent:1.0.0\n\
             rc-conformance-documented-extension@1.0.0 https://runtimeconditions.io/conformance/documented-extension:1.0.0 (dependency)\n"
        );
        let json = report.json();
        let keys: Vec<&String> = json.as_map().unwrap().keys().collect();
        assert_eq!(keys, ["project", "bindings"]);
        let second = &json.get_seq("bindings")[1];
        let keys: Vec<&String> = second.as_map().unwrap().keys().collect();
        assert_eq!(keys, ["package", "version", "extension", "direct"]);
        assert_eq!(second.get("direct"), Some(&Value::Bool(false)));
    }

    #[test]
    fn a_project_without_binding_crates_has_an_empty_catalog() {
        let sandbox = Sandbox::new(&[]);
        sandbox.workload("");
        let report = verify_bindings(&sandbox.app()).unwrap();
        assert!(report.bindings.is_empty());
        assert_eq!(report.text(), "");
    }

    #[test]
    fn duplicate_extension_suppliers_are_rejected() {
        let sandbox = sandbox();
        let (project, crates) = verified(&sandbox);
        let mut crates = crates;
        let mut copy = crates
            .iter()
            .find(|b| b.package_name == BASE)
            .unwrap()
            .clone();
        copy.package_name = format!("{BASE}-copy");
        copy.package_id = "copy".to_owned();
        copy.label = format!("{BASE}-copy@1.0.0");
        crates.push(copy);
        let err = Catalog::from_crates(crates, &project.metadata).unwrap_err();
        assert_eq!(err.stage, crate::error::Stage::Bindings);
        assert_eq!(
            err.message,
            format!(
                "{BASE_ID} is supplied by two binding crates: {BASE}@1.0.0 and {BASE}-copy@1.0.0"
            )
        );
    }

    #[test]
    fn closure_needs_every_extension() {
        let sandbox = sandbox();
        let (project, crates) = verified(&sandbox);
        let without_base: Vec<BindingCrate> = crates
            .iter()
            .filter(|b| b.package_name != BASE)
            .cloned()
            .collect();
        let err = Catalog::from_crates(without_base, &project.metadata).unwrap_err();
        assert_eq!(err.location.as_deref(), Some(&*format!("{FIELD}@1.0.0")));
        assert_eq!(
            err.message,
            format!(
                "the dependency {BASE_ID} of {FIELD}@1.0.0 has no binding crate in the project"
            )
        );

        let changed = edit(&crates, BASE, |b| b.extension_sha256 = "0".repeat(64));
        let err = Catalog::from_crates(changed, &project.metadata).unwrap_err();
        assert_eq!(
            err.message,
            format!(
                "{BASE}@1.0.0 differs from the extension {BASE_ID} that {FIELD}@1.0.0 was generated against"
            )
        );

        let mut metadata = project.metadata.clone();
        let field_id = crates
            .iter()
            .find(|b| b.package_name == FIELD)
            .unwrap()
            .package_id
            .clone();
        for node in metadata.resolve.iter_mut().filter(|n| n.id == field_id) {
            node.deps.clear();
        }
        let err = Catalog::from_crates(crates.clone(), &metadata).unwrap_err();
        assert_eq!(
            err.message,
            format!("{BASE}@1.0.0 is not a dependency of {FIELD}@1.0.0")
        );
    }

    /// The three-level chain leaf, middle, root. The emitter writes the
    /// middle crate in a form that verification rejects (see `REJECTED` in
    /// the binding tests), so the root's closure misses the middle.
    #[test]
    fn closure_needs_the_middle_of_a_chain() {
        const ROOT: &str = "rc-conformance-transitive-root";
        const MIDDLE_ID: &str = "https://runtimeconditions.io/conformance/transitive-middle:1.0.0";
        let sandbox = Sandbox::new(&["transitive-leaf", "transitive-middle", "transitive-root"]);
        sandbox.workload(&path_dependency("transitive-root"));
        let project = sandbox.project();

        let err = Catalog::load(&project).unwrap_err();
        assert_eq!(
            err.location.as_deref(),
            Some("rc-conformance-transitive-middle@1.0.0")
        );
        assert_eq!(
            err.message,
            "the type Process has parts that do not fit its construct"
        );

        let crates: Vec<BindingCrate> = crate::discovery::binding_packages(&project.metadata)
            .into_iter()
            .filter(|p| p.name != "rc-conformance-transitive-middle")
            .map(|p| {
                let resources = crate::discovery::read_resources(p).unwrap();
                crate::binding::verify(p, resources).unwrap()
            })
            .collect();
        assert_eq!(crates.len(), 2);
        let err = Catalog::from_crates(crates, &project.metadata).unwrap_err();
        assert_eq!(err.location.as_deref(), Some(&*format!("{ROOT}@1.0.0")));
        assert_eq!(
            err.message,
            format!(
                "the dependency {MIDDLE_ID} of {ROOT}@1.0.0 has no binding crate in the project"
            )
        );
    }

    #[test]
    fn model_dependencies_must_match_definitions() {
        let sandbox = sandbox();
        let (project, crates) = verified(&sandbox);
        let changed = edit(&crates, FIELD, |b| {
            if let Value::Map(model) = &mut b.model {
                model.insert("dependencyEdges", Value::Seq(Vec::new()));
            }
        });
        let err = Catalog::from_crates(changed, &project.metadata).unwrap_err();
        assert_eq!(
            err.message,
            format!(
                "the dependencyEdges of the model of {FIELD}@1.0.0 do not match the extension dependencies"
            )
        );

        let changed = edit(&crates, BASE, |b| {
            if let Value::Map(ext) = &mut b.extension
                && let Some(Value::Map(spec)) = ext.get_mut("spec")
            {
                spec.insert(
                    "dependencies",
                    Value::Seq(vec![Value::String("https://example.com/x".to_owned())]),
                );
            }
        });
        let err = Catalog::from_crates(changed, &project.metadata).unwrap_err();
        assert!(
            err.message
                .contains("that differ from its extension definition"),
            "{}",
            err.message
        );
    }

    #[test]
    fn imported_contracts_and_reexports_are_checked() {
        let sandbox = sandbox();
        let (project, crates) = verified(&sandbox);
        let base_lib = "rc_conformance_additive_field_base";

        let changed = edit(&crates, FIELD, |b| b.reexports.pop().map(|_| ()).unwrap());
        let err = Catalog::from_crates(changed, &project.metadata).unwrap_err();
        assert_eq!(
            err.location.as_deref(),
            Some(&*format!("{FIELD}@1.0.0/src/bindings.rs"))
        );
        assert_eq!(
            err.message,
            format!("src/bindings.rs does not re-export {base_lib}::service")
        );

        let changed = edit(&crates, FIELD, |b| {
            b.reexports.push(crate::binding::Reexport {
                krate: base_lib.to_owned(),
                name: "Http".to_owned(),
            })
        });
        let err = Catalog::from_crates(changed, &project.metadata).unwrap_err();
        assert!(
            err.message
                .starts_with(&format!("src/bindings.rs re-exports {base_lib}::Http")),
            "{}",
            err.message
        );

        let changed = edit(&crates, FIELD, |b| {
            b.imported[0].provider_package = DOCUMENTED.to_owned()
        });
        let err = Catalog::from_crates(changed, &project.metadata).unwrap_err();
        assert_eq!(
            err.message,
            format!(
                "the imported declaration service names the provider {DOCUMENTED}, which is not a binding crate dependency of {FIELD}@1.0.0"
            )
        );

        let changed = edit(&crates, FIELD, |b| {
            b.imported[0].marker_method = "rc_marker_0000000000000000".to_owned()
        });
        let err = Catalog::from_crates(changed, &project.metadata).unwrap_err();
        assert_eq!(
            err.message,
            format!(
                "the imported declaration service is not declared the same way by {BASE}@1.0.0"
            )
        );
    }

    #[test]
    fn cycles_in_edges_are_found() {
        let edge = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        assert!(!has_cycle(&BTreeSet::from([
            edge("a", "b"),
            edge("b", "c"),
            edge("a", "c")
        ])));
        assert!(has_cycle(&BTreeSet::from([edge("a", "b"), edge("b", "a")])));
        assert!(has_cycle(&BTreeSet::from([edge("a", "a")])));
        assert!(!has_cycle(&BTreeSet::new()));
    }
}
