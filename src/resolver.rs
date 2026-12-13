//! Name resolution over the user's crates: `use` trees, aliases, globs,
//! re-exports, extern names and renamed crates, plus block and local scopes.
//! Paths into binding crates resolve through [`Catalog::exports`].
//! Anything that cannot be decided fails closed.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::binding::Construct;
use crate::catalog::{BindingId, Catalog, Export};
use crate::error::{ProfilerError, Result, Stage};
use crate::source::{CfgStatus, CrateKind, ModuleId, SourcePos, UserCrate, cfg_status};

/// The namespace a path is looked up in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Namespace {
    /// Types, traits, modules, crates, enums (the first segments of a longer path too).
    Type,
    /// Functions, consts, statics, unit/tuple struct constructors, locals.
    Value,
    /// Macros (`vec!`).
    Macro,
}

/// Standard library items the value decoder understands.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StdItem {
    /// `Some` / `Option::Some`
    Some,
    /// `None` / `Option::None`
    None,
    /// `Option`
    Option,
    /// `Box`
    Box,
    /// `String`
    String,
    /// `Vec`
    Vec,
    /// `std::collections::BTreeMap` / `alloc::collections::BTreeMap`
    BTreeMap,
    /// `Default`
    Default,
    /// The `vec!` macro.
    VecMacro,
    /// Any other `std`/`core`/`alloc` path, as written after the crate name,
    /// joined by `::` (empty for the crate root itself). Associated items of
    /// the known types above are `<Type>::<name>`, for example `String::from`,
    /// `Box::new`, `Vec::new`, `BTreeMap::from`, `Default::default`.
    Other(String),
}

/// A user item: the item and where it is defined.
#[derive(Clone, Copy, Debug)]
pub struct ItemRef<'a> {
    pub krate: usize,
    pub module: ModuleId,
    pub item: &'a syn::Item,
    /// Set when the item is declared inside a block: the scope it can see
    /// (block items only, never locals).
    pub block: Option<ScopeMark>,
}

/// A local binding (let, parameter, pattern).
#[derive(Clone, Copy, Debug)]
pub enum Local<'a> {
    /// `let name = init;` with a plain identifier pattern and no `mut`.
    /// `mark` is the scope as it was just before the binding, so its
    /// initializer is read with the names it could see.
    Let {
        init: &'a syn::Expr,
        mark: ScopeMark,
    },
    /// Anything else: parameters, `mut` lets, lets without an initializer,
    /// destructuring, closure arguments, `for`/`match`/`if let` bindings.
    Opaque,
}

/// What a path names.
#[derive(Clone, Debug)]
pub enum Resolved<'a> {
    /// A declaration function. `via` is the binding crate the path went through.
    Declaration {
        owner: BindingId,
        index: usize,
        via: BindingId,
    },
    /// A marker trait.
    MarkerTrait {
        owner: BindingId,
        index: usize,
    },
    /// A generated type.
    GeneratedType {
        binding: BindingId,
        native_name: String,
    },
    /// A member of a generated scalar enum, a union variant, or a `JsonValue` variant
    /// (`native_name` is `JsonValue` then).
    GeneratedMember {
        binding: BindingId,
        native_name: String,
        member: String,
    },
    /// A binding crate's `JsonValue` enum.
    JsonValue {
        binding: BindingId,
    },
    /// A binding crate's `Declaration` struct.
    DeclarationStruct {
        binding: BindingId,
    },
    /// A binding crate root (its lib name or a rename).
    BindingCrate(BindingId),
    /// A user crate root (a workspace member's lib).
    UserCrate(usize),
    UserModule {
        krate: usize,
        module: ModuleId,
    },
    /// A user item (const, static, fn, struct, enum, trait, type alias, ...).
    UserItem(ItemRef<'a>),
    /// A user enum variant: `Enum::Variant` where `Enum` is a user item.
    UserVariant(ItemRef<'a>, String),
    /// A local binding in scope.
    Local(Local<'a>),
    Std(StdItem),
    /// Outside what the profiler follows: other crates, generic parameters,
    /// `Self`, associated items of user types. Never a declaration.
    External,
}

/// A point in the [`Locals`] stack: frames `0..frames` are visible, and in
/// frame `frames - 1` only the first `bindings` bindings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct ScopeMark {
    pub frames: usize,
    pub bindings: usize,
}

/// The items of one block (`use`, `const`, `static`, `fn`, ... inside a block).
/// Block items are visible in the whole block.
#[derive(Clone, Debug, Default)]
pub struct BlockScope<'a> {
    pub items: Vec<&'a syn::Item>,
}

/// The stack of block frames the extractor keeps while walking a function body.
#[derive(Clone, Debug, Default)]
pub struct Locals<'a> {
    frames: Vec<Frame<'a>>,
}

#[derive(Clone, Debug, Default)]
struct Frame<'a> {
    items: BlockScope<'a>,
    bindings: Vec<(String, Local<'a>)>,
}

impl<'a> Locals<'a> {
    pub fn new() -> Self {
        Locals { frames: Vec::new() }
    }

    /// Enters a block (or a function body, closure, match arm) with its items.
    pub fn push_frame(&mut self, items: BlockScope<'a>) {
        self.frames.push(Frame {
            items,
            bindings: Vec::new(),
        });
    }

    pub fn pop_frame(&mut self) {
        self.frames.pop();
    }

    /// Adds a binding to the innermost frame. Later bindings shadow earlier ones.
    pub fn bind(&mut self, name: impl Into<String>, local: Local<'a>) {
        if self.frames.is_empty() {
            self.frames.push(Frame::default());
        }
        let frame = self.frames.last_mut().expect("a frame");
        frame.bindings.push((name.into(), local));
    }

    /// The current point.
    pub fn mark(&self) -> ScopeMark {
        ScopeMark {
            frames: self.frames.len(),
            bindings: self.frames.last().map_or(0, |f| f.bindings.len()),
        }
    }

    /// The innermost binding of `name` visible at `mark` (innermost frame and
    /// latest binding first).
    pub fn lookup(&self, name: &str, mark: ScopeMark) -> Option<Local<'a>> {
        let frames = mark.frames.min(self.frames.len());
        for (depth, frame) in self.frames[..frames].iter().enumerate().rev() {
            let limit = if depth + 1 == frames {
                mark.bindings
            } else {
                frame.bindings.len()
            };
            let limit = limit.min(frame.bindings.len());
            if let Some((_, local)) = frame.bindings[..limit]
                .iter()
                .rev()
                .find(|(n, _)| n == name)
            {
                return Some(*local);
            }
        }
        None
    }

    /// Block item scopes visible at `mark`, innermost first.
    pub fn blocks(&self, mark: ScopeMark) -> Vec<&BlockScope<'a>> {
        let frames = mark.frames.min(self.frames.len());
        self.frames[..frames]
            .iter()
            .rev()
            .map(|f| &f.items)
            .collect()
    }
}

/// Where a path is written.
#[derive(Clone, Copy, Debug)]
pub struct Site {
    pub krate: usize,
    pub module: ModuleId,
    /// Locals and block items visible at the path.
    pub mark: ScopeMark,
    /// True inside a const/static initializer or a block item: locals are not
    /// visible, block items still are.
    pub items_only: bool,
}

pub struct Resolver<'a> {
    pub catalog: &'a Catalog,
    pub crates: &'a [UserCrate],
    /// Name tables, `tables[krate][module]`.
    tables: Vec<Vec<Table<'a>>>,
    /// `extern crate x as y;` at each crate root: y → target.
    extern_aliases: Vec<BTreeMap<String, Resolved<'a>>>,
    /// Every declaration function name of the catalog.
    declaration_functions: BTreeSet<String>,
    /// Module lookups in progress, to stop on import cycles.
    active: RefCell<Vec<(usize, ModuleId, String, Namespace)>>,
    /// Nesting of block-scope `use` resolution, to stop on cycles there.
    depth: Cell<usize>,
    /// What the current [`Resolver::resolve`] call met in `use` items under
    /// `#[cfg(...)]`.
    conditional: Cell<ConditionalUse>,
}

/// What a resolution met in `use` items under `#[cfg(...)]`.
#[derive(Clone, Copy, Debug, Default)]
struct ConditionalUse {
    /// A name was looked up through such an import.
    seen: bool,
    /// One of the imports of that name leads into a binding crate.
    binding: bool,
    /// One of the imports of that name is a user const or static.
    value: bool,
}

/// True when a `use` item is compiled only under some cfg. `cfg(test)`
/// imports are left out instead, and `cfg(not(test))` always holds in the
/// build the profiler reads.
fn is_conditional_use(item: &syn::ItemUse) -> bool {
    let only_not_test = item
        .attrs
        .iter()
        .filter(|a| a.path().is_ident("cfg") || a.path().is_ident("cfg_attr"))
        .all(|a| {
            a.path().is_ident("cfg") && a.parse_args::<syn::Meta>().is_ok_and(|m| is_not_test(&m))
        });
    matches!(cfg_status(&item.attrs), CfgStatus::Conditional(_)) && !only_not_test
}

/// True for the cfg predicate `not(test)`.
fn is_not_test(meta: &syn::Meta) -> bool {
    match meta {
        syn::Meta::List(list) if list.path.is_ident("not") => list
            .parse_args::<syn::Meta>()
            .is_ok_and(|inner| matches!(&inner, syn::Meta::Path(p) if p.is_ident("test"))),
        _ => false,
    }
}

/// True when a `use` item is compiled only in tests; such imports are left out.
fn is_test_use(item: &syn::ItemUse) -> bool {
    matches!(cfg_status(&item.attrs), CfgStatus::TestOnly)
}

/// True when a resolution leads into a binding crate.
fn is_binding_thing(resolved: &Resolved<'_>) -> bool {
    matches!(
        resolved,
        Resolved::Declaration { .. }
            | Resolved::MarkerTrait { .. }
            | Resolved::GeneratedType { .. }
            | Resolved::GeneratedMember { .. }
            | Resolved::JsonValue { .. }
            | Resolved::DeclarationStruct { .. }
            | Resolved::BindingCrate(_)
    )
}

/// True when a resolution is a user const or static, whose value the
/// profiler reads.
fn is_user_value(resolved: &Resolved<'_>) -> bool {
    matches!(
        resolved,
        Resolved::UserItem(ItemRef {
            item: syn::Item::Const(_) | syn::Item::Static(_),
            ..
        })
    )
}

/// The deepest chain of module lookups followed for one name.
const MAX_LOOKUP_DEPTH: usize = 256;

/// The variants of a generated `JsonValue` enum.
pub const JSON_VALUE_MEMBERS: &[&str] = &[
    "Null", "Bool", "Integer", "Number", "String", "Array", "Object",
];

/// The names one module defines and imports.
#[derive(Default)]
struct Table<'a> {
    defs: Vec<Def<'a>>,
    imports: Vec<Import>,
    globs: Vec<Glob>,
    /// The module has item-level macro invocations, which may define names
    /// the profiler cannot see.
    has_macros: bool,
}

struct Def<'a> {
    name: String,
    ns: Namespace,
    value: Resolved<'a>,
    private: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct UsePath {
    leading_colon: bool,
    segments: Vec<String>,
}

impl fmt::Display for UsePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.leading_colon {
            f.write_str("::")?;
        }
        f.write_str(&self.segments.join("::"))
    }
}

struct Import {
    /// The name the import binds (`_` for `use x as _`).
    name: String,
    path: UsePath,
    /// `use a::{self}` / `use a::{self as b}`: only the module.
    type_only: bool,
    private: bool,
    /// The `use` item is under `#[cfg(...)]`.
    conditional: bool,
    pos: SourcePos,
}

struct Glob {
    path: UsePath,
    private: bool,
    /// The `use` item is under `#[cfg(...)]`.
    conditional: bool,
    pos: SourcePos,
}

/// An identifier with any `r#` prefix removed.
pub fn ident_name(ident: &syn::Ident) -> String {
    syn::ext::IdentExt::unraw(ident).to_string()
}

/// A path as written, segments joined by `::` (generic arguments left out).
pub fn path_text(path: &syn::Path) -> String {
    let mut out = String::new();
    if path.leading_colon.is_some() {
        out.push_str("::");
    }
    let segments: Vec<String> = path.segments.iter().map(|s| ident_name(&s.ident)).collect();
    out.push_str(&segments.join("::"));
    out
}

/// The names an item defines, with their namespaces (`use`, `extern crate`
/// and `mod` are handled separately).
fn item_names(item: &syn::Item) -> Vec<(String, Namespace)> {
    use syn::Item;
    match item {
        Item::Fn(i) => vec![(ident_name(&i.sig.ident), Namespace::Value)],
        Item::Const(i) => vec![(ident_name(&i.ident), Namespace::Value)],
        Item::Static(i) => vec![(ident_name(&i.ident), Namespace::Value)],
        Item::Struct(i) => {
            let name = ident_name(&i.ident);
            match i.fields {
                syn::Fields::Named(_) => vec![(name, Namespace::Type)],
                _ => vec![(name.clone(), Namespace::Type), (name, Namespace::Value)],
            }
        }
        Item::Enum(i) => vec![(ident_name(&i.ident), Namespace::Type)],
        Item::Union(i) => vec![(ident_name(&i.ident), Namespace::Type)],
        Item::Trait(i) => vec![(ident_name(&i.ident), Namespace::Type)],
        Item::TraitAlias(i) => vec![(ident_name(&i.ident), Namespace::Type)],
        Item::Type(i) => vec![(ident_name(&i.ident), Namespace::Type)],
        Item::Macro(i) => i
            .ident
            .as_ref()
            .map(|ident| vec![(ident_name(ident), Namespace::Macro)])
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn is_private(vis: &syn::Visibility) -> bool {
    matches!(vis, syn::Visibility::Inherited)
}

/// One leaf of a `use` tree: the path, the bound name with a "module only"
/// flag (`None` for a glob), and the span of the leaf.
type UseEntry = (UsePath, Option<(String, bool)>, proc_macro2::Span);

/// Splits a `use` tree into single imports and globs.
fn flatten_use(
    tree: &syn::UseTree,
    leading_colon: bool,
    prefix: &mut Vec<String>,
    out: &mut Vec<UseEntry>,
) {
    match tree {
        syn::UseTree::Path(p) => {
            prefix.push(ident_name(&p.ident));
            flatten_use(&p.tree, leading_colon, prefix, out);
            prefix.pop();
        }
        syn::UseTree::Name(n) => {
            let name = ident_name(&n.ident);
            if name == "self" {
                if let Some(last) = prefix.last() {
                    let path = UsePath {
                        leading_colon,
                        segments: prefix.clone(),
                    };
                    out.push((path, Some((last.clone(), true)), n.ident.span()));
                }
            } else {
                let mut segments = prefix.clone();
                segments.push(name.clone());
                let path = UsePath {
                    leading_colon,
                    segments,
                };
                out.push((path, Some((name, false)), n.ident.span()));
            }
        }
        syn::UseTree::Rename(r) => {
            let name = ident_name(&r.ident);
            let rename = ident_name(&r.rename);
            if name == "self" {
                let path = UsePath {
                    leading_colon,
                    segments: prefix.clone(),
                };
                out.push((path, Some((rename, true)), r.ident.span()));
            } else {
                let mut segments = prefix.clone();
                segments.push(name);
                let path = UsePath {
                    leading_colon,
                    segments,
                };
                out.push((path, Some((rename, false)), r.ident.span()));
            }
        }
        syn::UseTree::Glob(g) => {
            let path = UsePath {
                leading_colon,
                segments: prefix.clone(),
            };
            out.push((path, None, g.star_token.spans[0]));
        }
        syn::UseTree::Group(g) => {
            for tree in &g.items {
                flatten_use(tree, leading_colon, prefix, out);
            }
        }
    }
}

fn use_entries(item: &syn::ItemUse) -> Vec<UseEntry> {
    let mut out = Vec::new();
    flatten_use(
        &item.tree,
        item.leading_colon.is_some(),
        &mut Vec::new(),
        &mut out,
    );
    out
}

/// `Variant<n>` with `1 <= n <= count`, no leading zero.
pub fn variant_index(name: &str, count: usize) -> Option<usize> {
    let digits = name.strip_prefix("Variant")?;
    if digits.is_empty() || digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: usize = digits.parse().ok()?;
    (1..=count).contains(&n).then_some(n)
}

fn starts_uppercase(name: &str) -> bool {
    name.chars().next().is_some_and(char::is_uppercase)
}

/// The standard prelude names the decoder understands.
fn prelude(name: &str, ns: Namespace) -> Option<StdItem> {
    match (ns, name) {
        (Namespace::Value, "Some") => Some(StdItem::Some),
        (Namespace::Value, "None") => Some(StdItem::None),
        (Namespace::Type, "Option") => Some(StdItem::Option),
        (Namespace::Type, "Box") => Some(StdItem::Box),
        (Namespace::Type, "String") => Some(StdItem::String),
        (Namespace::Type, "Vec") => Some(StdItem::Vec),
        (Namespace::Type, "Default") => Some(StdItem::Default),
        (Namespace::Macro, "vec") => Some(StdItem::VecMacro),
        _ => None,
    }
}

/// A `std`/`core`/`alloc` path (after the crate name).
fn std_path(path: &str, ns: Namespace) -> StdItem {
    match path {
        "option::Option" => StdItem::Option,
        "boxed::Box" => StdItem::Box,
        "string::String" => StdItem::String,
        "vec::Vec" => StdItem::Vec,
        "collections::BTreeMap" | "collections::btree_map::BTreeMap" => StdItem::BTreeMap,
        "default::Default" => StdItem::Default,
        "vec" if ns == Namespace::Macro => StdItem::VecMacro,
        _ => {
            let parts: Vec<&str> = path.split("::").collect();
            if parts.len() == 3
                && parts[0] == "prelude"
                && let Some(item) = prelude(parts[2], ns)
            {
                return item;
            }
            StdItem::Other(path.to_owned())
        }
    }
}

/// The short name of a known std item, used for its associated items.
fn std_short(item: &StdItem) -> &str {
    match item {
        StdItem::Some => "Some",
        StdItem::None => "None",
        StdItem::Option => "Option",
        StdItem::Box => "Box",
        StdItem::String => "String",
        StdItem::Vec => "Vec",
        StdItem::BTreeMap => "BTreeMap",
        StdItem::Default => "Default",
        StdItem::VecMacro => "vec",
        StdItem::Other(path) => path,
    }
}

/// A segment after a std item. Associated items of known types become
/// `Other("<Type>::<name>")`, for example `Other("String::from")`.
fn std_child(item: &StdItem, segment: &str, ns: Namespace) -> StdItem {
    match item {
        StdItem::Other(path) if path.is_empty() => std_path(segment, ns),
        StdItem::Other(path) => std_path(&format!("{path}::{segment}"), ns),
        StdItem::Option if segment == "Some" => StdItem::Some,
        StdItem::Option if segment == "None" => StdItem::None,
        known => StdItem::Other(format!("{}::{segment}", std_short(known))),
    }
}

/// True when two resolutions name the same thing (re-exports of one item are equal).
pub fn same_thing(a: &Resolved<'_>, b: &Resolved<'_>) -> bool {
    use Resolved as R;
    match (a, b) {
        (
            R::Declaration {
                owner: o1,
                index: i1,
                ..
            },
            R::Declaration {
                owner: o2,
                index: i2,
                ..
            },
        ) => o1 == o2 && i1 == i2,
        (
            R::MarkerTrait {
                owner: o1,
                index: i1,
            },
            R::MarkerTrait {
                owner: o2,
                index: i2,
            },
        ) => o1 == o2 && i1 == i2,
        (
            R::GeneratedType {
                binding: b1,
                native_name: n1,
            },
            R::GeneratedType {
                binding: b2,
                native_name: n2,
            },
        ) => b1 == b2 && n1 == n2,
        (
            R::GeneratedMember {
                binding: b1,
                native_name: n1,
                member: m1,
            },
            R::GeneratedMember {
                binding: b2,
                native_name: n2,
                member: m2,
            },
        ) => b1 == b2 && n1 == n2 && m1 == m2,
        (R::JsonValue { binding: b1 }, R::JsonValue { binding: b2 }) => b1 == b2,
        (R::DeclarationStruct { binding: b1 }, R::DeclarationStruct { binding: b2 }) => b1 == b2,
        (R::BindingCrate(x), R::BindingCrate(y)) => x == y,
        (R::UserCrate(x), R::UserCrate(y)) => x == y,
        (
            R::UserModule {
                krate: k1,
                module: m1,
            },
            R::UserModule {
                krate: k2,
                module: m2,
            },
        ) => k1 == k2 && m1 == m2,
        (R::UserItem(x), R::UserItem(y)) => std::ptr::eq(x.item, y.item),
        (R::UserVariant(x, v1), R::UserVariant(y, v2)) => std::ptr::eq(x.item, y.item) && v1 == v2,
        (R::Std(x), R::Std(y)) => x == y,
        _ => false,
    }
}

impl<'a> Resolver<'a> {
    /// Builds the per-module name tables (items and imports per namespace,
    /// glob sources, `extern crate` aliases), then checks every module-level
    /// import. Errors (stage `extract`, at the imported name): an import that
    /// names nothing ("unresolved import <path>"; an import cycle ends the same
    /// way), a path into a binding crate's private module ("<lib>::bindings is
    /// private; use <lib>::<name>"), or a name a binding crate does not export
    /// ("<lib> has no public item <name>").
    pub fn new(catalog: &'a Catalog, crates: &'a [UserCrate]) -> Result<Resolver<'a>> {
        let mut resolver = Resolver {
            catalog,
            crates,
            tables: Vec::new(),
            extern_aliases: Vec::new(),
            declaration_functions: catalog
                .crates
                .iter()
                .flat_map(|c| c.declarations.iter().map(|d| d.function.clone()))
                .collect(),
            active: RefCell::new(Vec::new()),
            depth: Cell::new(0),
            conditional: Cell::new(ConditionalUse::default()),
        };
        for (k, krate) in crates.iter().enumerate() {
            let mut aliases = BTreeMap::new();
            if let Some(root) = krate.modules.first() {
                for item in &root.items {
                    if let syn::Item::ExternCrate(e) = item {
                        let name = e
                            .rename
                            .as_ref()
                            .map(|(_, r)| ident_name(r))
                            .unwrap_or_else(|| ident_name(&e.ident));
                        let target = resolver.extern_target(k, &ident_name(&e.ident));
                        if name != "_" {
                            aliases.insert(name, target);
                        }
                    }
                }
            }
            resolver.extern_aliases.push(aliases);
        }
        for (k, krate) in crates.iter().enumerate() {
            let tables = (0..krate.modules.len())
                .map(|m| resolver.build_table(k, m))
                .collect();
            resolver.tables.push(tables);
        }
        // #[macro_export] macros are also at the crate root.
        for (k, krate) in crates.iter().enumerate() {
            for module in &krate.modules {
                for item in &module.items {
                    if let syn::Item::Macro(mac) = item
                        && let Some(ident) = &mac.ident
                        && mac.attrs.iter().any(|a| a.path().is_ident("macro_export"))
                        && !resolver.tables[k].is_empty()
                    {
                        resolver.tables[k][0].defs.push(Def {
                            name: ident_name(ident),
                            ns: Namespace::Macro,
                            value: Resolved::UserItem(ItemRef {
                                krate: k,
                                module: module.id,
                                item,
                                block: None,
                            }),
                            private: false,
                        });
                    }
                }
            }
        }
        resolver.check_imports()?;
        Ok(resolver)
    }

    fn build_table(&self, k: usize, m: ModuleId) -> Table<'a> {
        let krate = &self.crates[k];
        let module = &krate.modules[m];
        let mut table = Table::default();
        for item in &module.items {
            match item {
                syn::Item::Use(u) if is_test_use(u) => {}
                syn::Item::Use(u) => {
                    let private = is_private(&u.vis);
                    let conditional = is_conditional_use(u);
                    for (path, binding, span) in use_entries(u) {
                        let pos = krate.pos(m, span);
                        match binding {
                            Some((name, type_only)) => table.imports.push(Import {
                                name,
                                path,
                                type_only,
                                private,
                                conditional,
                                pos,
                            }),
                            None => table.globs.push(Glob {
                                path,
                                private,
                                conditional,
                                pos,
                            }),
                        }
                    }
                }
                syn::Item::ExternCrate(e) => {
                    let name = e
                        .rename
                        .as_ref()
                        .map(|(_, r)| ident_name(r))
                        .unwrap_or_else(|| ident_name(&e.ident));
                    if name != "_" {
                        table.defs.push(Def {
                            name,
                            ns: Namespace::Type,
                            value: self.extern_target(k, &ident_name(&e.ident)),
                            private: is_private(&e.vis),
                        });
                    }
                }
                syn::Item::Mod(md) => {
                    let name = ident_name(&md.ident);
                    if let Some(&child) = module.children.get(&name) {
                        table.defs.push(Def {
                            name,
                            ns: Namespace::Type,
                            value: Resolved::UserModule {
                                krate: k,
                                module: child,
                            },
                            private: is_private(&md.vis),
                        });
                    }
                }
                syn::Item::Macro(mac) if mac.ident.is_none() => table.has_macros = true,
                _ => {
                    let private = match item {
                        syn::Item::Fn(i) => is_private(&i.vis),
                        syn::Item::Const(i) => is_private(&i.vis),
                        syn::Item::Static(i) => is_private(&i.vis),
                        syn::Item::Struct(i) => is_private(&i.vis),
                        syn::Item::Enum(i) => is_private(&i.vis),
                        syn::Item::Union(i) => is_private(&i.vis),
                        syn::Item::Trait(i) => is_private(&i.vis),
                        syn::Item::TraitAlias(i) => is_private(&i.vis),
                        syn::Item::Type(i) => is_private(&i.vis),
                        _ => true,
                    };
                    for (name, ns) in item_names(item) {
                        table.defs.push(Def {
                            name,
                            ns,
                            value: Resolved::UserItem(ItemRef {
                                krate: k,
                                module: m,
                                item,
                                block: None,
                            }),
                            private,
                        });
                    }
                }
            }
        }
        table
    }

    /// Checks that every module-level import names something.
    fn check_imports(&self) -> Result<()> {
        for (k, tables) in self.tables.iter().enumerate() {
            for (m, table) in tables.iter().enumerate() {
                for import in &table.imports {
                    self.check_import(k, m, &import.path, import.type_only, &import.pos, None)?;
                }
                for glob in &table.globs {
                    self.check_import(k, m, &glob.path, true, &glob.pos, None)?;
                }
            }
        }
        Ok(())
    }

    fn check_import(
        &self,
        k: usize,
        m: ModuleId,
        path: &UsePath,
        type_only: bool,
        pos: &SourcePos,
        block: Option<(&Locals<'a>, ScopeMark)>,
    ) -> Result<()> {
        let namespaces: &[Namespace] = if type_only {
            &[Namespace::Type]
        } else {
            &[Namespace::Type, Namespace::Value, Namespace::Macro]
        };
        let mut found = false;
        for &ns in namespaces {
            let resolved = self
                .resolve_use(k, m, path, ns, block)
                .map_err(|e| e.or_location(pos.to_string()))?;
            found |= resolved.is_some();
        }
        if found {
            Ok(())
        } else {
            Err(ProfilerError::at(
                Stage::Extract,
                pos.to_string(),
                format!("unresolved import {path}"),
            ))
        }
    }

    /// Checks a `use` item written inside a block, with the same rules as
    /// module-level imports. `site.mark` must be the block's scope.
    pub fn check_block_use(
        &self,
        site: Site,
        locals: &Locals<'a>,
        item: &syn::ItemUse,
    ) -> Result<()> {
        for (path, binding, span) in use_entries(item) {
            let pos = self.crates[site.krate].pos(site.module, span);
            let type_only = binding.as_ref().is_none_or(|(_, t)| *t);
            self.check_import(
                site.krate,
                site.module,
                &path,
                type_only,
                &pos,
                Some((locals, site.mark)),
            )?;
        }
        Ok(())
    }

    /// What an extern crate name refers to in crate `k` (cargo dependency
    /// names and `std`/`core`/`alloc`), ignoring `extern crate` aliases.
    fn extern_target(&self, k: usize, name: &str) -> Resolved<'a> {
        if name == "self" {
            return Resolved::UserCrate(k);
        }
        if let Some(package) = self.crates[k].extern_names.get(name) {
            return self.package_target(package);
        }
        match name {
            "std" | "core" | "alloc" => Resolved::Std(StdItem::Other(String::new())),
            _ => Resolved::External,
        }
    }

    fn package_target(&self, package: &str) -> Resolved<'a> {
        if let Some(id) = self.catalog.by_package_id(package) {
            return Resolved::BindingCrate(id);
        }
        match self
            .crates
            .iter()
            .position(|c| c.package_id == package && c.kind == CrateKind::Lib)
        {
            Some(index) => Resolved::UserCrate(index),
            None => Resolved::External,
        }
    }

    /// The extern prelude of crate `k`: `extern crate` aliases at the root,
    /// cargo dependency names, then `std`/`core`/`alloc`.
    fn extern_crate(&self, k: usize, name: &str) -> Option<Resolved<'a>> {
        if let Some(target) = self.extern_aliases[k].get(name) {
            return Some(target.clone());
        }
        if let Some(package) = self.crates[k].extern_names.get(name) {
            return Some(self.package_target(package));
        }
        match name {
            "std" | "core" | "alloc" => Some(Resolved::Std(StdItem::Other(String::new()))),
            "proc_macro" | "test" => Some(Resolved::External),
            _ => None,
        }
    }

    fn is_2015(&self, k: usize) -> bool {
        self.crates[k].edition == "2015"
    }

    fn parent(&self, k: usize, m: ModuleId) -> Option<Resolved<'a>> {
        self.crates[k].modules[m]
            .parent
            .map(|parent| Resolved::UserModule {
                krate: k,
                module: parent,
            })
    }

    /// True when module `inner` is `outer` or inside it.
    fn is_within(&self, k: usize, inner: ModuleId, outer: ModuleId) -> bool {
        let mut current = Some(inner);
        while let Some(m) = current {
            if m == outer {
                return true;
            }
            current = self.crates[k].modules[m].parent;
        }
        false
    }

    fn visible(
        &self,
        k: usize,
        m: ModuleId,
        private: bool,
        from: Option<(usize, ModuleId)>,
    ) -> bool {
        !private
            || match from {
                None => true,
                Some((fk, fm)) => fk == k && self.is_within(k, fm, m),
            }
    }

    /// Looks a name up among a module's own items, explicit imports and globs.
    /// `from` is the importing module when the lookup comes from a glob import
    /// (private names are then visible only inside the module's subtree).
    fn lookup(
        &self,
        k: usize,
        m: ModuleId,
        name: &str,
        ns: Namespace,
        from: Option<(usize, ModuleId)>,
    ) -> Result<Option<Resolved<'a>>> {
        let key = (k, m, name.to_owned(), ns);
        {
            let active = self.active.borrow();
            if active.contains(&key) || active.len() >= MAX_LOOKUP_DEPTH {
                return Ok(None);
            }
        }
        self.active.borrow_mut().push(key);
        let result = self.lookup_inner(k, m, name, ns, from);
        self.active.borrow_mut().pop();
        result
    }

    fn lookup_inner(
        &self,
        k: usize,
        m: ModuleId,
        name: &str,
        ns: Namespace,
        from: Option<(usize, ModuleId)>,
    ) -> Result<Option<Resolved<'a>>> {
        let table = &self.tables[k][m];
        let def = table
            .defs
            .iter()
            .find(|def| def.name == name && def.ns == ns && self.visible(k, m, def.private, from));
        let imports: Vec<&Import> = table
            .imports
            .iter()
            .filter(|import| {
                import.name == name
                    && !(import.type_only && ns != Namespace::Type)
                    && self.visible(k, m, import.private, from)
            })
            .collect();
        // With an import under #[cfg(...)], every import of the name is
        // resolved, so that any of them leading into a binding crate is seen,
        // even when an item of the same name (under the opposite cfg) wins.
        let conditional = imports.iter().any(|import| import.conditional);
        if let Some(def) = def {
            if conditional {
                self.note_conditional(&def.value);
                for import in imports {
                    if let Some(found) = self
                        .resolve_use(k, m, &import.path, ns, None)
                        .map_err(|e| e.or_location(import.pos.to_string()))?
                    {
                        self.note_conditional(&found);
                    }
                }
            }
            return Ok(Some(def.value.clone()));
        }
        let mut first = None;
        for import in imports {
            let resolved = self
                .resolve_use(k, m, &import.path, ns, None)
                .map_err(|e| e.or_location(import.pos.to_string()))?;
            if let Some(found) = &resolved {
                if conditional {
                    self.note_conditional(found);
                }
                if first.is_none() {
                    first = resolved;
                }
                if !conditional {
                    break;
                }
            }
        }
        if first.is_some() {
            return Ok(first);
        }
        let globs: Vec<&Glob> = table
            .globs
            .iter()
            .filter(|g| self.visible(k, m, g.private, from))
            .collect();
        let refs: Vec<(&UsePath, &SourcePos)> = globs.iter().map(|g| (&g.path, &g.pos)).collect();
        let found = self.glob_lookup(k, m, &refs, name, ns, None)?;
        if let Some(resolved) = &found
            && globs.iter().any(|g| g.conditional)
        {
            self.note_conditional(resolved);
        }
        Ok(found)
    }

    /// Records that the current resolution went through a `use` under
    /// `#[cfg(...)]` that gives `resolved`.
    fn note_conditional(&self, resolved: &Resolved<'a>) {
        let mut state = self.conditional.get();
        state.seen = true;
        state.binding |= is_binding_thing(resolved);
        state.value |= is_user_value(resolved);
        self.conditional.set(state);
    }

    /// Looks a name up through glob imports. Two globs giving different things
    /// is an error; a glob from a crate the profiler does not read gives
    /// `External`, but only when no other glob has the name.
    fn glob_lookup(
        &self,
        k: usize,
        m: ModuleId,
        globs: &[(&UsePath, &SourcePos)],
        name: &str,
        ns: Namespace,
        block: Option<(&Locals<'a>, ScopeMark)>,
    ) -> Result<Option<Resolved<'a>>> {
        let mut found: Option<Resolved<'a>> = None;
        let mut external = false;
        for (path, pos) in globs {
            let Some(target) = self
                .resolve_use(k, m, path, Namespace::Type, block)
                .map_err(|e| e.or_location(pos.to_string()))?
            else {
                continue;
            };
            match self.glob_member(&target, name, ns, (k, m))? {
                Some(Resolved::External) => external = true,
                Some(resolved) => match &found {
                    Some(previous) if !same_thing(previous, &resolved) => {
                        return Err(ProfilerError::new(
                            Stage::Extract,
                            format!("{name} is ambiguous: it is imported by more than one glob"),
                        ));
                    }
                    Some(_) => {}
                    None => found = Some(resolved),
                },
                None => {}
            }
        }
        if found.is_none() && external {
            found = Some(Resolved::External);
        }
        Ok(found)
    }

    /// A name brought in by `use <target>::*`.
    fn glob_member(
        &self,
        target: &Resolved<'a>,
        name: &str,
        ns: Namespace,
        importer: (usize, ModuleId),
    ) -> Result<Option<Resolved<'a>>> {
        Ok(match target {
            Resolved::UserCrate(c) => self.lookup(*c, 0, name, ns, Some(importer))?,
            Resolved::UserModule { krate, module } => {
                self.lookup(*krate, *module, name, ns, Some(importer))?
            }
            Resolved::UserItem(item) => match item.item {
                syn::Item::Enum(e) if ns != Namespace::Macro => e
                    .variants
                    .iter()
                    .any(|v| ident_name(&v.ident) == name)
                    .then(|| Resolved::UserVariant(*item, name.to_owned())),
                _ => None,
            },
            Resolved::BindingCrate(id) => self
                .catalog
                .exports(*id)
                .get(name)
                .and_then(|export| self.export(*id, export, ns)),
            Resolved::GeneratedType {
                binding,
                native_name,
            } if ns != Namespace::Macro => {
                // Only real members come in; other names are simply not there.
                match self.generated_member(*binding, native_name, name) {
                    Ok(member @ Resolved::GeneratedMember { .. }) => Some(member),
                    _ => None,
                }
            }
            Resolved::JsonValue { binding } if ns != Namespace::Macro => JSON_VALUE_MEMBERS
                .contains(&name)
                .then(|| Resolved::GeneratedMember {
                    binding: *binding,
                    native_name: "JsonValue".to_owned(),
                    member: name.to_owned(),
                }),
            Resolved::Std(item) => match std_child(item, name, ns) {
                StdItem::Other(_) => None,
                known => Some(Resolved::Std(known)),
            },
            Resolved::External => Some(Resolved::External),
            _ => None,
        })
    }

    /// A binding crate export seen in one namespace.
    fn export(&self, id: BindingId, export: &Export, ns: Namespace) -> Option<Resolved<'a>> {
        match export {
            Export::Declaration { owner, index } => {
                (ns == Namespace::Value).then_some(Resolved::Declaration {
                    owner: *owner,
                    index: *index,
                    via: id,
                })
            }
            Export::MarkerTrait { owner, index } => {
                (ns == Namespace::Type).then_some(Resolved::MarkerTrait {
                    owner: *owner,
                    index: *index,
                })
            }
            Export::Type(name) => {
                let construct = self.catalog.get(id).type_entry(name).map(|t| t.construct);
                let constructor = matches!(construct, Some(Construct::Collection | Construct::Map));
                (ns == Namespace::Type || (ns == Namespace::Value && constructor)).then(|| {
                    Resolved::GeneratedType {
                        binding: id,
                        native_name: name.clone(),
                    }
                })
            }
            Export::JsonValue => {
                (ns == Namespace::Type).then_some(Resolved::JsonValue { binding: id })
            }
            Export::DeclarationStruct => {
                (ns != Namespace::Macro).then_some(Resolved::DeclarationStruct { binding: id })
            }
        }
    }

    /// `Type::name` on a generated type.
    fn generated_member(
        &self,
        binding: BindingId,
        native_name: &str,
        name: &str,
    ) -> Result<Resolved<'a>> {
        let Some(ty) = self.catalog.get(binding).type_entry(native_name) else {
            return Ok(Resolved::External);
        };
        let known = match ty.construct {
            Construct::Scalar => ty.member(name).is_some(),
            Construct::Union => variant_index(name, ty.variants.len()).is_some(),
            _ => return Ok(Resolved::External),
        };
        if known {
            Ok(Resolved::GeneratedMember {
                binding,
                native_name: native_name.to_owned(),
                member: name.to_owned(),
            })
        } else if starts_uppercase(name) {
            Err(ProfilerError::new(
                Stage::Extract,
                format!("{native_name} has no member {name}"),
            ))
        } else {
            Ok(Resolved::External)
        }
    }

    /// One path segment after an already resolved prefix. `last` is the last
    /// segment of the whole path, for messages.
    fn child(
        &self,
        current: &Resolved<'a>,
        segment: &str,
        ns: Namespace,
        last: &str,
    ) -> Result<Option<Resolved<'a>>> {
        match current {
            Resolved::BindingCrate(id) => {
                let lib = &self.catalog.get(*id).lib_name;
                if segment == "bindings" {
                    return Err(ProfilerError::new(
                        Stage::Extract,
                        format!("{lib}::bindings is private; use {lib}::{last}"),
                    ));
                }
                match self.catalog.exports(*id).get(segment) {
                    Some(export) => Ok(self.export(*id, export, ns)),
                    None => Err(ProfilerError::new(
                        Stage::Extract,
                        format!("{lib} has no public item {segment}"),
                    )),
                }
            }
            Resolved::UserCrate(c) => self.module_child(*c, 0, segment, ns),
            Resolved::UserModule { krate, module } => {
                self.module_child(*krate, *module, segment, ns)
            }
            Resolved::UserItem(item) => Ok(Some(match item.item {
                syn::Item::Enum(e)
                    if e.variants.iter().any(|v| ident_name(&v.ident) == segment) =>
                {
                    Resolved::UserVariant(*item, segment.to_owned())
                }
                _ => Resolved::External,
            })),
            Resolved::GeneratedType {
                binding,
                native_name,
            } => self
                .generated_member(*binding, native_name, segment)
                .map(Some),
            Resolved::JsonValue { binding } => {
                if JSON_VALUE_MEMBERS.contains(&segment) {
                    Ok(Some(Resolved::GeneratedMember {
                        binding: *binding,
                        native_name: "JsonValue".to_owned(),
                        member: segment.to_owned(),
                    }))
                } else if starts_uppercase(segment) {
                    Err(ProfilerError::new(
                        Stage::Extract,
                        format!("JsonValue has no member {segment}"),
                    ))
                } else {
                    Ok(Some(Resolved::External))
                }
            }
            Resolved::Std(item) => Ok(Some(Resolved::Std(std_child(item, segment, ns)))),
            _ => Ok(Some(Resolved::External)),
        }
    }

    fn module_child(
        &self,
        k: usize,
        m: ModuleId,
        segment: &str,
        ns: Namespace,
    ) -> Result<Option<Resolved<'a>>> {
        if segment == "super" {
            return Ok(self.parent(k, m));
        }
        if segment == "self" {
            return Ok(Some(Resolved::UserModule {
                krate: k,
                module: m,
            }));
        }
        match self.lookup(k, m, segment, ns, None)? {
            Some(found) => Ok(Some(found)),
            None if self.tables[k][m].has_macros => Ok(Some(Resolved::External)),
            None => Ok(None),
        }
    }

    /// Resolves a `use` path written in module `m` (or in a block, when
    /// `block` gives its locals and scope) in one namespace.
    fn resolve_use(
        &self,
        k: usize,
        m: ModuleId,
        path: &UsePath,
        ns: Namespace,
        block: Option<(&Locals<'a>, ScopeMark)>,
    ) -> Result<Option<Resolved<'a>>> {
        let segments = &path.segments;
        let Some(first) = segments.first() else {
            return Ok(None);
        };
        let last = segments.len() - 1;
        let ns_at = |i: usize| if i == last { ns } else { Namespace::Type };
        let mut current = match first.as_str() {
            "crate" => Resolved::UserModule {
                krate: k,
                module: 0,
            },
            "self" => Resolved::UserModule {
                krate: k,
                module: m,
            },
            "super" => match self.parent(k, m) {
                Some(parent) => parent,
                None => return Ok(None),
            },
            _ if path.leading_colon => {
                let found = if self.is_2015(k) {
                    self.lookup(k, 0, first, ns_at(0), None)?
                } else {
                    None
                };
                match found.or_else(|| self.extern_crate(k, first)) {
                    Some(found) => found,
                    None => return Ok(None),
                }
            }
            _ => {
                let found = if self.is_2015(k) {
                    match self.lookup(k, 0, first, ns_at(0), None)? {
                        Some(found) => Some(found),
                        None => self.extern_crate(k, first),
                    }
                } else {
                    let empty = Locals::new();
                    let (locals, mark) = block.unwrap_or((&empty, ScopeMark::default()));
                    let site = Site {
                        krate: k,
                        module: m,
                        mark,
                        items_only: true,
                    };
                    self.first_segment(site, locals, first, ns_at(0), false)?
                };
                match found {
                    Some(found) => found,
                    None if self.tables[k][m].has_macros => Resolved::External,
                    None => return Ok(None),
                }
            }
        };
        for (i, segment) in segments.iter().enumerate().skip(1) {
            match self.child(&current, segment, ns_at(i), &segments[last])? {
                Some(next) => current = next,
                None => return Ok(None),
            }
        }
        Ok(Some(current))
    }

    /// The first segment of a path that is not `crate`, `self`, `super` or
    /// `::`-prefixed: locals, block items, module names, extern prelude, prelude.
    fn first_segment(
        &self,
        site: Site,
        locals: &Locals<'a>,
        name: &str,
        ns: Namespace,
        single: bool,
    ) -> Result<Option<Resolved<'a>>> {
        if single
            && ns == Namespace::Value
            && !site.items_only
            && let Some(local) = locals.lookup(name, site.mark)
        {
            return Ok(Some(Resolved::Local(local)));
        }
        let blocks = locals.blocks(site.mark);
        let count = blocks.len();
        for (i, scope) in blocks.into_iter().enumerate() {
            let mark = ScopeMark {
                frames: count - i,
                bindings: 0,
            };
            if let Some(found) = self.block_lookup(site, locals, scope, mark, name, ns)? {
                return Ok(Some(found));
            }
        }
        if let Some(found) = self.lookup(site.krate, site.module, name, ns, None)? {
            return Ok(Some(found));
        }
        if ns == Namespace::Type
            && let Some(found) = self.extern_crate(site.krate, name)
        {
            return Ok(Some(found));
        }
        Ok(prelude(name, ns).map(Resolved::Std))
    }

    /// Looks a name up among the items of one block. `mark` is the scope the
    /// block's items see.
    fn block_lookup(
        &self,
        site: Site,
        locals: &Locals<'a>,
        scope: &BlockScope<'a>,
        mark: ScopeMark,
        name: &str,
        ns: Namespace,
    ) -> Result<Option<Resolved<'a>>> {
        if self.depth.get() > 64 {
            return Ok(None);
        }
        for &item in &scope.items {
            if item_names(item).iter().any(|(n, s)| n == name && *s == ns) {
                return Ok(Some(Resolved::UserItem(ItemRef {
                    krate: site.krate,
                    module: site.module,
                    item,
                    block: Some(mark),
                })));
            }
        }
        let mut globs = Vec::new();
        let mut imports = Vec::new();
        let mut conditional_globs = false;
        for &item in &scope.items {
            let syn::Item::Use(u) = item else { continue };
            if is_test_use(u) {
                continue;
            }
            let conditional = is_conditional_use(u);
            for (path, binding, span) in use_entries(u) {
                match binding {
                    Some((import, type_only)) => {
                        if import == name && !(type_only && ns != Namespace::Type) {
                            imports.push((path, conditional));
                        }
                    }
                    None => {
                        conditional_globs |= conditional;
                        globs.push((path, self.crates[site.krate].pos(site.module, span)));
                    }
                }
            }
        }
        let conditional = imports.iter().any(|(_, conditional)| *conditional);
        let mut first = None;
        for (path, _) in &imports {
            self.depth.set(self.depth.get() + 1);
            let resolved =
                self.resolve_use(site.krate, site.module, path, ns, Some((locals, mark)));
            self.depth.set(self.depth.get() - 1);
            if let Some(found) = resolved? {
                if conditional {
                    self.note_conditional(&found);
                }
                if first.is_none() {
                    first = Some(found);
                }
                if !conditional {
                    break;
                }
            }
        }
        if first.is_some() {
            return Ok(first);
        }
        if globs.is_empty() {
            return Ok(None);
        }
        let refs: Vec<(&UsePath, &SourcePos)> = globs.iter().map(|(p, s)| (p, s)).collect();
        self.depth.set(self.depth.get() + 1);
        let found = self.glob_lookup(
            site.krate,
            site.module,
            &refs,
            name,
            ns,
            Some((locals, mark)),
        );
        self.depth.set(self.depth.get() - 1);
        if conditional_globs && let Ok(Some(resolved)) = &found {
            self.note_conditional(resolved);
        }
        found
    }

    /// Resolves a path written at `site`.
    ///
    /// First segment, in order: `crate`/`self`/`super`/`::`; a local (value
    /// namespace, single segment, unless `site.items_only`); block items
    /// (innermost first); the module's own items and explicit imports; the
    /// module's glob imports (two globs giving different things for a used
    /// name: "<name> is ambiguous: it is imported by more than one glob");
    /// the extern prelude (cargo deps, renames, `extern crate .. as ..`);
    /// `std`/`core`/`alloc` and the standard prelude (`Some`, `None`, `Option`,
    /// `Box`, `String`, `Vec`, `Default`, `vec!`).
    /// A local item shadows an import; an explicit import beats a glob.
    /// A single `self` in the value namespace is the method receiver (an
    /// opaque local).
    ///
    /// Later segments: modules and crate roots look up their names;
    /// a binding crate accepts only names in [`Catalog::exports`] (anything
    /// else is an error: "<lib> has no public item <name>", and `bindings`
    /// gives "<lib>::bindings is private; use <lib>::<name>"); `Type::Member`
    /// on a generated scalar, union, or `JsonValue` gives `GeneratedMember`
    /// (an unknown name starting with an uppercase letter: "<Type> has no
    /// member <name>"; lowercase names are methods and give `External`).
    /// Associated items of known std types give `Std(Other("<Type>::<name>"))`,
    /// for example `String::from`. Paths through user types, traits, generics,
    /// `Self`, or names the profiler cannot find give `External`.
    ///
    /// A path that goes through a `use` under `#[cfg(...)]` is an error when
    /// that import, or another import of the same name, leads into a binding
    /// crate: "<path> is imported under #[cfg(...)] and cannot be read
    /// statically". The profiler cannot tell which import the build uses.
    pub fn resolve(
        &self,
        site: Site,
        locals: &Locals<'a>,
        path: &syn::Path,
        ns: Namespace,
        pos: &SourcePos,
    ) -> Result<Resolved<'a>> {
        self.resolve_checked(site, locals, path, ns, pos, false)
    }

    /// [`Resolver::resolve`] for a path whose value is read: a user const or
    /// static reached through a `use` under `#[cfg(...)]` is an error too.
    pub fn resolve_value(
        &self,
        site: Site,
        locals: &Locals<'a>,
        path: &syn::Path,
        ns: Namespace,
        pos: &SourcePos,
    ) -> Result<Resolved<'a>> {
        self.resolve_checked(site, locals, path, ns, pos, true)
    }

    fn resolve_checked(
        &self,
        site: Site,
        locals: &Locals<'a>,
        path: &syn::Path,
        ns: Namespace,
        pos: &SourcePos,
        values: bool,
    ) -> Result<Resolved<'a>> {
        let segments: Vec<String> = path.segments.iter().map(|s| ident_name(&s.ident)).collect();
        self.conditional.set(ConditionalUse::default());
        let resolved = self
            .resolve_segments(site, locals, path.leading_colon.is_some(), &segments, ns)
            .map_err(|e| e.or_location(pos.to_string()))?;
        let state = self.conditional.replace(ConditionalUse::default());
        let binding = state.binding || is_binding_thing(&resolved);
        let value = values && (state.value || is_user_value(&resolved));
        if state.seen && (binding || value) {
            return Err(ProfilerError::at(
                Stage::Extract,
                pos.to_string(),
                format!(
                    "{} is imported under #[cfg(...)] and cannot be read statically",
                    path_text(path)
                ),
            ));
        }
        Ok(resolved)
    }

    fn resolve_segments(
        &self,
        site: Site,
        locals: &Locals<'a>,
        leading_colon: bool,
        segments: &[String],
        ns: Namespace,
    ) -> Result<Resolved<'a>> {
        let Some(first) = segments.first() else {
            return Ok(Resolved::External);
        };
        let last = segments.len() - 1;
        let ns_at = |i: usize| if i == last { ns } else { Namespace::Type };
        let k = site.krate;
        let mut current = match first.as_str() {
            "crate" => Resolved::UserModule {
                krate: k,
                module: 0,
            },
            "self" if last == 0 && ns == Namespace::Value => Resolved::Local(Local::Opaque),
            "self" => Resolved::UserModule {
                krate: k,
                module: site.module,
            },
            "super" => match self.parent(k, site.module) {
                Some(parent) => parent,
                None => return Ok(Resolved::External),
            },
            "Self" => return Ok(Resolved::External),
            _ if leading_colon => {
                let found = if self.is_2015(k) {
                    self.lookup(k, 0, first, ns_at(0), None)?
                } else {
                    None
                };
                match found.or_else(|| self.extern_crate(k, first)) {
                    Some(found) => found,
                    None => return Ok(Resolved::External),
                }
            }
            _ => match self.first_segment(site, locals, first, ns_at(0), last == 0)? {
                Some(found) => found,
                None => return Ok(Resolved::External),
            },
        };
        for (i, segment) in segments.iter().enumerate().skip(1) {
            if matches!(current, Resolved::External | Resolved::Local(_)) {
                return Ok(Resolved::External);
            }
            current = self
                .child(&current, segment, ns_at(i), &segments[last])?
                .unwrap_or(Resolved::External);
        }
        Ok(current)
    }

    /// Names visible unqualified in a module (own items, imports, globs) that
    /// resolve to a declaration function. Used to spot declarations hidden in
    /// macro tokens. Includes every declaration function name of the catalog.
    pub fn declaration_names(&self, krate: usize, module: ModuleId) -> Vec<String> {
        let mut names = self.declaration_functions.clone();
        let table = &self.tables[krate][module];
        let mut candidates: BTreeSet<String> =
            table.imports.iter().map(|i| i.name.clone()).collect();
        for glob in &table.globs {
            if let Ok(Some(target)) =
                self.resolve_use(krate, module, &glob.path, Namespace::Type, None)
            {
                candidates.extend(self.glob_names(&target));
            }
        }
        for name in candidates {
            if let Ok(Some(Resolved::Declaration { .. })) =
                self.lookup(krate, module, &name, Namespace::Value, None)
            {
                names.insert(name);
            }
        }
        names.into_iter().collect()
    }

    /// Every declaration function name of the catalog.
    pub fn declaration_functions(&self) -> &BTreeSet<String> {
        &self.declaration_functions
    }

    /// The names a glob of `target` may bring in (a superset).
    fn glob_names(&self, target: &Resolved<'a>) -> Vec<String> {
        match target {
            Resolved::BindingCrate(id) => self.catalog.exports(*id).keys().cloned().collect(),
            Resolved::UserCrate(k) => self.table_names(*k, 0),
            Resolved::UserModule { krate, module } => self.table_names(*krate, *module),
            _ => Vec::new(),
        }
    }

    fn table_names(&self, k: usize, m: ModuleId) -> Vec<String> {
        let table = &self.tables[k][m];
        table
            .defs
            .iter()
            .map(|d| d.name.clone())
            .chain(table.imports.iter().map(|i| i.name.clone()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extractor::testkit::{crate_from, error, extract_lib, fixture, yaml};

    #[test]
    fn variant_names() {
        assert_eq!(variant_index("Variant1", 3), Some(1));
        assert_eq!(variant_index("Variant3", 3), Some(3));
        assert_eq!(variant_index("Variant4", 3), None);
        assert_eq!(variant_index("Variant0", 3), None);
        assert_eq!(variant_index("Variant01", 3), None);
        assert_eq!(variant_index("Variant", 3), None);
        assert_eq!(variant_index("Other1", 3), None);
    }

    #[test]
    fn std_paths() {
        assert_eq!(
            std_path("collections::BTreeMap", Namespace::Type),
            StdItem::BTreeMap
        );
        assert_eq!(
            std_path("collections::btree_map::BTreeMap", Namespace::Type),
            StdItem::BTreeMap
        );
        assert_eq!(
            std_path("prelude::rust_2024::Some", Namespace::Value),
            StdItem::Some
        );
        assert_eq!(std_path("vec", Namespace::Macro), StdItem::VecMacro);
        assert_eq!(
            std_path("vec", Namespace::Type),
            StdItem::Other("vec".to_owned())
        );
        assert_eq!(
            std_child(&StdItem::String, "from", Namespace::Value),
            StdItem::Other("String::from".to_owned())
        );
        assert_eq!(
            std_child(&StdItem::Option, "None", Namespace::Value),
            StdItem::None
        );
        assert_eq!(
            std_child(&StdItem::Other(String::new()), "boxed", Namespace::Type),
            StdItem::Other("boxed".to_owned())
        );
    }

    fn resolver_for<'a>(krate: &'a [UserCrate]) -> Resolver<'a> {
        Resolver::new(&fixture().catalog, krate).unwrap()
    }

    fn resolve_in<'a>(
        r: &Resolver<'a>,
        module: ModuleId,
        path: &str,
        ns: Namespace,
    ) -> Result<Resolved<'a>> {
        let path: syn::Path = syn::parse_str(path).unwrap();
        let pos = SourcePos {
            file: "src/lib.rs".to_owned(),
            line: 1,
            column: 1,
        };
        let site = Site {
            krate: 0,
            module,
            mark: ScopeMark::default(),
            items_only: false,
        };
        r.resolve(site, &Locals::new(), &path, ns, &pos)
    }

    #[test]
    fn resolves_paths_through_modules_and_crates() {
        let krate = [crate_from(
            &[(
                "src/lib.rs",
                "pub mod a { pub use rc_conformance_scoped_domains_collisions::HttpModeValue as Mode; pub use rc::cache; pub(crate) fn private() {} }\nmod b { use super::*; fn f() {} }\nuse a::*;\nenum Color { Red }\n",
            )],
            CrateKind::Lib,
        )
        .unwrap()];
        let r = resolver_for(&krate);
        assert!(matches!(
            resolve_in(&r, 0, "cache", Namespace::Value).unwrap(),
            Resolved::Declaration { index: 1, .. }
        ));
        assert!(matches!(
            resolve_in(&r, 0, "Mode::Direct", Namespace::Value).unwrap(),
            Resolved::GeneratedMember { ref native_name, ref member, .. }
                if native_name == "HttpModeValue" && member == "Direct"
        ));
        // Mode::value is a method, not a member.
        assert!(matches!(
            resolve_in(&r, 0, "Mode::value", Namespace::Value).unwrap(),
            Resolved::External
        ));
        // A member of the other domain with the same field name is not a member.
        assert_eq!(
            resolve_in(&r, 0, "Mode::Streaming", Namespace::Value)
                .unwrap_err()
                .message,
            "HttpModeValue has no member Streaming"
        );
        // `use super::*` in a child sees the parent's private items and globs.
        assert!(matches!(
            resolve_in(&r, 2, "Color::Red", Namespace::Value).unwrap(),
            Resolved::UserVariant(_, ref v) if v == "Red"
        ));
        assert!(matches!(
            resolve_in(&r, 2, "cache", Namespace::Value).unwrap(),
            Resolved::Declaration { .. }
        ));
        assert!(matches!(
            resolve_in(&r, 0, "a::private", Namespace::Value).unwrap(),
            Resolved::UserItem(_)
        ));
        assert!(matches!(
            resolve_in(&r, 0, "std::collections::BTreeMap::from", Namespace::Value).unwrap(),
            Resolved::Std(StdItem::Other(ref p)) if p == "BTreeMap::from"
        ));
        assert!(matches!(
            resolve_in(&r, 0, "Option::Some", Namespace::Value).unwrap(),
            Resolved::Std(StdItem::Some)
        ));
        assert!(matches!(
            resolve_in(&r, 0, "Self::X", Namespace::Value).unwrap(),
            Resolved::External
        ));
        assert!(matches!(
            resolve_in(&r, 0, "serde::Serialize", Namespace::Type).unwrap(),
            Resolved::External
        ));
        assert!(matches!(
            resolve_in(&r, 0, "rc", Namespace::Type).unwrap(),
            Resolved::BindingCrate(_)
        ));
        // A declaration function is not a type, and a type is not a value.
        assert!(matches!(
            resolve_in(&r, 0, "rc::cache", Namespace::Type).unwrap(),
            Resolved::External
        ));
        assert!(matches!(
            resolve_in(&r, 0, "rc::KeyValue", Namespace::Value).unwrap(),
            Resolved::External
        ));
        assert!(matches!(
            resolve_in(&r, 0, "rc::HttpOperations", Namespace::Value).unwrap(),
            Resolved::GeneratedType { .. }
        ));
    }

    #[test]
    fn private_items_are_not_glob_exported() {
        let krate = [crate_from(
            &[(
                "src/lib.rs",
                "mod a { use rc::cache; pub use rc::api; }\nmod b { use super::a::*; }\n",
            )],
            CrateKind::Lib,
        )
        .unwrap()];
        let r = resolver_for(&krate);
        assert!(matches!(
            resolve_in(&r, 2, "api", Namespace::Value).unwrap(),
            Resolved::Declaration { index: 0, .. }
        ));
        assert!(matches!(
            resolve_in(&r, 2, "cache", Namespace::Value).unwrap(),
            Resolved::External
        ));
    }

    #[test]
    fn declaration_names_include_aliases() {
        let krate = [crate_from(
            &[(
                "src/lib.rs",
                "use rc::api as declare;\nmod m { pub use rc::cache as store; }\nuse m::*;\nuse rc::Http;\n",
            )],
            CrateKind::Lib,
        )
        .unwrap()];
        let r = resolver_for(&krate);
        let names = r.declaration_names(0, 0);
        for name in [
            "declare",
            "store",
            "api",
            "cache",
            "datastore",
            "service",
            "collection",
            "selector",
            "tree",
            "job",
        ] {
            assert!(names.contains(&name.to_owned()), "{name} in {names:?}");
        }
        assert!(!names.contains(&"Http".to_owned()));
    }

    #[test]
    fn edition_2015_paths_start_at_the_crate_root() {
        let mut krate = crate_from(
            &[(
                "src/lib.rs",
                "extern crate rc;\nmod util { pub use rc::cache; }\nmod m { use util::cache; pub fn f() { cache(&[&::rc::KeyValue::default()]); } }\n",
            )],
            CrateKind::Lib,
        )
        .unwrap();
        krate.edition = "2015".to_owned();
        let conditions = crate::extractor::extract(&fixture().catalog, &[krate]).unwrap();
        assert_eq!(
            yaml(&conditions),
            "- kind: cache\n  interface:\n    type: key_value\n"
        );
    }

    #[test]
    fn macro_export_macros_are_at_the_root() {
        assert!(
            extract_lib(
                "mod m { #[macro_export] macro_rules! noop { () => {} } }\nuse crate::noop;\n"
            )
            .unwrap()
            .is_empty()
        );
        assert_eq!(
            error("use crate::m::gone;\nmod m {}\n"),
            "src/lib.rs:1:15: unresolved import crate::m::gone"
        );
        // Names a macro may define are not checked.
        assert!(
            extract_lib("mod m { some_macro!(); }\nuse crate::m::made_by_macro;\n")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn import_cycles_end_as_unresolved() {
        assert_eq!(
            error("mod a { pub use crate::b::x; }\nmod b { pub use crate::a::x; }\n"),
            "src/lib.rs:1:27: unresolved import crate::b::x"
        );
        // Glob cycles are fine.
        assert!(extract_lib("mod a { pub use crate::b::*; }\nmod b { pub use crate::a::*; }\npub fn f() { a::nothing(); }\n").unwrap().is_empty());
    }
}
