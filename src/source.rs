//! Loads the user's crates: walks each target's module tree from its
//! `src_path`, parses every file with syn, and applies the cfg policy.
//! Nothing is built or run.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use crate::cargo::PackageId;
use crate::discovery::Project;
use crate::error::{ProfilerError, Result, Stage};

/// A position in the project's source, 1-based.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SourcePos {
    /// Path relative to `--project`, `/` separators.
    pub file: String,
    pub line: usize,
    pub column: usize,
}

impl fmt::Display for SourcePos {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}", self.file, self.line, self.column)
    }
}

/// One parsed file.
#[derive(Clone, Debug)]
pub struct SourceFile {
    /// Relative to `--project`, `/` separators.
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub ast: syn::File,
}

/// Index of a module in [`UserCrate::modules`]. The crate root is 0.
pub type ModuleId = usize;

/// A module: a file module or an inline `mod x { .. }`.
#[derive(Clone, Debug)]
pub struct Module {
    pub id: ModuleId,
    /// Empty for the crate root.
    pub name: String,
    pub parent: Option<ModuleId>,
    /// Index in [`UserCrate::files`] of the file that holds this module's items.
    pub file: usize,
    /// The module's items, in source order, with `#[cfg(test)]` items removed.
    /// A `mod` item stays in the list; its contents are in the child module.
    pub items: Vec<syn::Item>,
    /// Child modules by name.
    pub children: BTreeMap<String, ModuleId>,
    /// When this module, or an ancestor, is under a cfg other than test
    /// (`#[cfg(..)]` on the `mod` item, or `#![cfg(..)]` inside it), the position
    /// of the outermost such attribute. A declaration inside is an error.
    pub cfg: Option<SourcePos>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CrateKind {
    Lib,
    Bin,
}

/// One lib or bin target of a workspace member under `--project`.
#[derive(Clone, Debug)]
pub struct UserCrate {
    pub package_id: PackageId,
    pub package_name: String,
    /// The target name with `-` replaced by `_`.
    pub crate_name: String,
    pub kind: CrateKind,
    pub edition: String,
    /// Files in the order they were first reached.
    pub files: Vec<SourceFile>,
    /// `modules[0]` is the crate root.
    pub modules: Vec<Module>,
    /// Extern prelude from cargo: the extern names of normal dependencies
    /// (`resolve.nodes[].deps[].name`, renames included) to package ids. A bin
    /// target also gets its own package's lib under the lib's name.
    /// `extern crate x as y;` at the crate root is handled by the resolver.
    pub extern_names: BTreeMap<String, PackageId>,
}

impl UserCrate {
    /// The position of a span start inside a module's file
    /// (proc-macro2 span-locations; the 0-based column is printed +1).
    pub fn pos(&self, module: ModuleId, span: proc_macro2::Span) -> SourcePos {
        let start = span.start();
        SourcePos {
            file: self.files[self.modules[module].file].rel_path.clone(),
            line: start.line,
            column: start.column + 1,
        }
    }
}

/// How a cfg-like attribute list affects an item.
#[derive(Clone, Copy, Debug)]
pub enum CfgStatus {
    /// No `cfg` or `cfg_attr`.
    Always,
    /// `#[cfg(test)]`, `#[cfg(all(.., test, ..))]` or `#[test]`: the item is skipped.
    TestOnly,
    /// Any other `cfg`, or a `cfg_attr` that adds anything other than lint,
    /// doc, inline, must_use, deprecated or derive attributes; the span is the
    /// attribute's.
    Conditional(proc_macro2::Span),
}

/// Attributes a `cfg_attr` may add without changing which code is compiled.
const HARMLESS_ATTRIBUTES: &[&str] = &[
    "allow",
    "warn",
    "deny",
    "forbid",
    "expect",
    "doc",
    "inline",
    "cold",
    "must_use",
    "deprecated",
    "derive",
];

/// Reads the cfg attributes of an item, statement, expression or field.
/// `TestOnly` wins over `Conditional`; the first conditional attribute is reported.
pub fn cfg_status(attrs: &[syn::Attribute]) -> CfgStatus {
    let mut status = CfgStatus::Always;
    for attr in attrs {
        let span = attr.pound_token.span;
        let path = attr.path();
        if path.is_ident("test") && matches!(attr.meta, syn::Meta::Path(_)) {
            return CfgStatus::TestOnly;
        }
        if path.is_ident("cfg") {
            let predicate = match &attr.meta {
                syn::Meta::List(list) => list.parse_args::<syn::Meta>().ok(),
                _ => None,
            };
            if predicate.as_ref().is_some_and(requires_test) {
                return CfgStatus::TestOnly;
            }
            if matches!(status, CfgStatus::Always) {
                status = CfgStatus::Conditional(span);
            }
        } else if path.is_ident("cfg_attr")
            && !cfg_attr_is_harmless(attr)
            && matches!(status, CfgStatus::Always)
        {
            status = CfgStatus::Conditional(span);
        }
    }
    status
}

/// True when a cfg predicate can only hold in a test build.
fn requires_test(meta: &syn::Meta) -> bool {
    match meta {
        syn::Meta::Path(path) => path.is_ident("test"),
        syn::Meta::List(list) if list.path.is_ident("all") => list
            .parse_args_with(
                syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
            )
            .map(|items| items.iter().any(requires_test))
            .unwrap_or(false),
        _ => false,
    }
}

/// The attributes a `cfg_attr` adds, or `None` when it cannot be parsed.
fn cfg_attr_contents(attr: &syn::Attribute) -> Option<Vec<syn::Meta>> {
    let syn::Meta::List(list) = &attr.meta else {
        return None;
    };
    let items = list
        .parse_args_with(syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)
        .ok()?;
    Some(items.into_iter().skip(1).collect())
}

fn cfg_attr_is_harmless(attr: &syn::Attribute) -> bool {
    match cfg_attr_contents(attr) {
        Some(added) => added.iter().all(|meta| {
            meta.path()
                .get_ident()
                .is_some_and(|ident| HARMLESS_ATTRIBUTES.contains(&ident.to_string().as_str()))
        }),
        None => false,
    }
}

/// True when the attributes hold a `#[cfg_attr(.., path = ..)]`.
fn has_cfg_attr_path(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg_attr")
            && cfg_attr_contents(attr)
                .is_none_or(|added| added.iter().any(|meta| meta.path().is_ident("path")))
    })
}

/// The value of `#[path = ".."]`, when present.
fn path_attribute(attrs: &[syn::Attribute]) -> Option<String> {
    attrs.iter().find_map(|attr| match &attr.meta {
        syn::Meta::NameValue(nv) if nv.path.is_ident("path") => match &nv.value {
            syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(s),
                ..
            }) => Some(s.value()),
            _ => None,
        },
        _ => None,
    })
}

/// The attributes of any item kind.
pub fn item_attrs(item: &syn::Item) -> &[syn::Attribute] {
    use syn::Item;
    match item {
        Item::Const(i) => &i.attrs,
        Item::Enum(i) => &i.attrs,
        Item::ExternCrate(i) => &i.attrs,
        Item::Fn(i) => &i.attrs,
        Item::ForeignMod(i) => &i.attrs,
        Item::Impl(i) => &i.attrs,
        Item::Macro(i) => &i.attrs,
        Item::Mod(i) => &i.attrs,
        Item::Static(i) => &i.attrs,
        Item::Struct(i) => &i.attrs,
        Item::Trait(i) => &i.attrs,
        Item::TraitAlias(i) => &i.attrs,
        Item::Type(i) => &i.attrs,
        Item::Union(i) => &i.attrs,
        Item::Use(i) => &i.attrs,
        _ => &[],
    }
}

/// A path relative to `root` with `/` separators; paths outside it stay absolute.
pub fn relative_path(root: &Path, path: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(rel) => rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/"),
        Err(_) => path.to_string_lossy().into_owned(),
    }
}

/// Loads every lib, bin and proc-macro target of every member in
/// `project.members` (test, bench, example and custom-build targets are
/// skipped). Sorted by (package name, Lib before Bin, crate name).
///
/// Module tree rules (stage `extract`, location = the name in the `mod` item):
/// - `mod x;` in a crate root or `mod.rs` file looks for `<dir>/x.rs` and
///   `<dir>/x/mod.rs`; in another file `<dir>/<stem>/x.rs` and
///   `<dir>/<stem>/x/mod.rs`; inline module names extend the directory;
/// - `#[path = ".."]` is honoured, relative to the directory rustc uses; a file
///   loaded this way owns its directory, like a `mod.rs` file;
/// - both candidates present: "both <a> and <b> exist for module x";
///   neither: "file not found for module x";
/// - every file must be inside the project root after canonicalization
///   ("<path> is outside the project");
/// - `#[cfg_attr(.., path = ..)]` on a `mod` item is an error;
/// - a file that does not parse: "syntax error: <syn message>" at its position;
/// - `#[cfg(test)]` items (including `mod tests;`, whose file is not read) are dropped.
pub fn load_crates(project: &Project) -> Result<Vec<UserCrate>> {
    let mut crates = Vec::new();
    for package in project.member_packages() {
        let deps = project.metadata.normal_deps(&package.id);
        let lib_name = package.lib_target().map(|t| t.name.replace('-', "_"));
        for target in &package.targets {
            let kind = if target.is_lib() {
                CrateKind::Lib
            } else if target.is_bin() {
                CrateKind::Bin
            } else {
                continue;
            };
            let mut extern_names: BTreeMap<String, PackageId> = deps
                .iter()
                .map(|(name, id)| ((*name).to_owned(), (*id).to_owned()))
                .collect();
            if kind == CrateKind::Bin
                && let Some(lib) = &lib_name
            {
                extern_names
                    .entry(lib.clone())
                    .or_insert_with(|| package.id.clone());
            }
            let (files, modules) = load_tree(&project.root, &target.src_path)?;
            crates.push(UserCrate {
                package_id: package.id.clone(),
                package_name: package.name.clone(),
                crate_name: target.name.replace('-', "_"),
                kind,
                edition: target.edition.clone(),
                files,
                modules,
                extern_names,
            });
        }
    }
    crates.sort_by(|a, b| {
        (&a.package_name, a.kind, &a.crate_name).cmp(&(&b.package_name, b.kind, &b.crate_name))
    });
    Ok(crates)
}

/// Loads the module tree of one target, starting at its root file.
/// `root` must be canonical.
pub fn load_tree(root: &Path, src_path: &Path) -> Result<(Vec<SourceFile>, Vec<Module>)> {
    let mut loader = Loader {
        root,
        files: Vec::new(),
        modules: Vec::new(),
    };
    let root_module = loader.file_module(String::new(), None, None, src_path, true, None)?;
    if root_module.is_none() {
        // `#![cfg(test)]` on the crate root: nothing is compiled outside tests.
        let file = loader.files.len().saturating_sub(1);
        loader.modules.push(Module {
            id: 0,
            name: String::new(),
            parent: None,
            file,
            items: Vec::new(),
            children: BTreeMap::new(),
            cfg: None,
        });
    }
    Ok((loader.files, loader.modules))
}

struct Loader<'r> {
    root: &'r Path,
    files: Vec<SourceFile>,
    modules: Vec<Module>,
}

/// Where the modules declared in a list of items are looked for.
struct Dirs {
    /// Base of `#[path]` values.
    path_base: PathBuf,
    /// Directory of `mod x;` without `#[path]`.
    child_dir: PathBuf,
}

impl Loader<'_> {
    fn display(&self, path: &Path) -> String {
        relative_path(self.root, path)
    }

    fn pos(&self, file: usize, span: proc_macro2::Span) -> SourcePos {
        let start = span.start();
        SourcePos {
            file: self.files[file].rel_path.clone(),
            line: start.line,
            column: start.column + 1,
        }
    }

    /// Reads and parses a file, or returns the index of a file already loaded.
    fn add_file(&mut self, path: &Path, at: Option<&SourcePos>) -> Result<usize> {
        let fail = |message: String| match at {
            Some(pos) => ProfilerError::at(Stage::Extract, pos.to_string(), message),
            None => ProfilerError::new(Stage::Extract, message),
        };
        let display = self.display(path);
        let canonical = std::fs::canonicalize(path)
            .map_err(|e| fail(format!("{display} cannot be read: {e}")))?;
        if !canonical.starts_with(self.root) {
            return Err(fail(format!(
                "{} is outside the project",
                canonical.display()
            )));
        }
        if let Some(index) = self.files.iter().position(|f| f.abs_path == canonical) {
            return Ok(index);
        }
        let rel_path = self.display(&canonical);
        let text = crate::read::read_utf8(&canonical, &rel_path, Stage::Extract)?;
        crate::read::check_nesting(&text, &rel_path, Stage::Extract)?;
        let ast = syn::parse_file(&text).map_err(|e| {
            let start = e.span().start();
            ProfilerError::at(
                Stage::Extract,
                format!("{rel_path}:{}:{}", start.line, start.column + 1),
                format!("syntax error: {e}"),
            )
        })?;
        self.files.push(SourceFile {
            rel_path,
            abs_path: canonical,
            ast,
        });
        Ok(self.files.len() - 1)
    }

    /// Loads a file module. `owns_dir` is true for a crate root, a `mod.rs`
    /// file, or a file named by `#[path]`. Returns `None` when the file starts
    /// with `#![cfg(test)]`.
    fn file_module(
        &mut self,
        name: String,
        parent: Option<ModuleId>,
        cfg: Option<SourcePos>,
        path: &Path,
        owns_dir: bool,
        at: Option<&SourcePos>,
    ) -> Result<Option<ModuleId>> {
        let file = self.add_file(path, at)?;
        let ast = self.files[file].ast.clone();
        let cfg = match cfg_status(&ast.attrs) {
            CfgStatus::TestOnly => return Ok(None),
            CfgStatus::Conditional(span) => cfg.or_else(|| Some(self.pos(file, span))),
            CfgStatus::Always => cfg,
        };
        let id = self.modules.len();
        self.modules.push(Module {
            id,
            name,
            parent,
            file,
            items: Vec::new(),
            children: BTreeMap::new(),
            cfg,
        });
        let abs = self.files[file].abs_path.clone();
        let dir = abs.parent().map(Path::to_path_buf).unwrap_or_default();
        let child_dir = if owns_dir {
            dir.clone()
        } else {
            let stem = abs
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            dir.join(stem)
        };
        let dirs = Dirs {
            path_base: dir,
            child_dir,
        };
        let items = self.items(id, file, ast.items, &dirs)?;
        self.modules[id].items = items;
        Ok(Some(id))
    }

    /// Filters the items of a module and loads the modules they declare.
    fn items(
        &mut self,
        module: ModuleId,
        file: usize,
        items: Vec<syn::Item>,
        dirs: &Dirs,
    ) -> Result<Vec<syn::Item>> {
        let mut out = Vec::with_capacity(items.len());
        for mut item in items {
            let item_cfg = match cfg_status(item_attrs(&item)) {
                CfgStatus::TestOnly => continue,
                CfgStatus::Conditional(span) => Some(self.pos(file, span)),
                CfgStatus::Always => None,
            };
            if let syn::Item::Mod(m) = &mut item {
                let name = syn::ext::IdentExt::unraw(&m.ident).to_string();
                let at = self.pos(file, m.ident.span());
                if has_cfg_attr_path(&m.attrs) {
                    return Err(ProfilerError::at(
                        Stage::Extract,
                        at.to_string(),
                        "a module path under #[cfg_attr(...)] cannot be read statically",
                    ));
                }
                let cfg = self.modules[module].cfg.clone().or(item_cfg);
                let path_attr = path_attribute(&m.attrs);
                let child = if let Some((_, inner)) = m.content.take() {
                    let dir = match &path_attr {
                        Some(p) => dirs.child_dir.join(p),
                        None => dirs.child_dir.join(&name),
                    };
                    let id = self.modules.len();
                    let inner_cfg = match cfg_status(&m.attrs) {
                        CfgStatus::Conditional(span) => cfg.or_else(|| Some(self.pos(file, span))),
                        _ => cfg,
                    };
                    self.modules.push(Module {
                        id,
                        name: name.clone(),
                        parent: Some(module),
                        file,
                        items: Vec::new(),
                        children: BTreeMap::new(),
                        cfg: inner_cfg,
                    });
                    let inner_dirs = Dirs {
                        path_base: dir.clone(),
                        child_dir: dir,
                    };
                    let items = self.items(id, file, inner, &inner_dirs)?;
                    self.modules[id].items = items;
                    // The contents live in the child module only.
                    m.content = Some((Default::default(), Vec::new()));
                    Some(id)
                } else {
                    let (path, owns_dir) = match &path_attr {
                        Some(p) => {
                            let path = dirs.path_base.join(p);
                            if !path.is_file() {
                                return Err(ProfilerError::at(
                                    Stage::Extract,
                                    at.to_string(),
                                    format!("file not found for module {name}"),
                                ));
                            }
                            (path, true)
                        }
                        None => {
                            let flat = dirs.child_dir.join(format!("{name}.rs"));
                            let nested = dirs.child_dir.join(&name).join("mod.rs");
                            match (flat.is_file(), nested.is_file()) {
                                (true, true) => {
                                    return Err(ProfilerError::at(
                                        Stage::Extract,
                                        at.to_string(),
                                        format!(
                                            "both {} and {} exist for module {name}",
                                            self.display(&flat),
                                            self.display(&nested)
                                        ),
                                    ));
                                }
                                (true, false) => (flat, false),
                                (false, true) => (nested, true),
                                (false, false) => {
                                    return Err(ProfilerError::at(
                                        Stage::Extract,
                                        at.to_string(),
                                        format!("file not found for module {name}"),
                                    ));
                                }
                            }
                        }
                    };
                    self.file_module(name.clone(), Some(module), cfg, &path, owns_dir, Some(&at))?
                };
                if let Some(child) = child {
                    self.modules[module].children.entry(name).or_insert(child);
                }
            }
            out.push(item);
        }
        Ok(out)
    }
}

#[cfg(test)]
pub(crate) mod testkit {
    use super::*;

    /// Writes files into a new temporary directory and loads `src/lib.rs` (or
    /// `src/main.rs` for a bin) as a crate with the given extern names.
    pub fn user_crate(
        files: &[(&str, &str)],
        kind: CrateKind,
        extern_names: &[(&str, &str)],
    ) -> Result<UserCrate> {
        let dir = tempfile::tempdir().unwrap();
        for (rel, text) in files {
            let path = dir.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let src = match kind {
            CrateKind::Lib => root.join("src/lib.rs"),
            CrateKind::Bin => root.join("src/main.rs"),
        };
        let (files, modules) = load_tree(&root, &src)?;
        Ok(UserCrate {
            package_id: "path+file:///app#app@0.1.0".to_owned(),
            package_name: "app".to_owned(),
            crate_name: "app".to_owned(),
            kind,
            edition: "2024".to_owned(),
            files,
            modules,
            extern_names: extern_names
                .iter()
                .map(|(n, id)| ((*n).to_owned(), (*id).to_owned()))
                .collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::testkit::user_crate;
    use super::*;

    fn lib(files: &[(&str, &str)]) -> Result<UserCrate> {
        user_crate(files, CrateKind::Lib, &[])
    }

    fn attrs(src: &str) -> Vec<syn::Attribute> {
        let item: syn::ItemFn = syn::parse_str(&format!("{src} fn f() {{}}")).unwrap();
        item.attrs
    }

    #[test]
    fn cfg_status_classifies_attributes() {
        assert!(matches!(cfg_status(&attrs("")), CfgStatus::Always));
        assert!(matches!(cfg_status(&attrs("#[inline]")), CfgStatus::Always));
        assert!(matches!(
            cfg_status(&attrs("#[cfg(test)]")),
            CfgStatus::TestOnly
        ));
        assert!(matches!(cfg_status(&attrs("#[test]")), CfgStatus::TestOnly));
        assert!(matches!(
            cfg_status(&attrs("#[cfg(all(unix, test))]")),
            CfgStatus::TestOnly
        ));
        assert!(matches!(
            cfg_status(&attrs("#[cfg(feature = \"x\")] #[cfg(test)]")),
            CfgStatus::TestOnly
        ));
        assert!(matches!(
            cfg_status(&attrs("#[cfg(any(unix, test))]")),
            CfgStatus::Conditional(_)
        ));
        assert!(matches!(
            cfg_status(&attrs("#[cfg(not(test))]")),
            CfgStatus::Conditional(_)
        ));
        assert!(matches!(
            cfg_status(&attrs("#[cfg_attr(test, allow(dead_code))]")),
            CfgStatus::Always
        ));
        assert!(matches!(
            cfg_status(&attrs("#[cfg_attr(feature = \"x\", some_macro)]")),
            CfgStatus::Conditional(_)
        ));
    }

    #[test]
    fn loads_file_and_inline_modules() {
        let krate = lib(&[
            (
                "src/lib.rs",
                "mod a;\nmod b;\nmod c { mod d; }\npub fn root() {}\n",
            ),
            ("src/a.rs", "mod inner;\n"),
            ("src/a/inner.rs", "pub const X: i64 = 1;\n"),
            ("src/b/mod.rs", "mod deep;\n"),
            ("src/b/deep.rs", "\n"),
            ("src/c/d.rs", "\n"),
        ])
        .unwrap();
        let names: Vec<(&str, Option<usize>, &str)> = krate
            .modules
            .iter()
            .map(|m| {
                (
                    m.name.as_str(),
                    m.parent,
                    krate.files[m.file].rel_path.as_str(),
                )
            })
            .collect();
        assert_eq!(
            names,
            vec![
                ("", None, "src/lib.rs"),
                ("a", Some(0), "src/a.rs"),
                ("inner", Some(1), "src/a/inner.rs"),
                ("b", Some(0), "src/b/mod.rs"),
                ("deep", Some(3), "src/b/deep.rs"),
                ("c", Some(0), "src/lib.rs"),
                ("d", Some(5), "src/c/d.rs"),
            ]
        );
        assert_eq!(krate.modules[0].children.get("a"), Some(&1));
        assert_eq!(krate.modules[0].items.len(), 4);
        // The inline module's items live in the child only.
        match &krate.modules[0].items[2] {
            syn::Item::Mod(m) => assert!(m.content.as_ref().unwrap().1.is_empty()),
            other => panic!("{other:?}"),
        }
        assert_eq!(krate.modules[5].items.len(), 1);
    }

    #[test]
    fn honours_path_attributes() {
        let krate = lib(&[
            (
                "src/lib.rs",
                "#[path = \"other/thing.rs\"]\nmod a;\nmod b;\n",
            ),
            ("src/other/thing.rs", "mod near;\n"),
            ("src/other/near.rs", "\n"),
            ("src/b.rs", "#[path = \"x.rs\"]\nmod y;\n"),
            ("src/x.rs", "\n"),
        ])
        .unwrap();
        let files: Vec<&str> = krate
            .modules
            .iter()
            .map(|m| krate.files[m.file].rel_path.as_str())
            .collect();
        assert_eq!(
            files,
            vec![
                "src/lib.rs",
                "src/other/thing.rs",
                "src/other/near.rs",
                "src/b.rs",
                "src/x.rs"
            ]
        );
    }

    #[test]
    fn drops_test_items_without_reading_their_files() {
        let krate = lib(&[(
            "src/lib.rs",
            "#[cfg(test)]\nmod tests;\n#[cfg(test)]\nfn helper() {}\n#[test]\nfn t() {}\nfn kept() {}\n",
        )])
        .unwrap();
        assert_eq!(krate.modules.len(), 1);
        assert_eq!(krate.modules[0].items.len(), 1);
    }

    #[test]
    fn records_cfg_of_modules() {
        let krate = lib(&[
            (
                "src/lib.rs",
                "#[cfg(feature = \"x\")]\nmod a;\nmod b;\nmod c { mod d {} }\n",
            ),
            ("src/a.rs", "mod inner { }\n"),
            ("src/b.rs", "#![cfg(unix)]\n"),
        ])
        .unwrap();
        let cfgs: Vec<Option<String>> = krate
            .modules
            .iter()
            .map(|m| m.cfg.as_ref().map(ToString::to_string))
            .collect();
        assert_eq!(
            cfgs,
            vec![
                None,
                Some("src/lib.rs:1:1".to_owned()),
                Some("src/lib.rs:1:1".to_owned()),
                Some("src/b.rs:1:1".to_owned()),
                None,
                None
            ]
        );
    }

    #[test]
    fn test_only_file_module_is_dropped() {
        let krate = lib(&[
            ("src/lib.rs", "mod a;\n"),
            ("src/a.rs", "#![cfg(test)]\nfn x() {}\n"),
        ])
        .unwrap();
        assert_eq!(krate.modules.len(), 1);
        assert!(krate.modules[0].children.is_empty());
    }

    #[test]
    fn rejects_missing_and_ambiguous_module_files() {
        let err = lib(&[("src/lib.rs", "\nmod gone;\n")]).unwrap_err();
        assert_eq!(err.stage, Stage::Extract);
        assert_eq!(err.location.as_deref(), Some("src/lib.rs:2:5"));
        assert_eq!(err.message, "file not found for module gone");

        let err = lib(&[
            ("src/lib.rs", "mod two;\n"),
            ("src/two.rs", ""),
            ("src/two/mod.rs", ""),
        ])
        .unwrap_err();
        assert_eq!(
            err.message,
            "both src/two.rs and src/two/mod.rs exist for module two"
        );

        let err = lib(&[("src/lib.rs", "#[path = \"nope.rs\"] mod p;\n")]).unwrap_err();
        assert_eq!(err.message, "file not found for module p");
    }

    #[test]
    fn rejects_cfg_attr_path() {
        let err =
            lib(&[("src/lib.rs", "#[cfg_attr(unix, path = \"u.rs\")]\nmod p;\n")]).unwrap_err();
        assert_eq!(
            err.message,
            "a module path under #[cfg_attr(...)] cannot be read statically"
        );
        assert_eq!(err.location.as_deref(), Some("src/lib.rs:2:5"));
    }

    #[test]
    fn rejects_files_outside_the_project() {
        let outside = tempfile::tempdir().unwrap();
        let file = outside.path().join("far.rs");
        std::fs::write(&file, "").unwrap();
        let src = format!("#[path = \"{}\"]\nmod far;\n", file.display());
        let err = lib(&[("src/lib.rs", &src)]).unwrap_err();
        assert!(
            err.message.ends_with("far.rs is outside the project"),
            "{}",
            err.message
        );
        assert_eq!(err.location.as_deref(), Some("src/lib.rs:2:5"));
    }

    #[test]
    fn reports_syntax_errors_with_position() {
        let err = lib(&[
            ("src/lib.rs", "mod a;\n"),
            ("src/a.rs", "fn f() {\n  let = ;\n}\n"),
        ])
        .unwrap_err();
        assert_eq!(err.location.as_deref(), Some("src/a.rs:2:7"));
        assert!(err.message.starts_with("syntax error: "), "{}", err.message);
    }

    #[test]
    fn positions_are_one_based_and_count_characters() {
        let krate = lib(&[("src/lib.rs", "// é\nconst Ä: i64 = 1;\n")]).unwrap();
        let syn::Item::Const(c) = &krate.modules[0].items[0] else {
            panic!()
        };
        let pos = krate.pos(0, c.ident.span());
        assert_eq!(pos.to_string(), "src/lib.rs:2:7");
    }

    #[test]
    fn rejects_byte_order_mark() {
        let err = lib(&[("src/lib.rs", "\u{feff}fn f() {}\n")]).unwrap_err();
        assert_eq!(err.message, "starts with a byte order mark");
        assert_eq!(err.location.as_deref(), Some("src/lib.rs"));
    }
}

#[cfg(test)]
mod project_tests {
    use super::*;
    use crate::discovery::testkit::Sandbox;

    fn sandbox() -> Sandbox {
        let sandbox = Sandbox::new(&[
            "additive-field-base",
            "additive-field",
            "collections-and-maps",
        ]);
        sandbox.workload(
            "base = { package = \"rc-conformance-additive-field-base\", path = \"../crates/additive-field-base\" }\nrc-conformance-additive-field = { path = \"../crates/additive-field\" }\nrc-conformance-collections-and-maps = { path = \"../crates/collections-and-maps\" }\n",
        );
        sandbox.write(
            "app/src/lib.rs",
            "pub mod config;\npub fn declare() { base::service(&[&config::HTTP, &extra::Credential { token: \"secret\".to_owned() }]); }\nuse rc_conformance_additive_field as extra;\n",
        );
        sandbox.write(
            "app/src/config.rs",
            "pub const HTTP: base::Http = base::Http {};\n",
        );
        sandbox.write(
            "app/src/main.rs",
            "fn main() { app::declare(); col::collection(&[&col::Items {}, &col::Tags { value: col::TagsValue(vec![\"a\".to_owned(), \"b\".into()]) }]); }\nuse rc_conformance_collections_and_maps as col;\n",
        );
        sandbox.write("app/src/bin/tool.rs", "fn main() {}\n");
        // Never read: tests, examples, benches and build scripts.
        sandbox.write("app/tests/it.rs", "this is not rust\n");
        sandbox.write("app/examples/ex.rs", "this is not rust\n");
        sandbox.write("app/build.rs", "this is not rust\n");
        sandbox
    }

    #[test]
    fn loads_lib_and_bin_targets_with_extern_names() {
        let sandbox = sandbox();
        let project = sandbox.project();
        let crates = load_crates(&project).unwrap();
        let summary: Vec<(String, CrateKind, String)> = crates
            .iter()
            .map(|c| (c.crate_name.clone(), c.kind, c.files[0].rel_path.clone()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("app".to_owned(), CrateKind::Lib, "src/lib.rs".to_owned()),
                ("app".to_owned(), CrateKind::Bin, "src/main.rs".to_owned()),
                (
                    "tool".to_owned(),
                    CrateKind::Bin,
                    "src/bin/tool.rs".to_owned()
                ),
            ]
        );
        let lib_names: Vec<&String> = crates[0].extern_names.keys().collect();
        assert_eq!(
            lib_names,
            [
                "base",
                "rc_conformance_additive_field",
                "rc_conformance_collections_and_maps"
            ]
        );
        let bin_names: Vec<&String> = crates[1].extern_names.keys().collect();
        assert_eq!(
            bin_names,
            [
                "app",
                "base",
                "rc_conformance_additive_field",
                "rc_conformance_collections_and_maps"
            ]
        );
        assert_eq!(crates[1].extern_names["app"], crates[0].package_id);
        assert_eq!(crates[0].files[1].rel_path, "src/config.rs");
    }

    #[test]
    fn generate_reads_the_whole_project() {
        let sandbox = sandbox();
        let request = crate::profile::Request {
            project: sandbox.app(),
            name: "app".to_owned(),
            workload_uri: "https://example.com/app".to_owned(),
            workload_version: None,
        };
        let text = crate::profile::generate(&request).unwrap();
        assert_eq!(
            text,
            "apiVersion: runtimeconditions.io/v1alpha1\nkind: RuntimeConditionsProfile\nmetadata:\n  name: app\nworkload:\n  uri: https://example.com/app\nextensions:\n  - https://runtimeconditions.io/conformance/additive-field-base:1.0.0\n  - https://runtimeconditions.io/conformance/additive-field:1.0.0\n  - https://runtimeconditions.io/conformance/collections-and-maps:1.0.0\nconditions:\n  - kind: service\n    interface:\n      type: http\n    credential:\n      token: secret\n  - kind: collection\n    interface:\n      type: items\n    tags:\n      - a\n      - b\n"
        );
    }
}
