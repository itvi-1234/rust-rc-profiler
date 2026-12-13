//! Reads the value of an expression statically, guided by the manifest type
//! it must have. Fails closed on anything it cannot determine.

use std::collections::{BTreeSet, HashMap};

use proc_macro2::Span;
use syn::spanned::Spanned;

use crate::binding::{Builtin, Construct, FieldEntry, TypeEntry, ValueRef};
use crate::catalog::{BindingId, Catalog};
use crate::error::{ProfilerError, Result, Stage};
use crate::resolver::{
    Local, Namespace, Resolved, Resolver, Site, StdItem, ident_name, path_text, variant_index,
};
use crate::source::{CfgStatus, SourcePos, UserCrate, cfg_status};
use crate::yaml::{Map, Value};

/// The deepest nesting the decoder follows (values, consts and lets together).
pub const MAX_DEPTH: usize = 128;

const CANNOT: &str = "this value cannot be determined statically";

/// The type an expression must have: a manifest reference inside one binding crate.
#[derive(Clone, Copy, Debug)]
pub struct Expected<'c> {
    /// The crate whose `types` the reference is looked up in.
    pub binding: BindingId,
    pub value: &'c ValueRef,
}

/// Where an expression is read: the site of the expression and the locals
/// visible there.
#[derive(Clone, Copy)]
pub struct Context<'s, 'a> {
    pub site: Site,
    pub locals: &'s crate::resolver::Locals<'a>,
}

/// The parsed contents of every `vec![a, b, ..]` call in the user crates,
/// keyed by the address of the macro node. Built once before extraction so
/// the parsed expressions live as long as the crates.
#[derive(Default)]
pub struct MacroArena {
    lists: HashMap<usize, Vec<syn::Expr>>,
}

struct CollectVecs<'m> {
    lists: &'m mut HashMap<usize, Vec<syn::Expr>>,
}

impl<'ast> syn::visit::Visit<'ast> for CollectVecs<'_> {
    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        if !mac.path.segments.last().is_some_and(|s| s.ident == "vec") {
            return;
        }
        let parsed = mac.parse_body_with(
            syn::punctuated::Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated,
        );
        if let Ok(items) = parsed {
            let items: Vec<syn::Expr> = items.into_iter().collect();
            // Nested macros are keyed by their address inside `items`' heap
            // buffer, which does not move when `items` is stored below.
            for item in &items {
                syn::visit::visit_expr(self, item);
            }
            self.lists.insert(mac as *const syn::Macro as usize, items);
        }
    }
}

impl MacroArena {
    /// Parses every macro named `vec` in the crates (by its last path segment;
    /// the resolver decides later whether it is the standard `vec!`). Only the
    /// list form `vec![a, b, ..]` is stored.
    pub fn build(crates: &[UserCrate]) -> MacroArena {
        let mut lists = HashMap::new();
        let mut collect = CollectVecs { lists: &mut lists };
        for krate in crates {
            for module in &krate.modules {
                for item in &module.items {
                    syn::visit::Visit::visit_item(&mut collect, item);
                }
            }
        }
        MacroArena { lists }
    }

    /// The elements of a `vec![..]` call in list form.
    pub fn list(&self, mac: &syn::Macro) -> Option<&[syn::Expr]> {
        self.lists
            .get(&(mac as *const syn::Macro as usize))
            .map(Vec::as_slice)
    }
}

/// The attributes of any expression kind.
pub fn expr_attrs(expr: &syn::Expr) -> &[syn::Attribute] {
    use syn::Expr as E;
    match expr {
        E::Array(e) => &e.attrs,
        E::Assign(e) => &e.attrs,
        E::Async(e) => &e.attrs,
        E::Await(e) => &e.attrs,
        E::Binary(e) => &e.attrs,
        E::Block(e) => &e.attrs,
        E::Break(e) => &e.attrs,
        E::Call(e) => &e.attrs,
        E::Cast(e) => &e.attrs,
        E::Closure(e) => &e.attrs,
        E::Const(e) => &e.attrs,
        E::Continue(e) => &e.attrs,
        E::Field(e) => &e.attrs,
        E::ForLoop(e) => &e.attrs,
        E::Group(e) => &e.attrs,
        E::If(e) => &e.attrs,
        E::Index(e) => &e.attrs,
        E::Infer(e) => &e.attrs,
        E::Let(e) => &e.attrs,
        E::Lit(e) => &e.attrs,
        E::Loop(e) => &e.attrs,
        E::Macro(e) => &e.attrs,
        E::Match(e) => &e.attrs,
        E::MethodCall(e) => &e.attrs,
        E::Paren(e) => &e.attrs,
        E::Path(e) => &e.attrs,
        E::Range(e) => &e.attrs,
        E::RawAddr(e) => &e.attrs,
        E::Reference(e) => &e.attrs,
        E::Repeat(e) => &e.attrs,
        E::Return(e) => &e.attrs,
        E::Struct(e) => &e.attrs,
        E::Try(e) => &e.attrs,
        E::TryBlock(e) => &e.attrs,
        E::Tuple(e) => &e.attrs,
        E::Unary(e) => &e.attrs,
        E::Unsafe(e) => &e.attrs,
        E::While(e) => &e.attrs,
        E::Yield(e) => &e.attrs,
        _ => &[],
    }
}

/// The span of the first token of a path.
pub fn path_span(path: &syn::Path) -> Span {
    match (&path.leading_colon, path.segments.first()) {
        (Some(colon), _) => colon.spans[0],
        (None, Some(first)) => first.ident.span(),
        (None, None) => Span::call_site(),
    }
}

/// The span of the first token of an expression, without walking the whole tree.
pub fn first_span(expr: &syn::Expr) -> Span {
    use syn::Expr as E;
    if let Some(attr) = expr_attrs(expr).first() {
        return attr.pound_token.span;
    }
    match expr {
        E::Path(p) if p.qself.is_none() => path_span(&p.path),
        E::Struct(s) if s.qself.is_none() => path_span(&s.path),
        E::Call(c) => first_span(&c.func),
        E::MethodCall(m) => first_span(&m.receiver),
        E::Lit(l) => l.lit.span(),
        E::Reference(r) => r.and_token.span,
        E::Paren(p) => p.paren_token.span.open(),
        E::Array(a) => a.bracket_token.span.open(),
        E::Tuple(t) => t.paren_token.span.open(),
        E::Macro(m) => path_span(&m.mac.path),
        E::Field(f) => first_span(&f.base),
        E::Cast(c) => first_span(&c.expr),
        other => other.span(),
    }
}

/// A path to a let, const or static, ready to be read in its own context.
pub struct Followed<'a> {
    /// Where the initializer is read.
    pub site: Site,
    /// The initializer.
    pub expr: &'a syn::Expr,
    /// Identifies the definition, to detect cycles.
    pub key: SourcePos,
    /// The path as written.
    pub name: String,
}

/// Decodes values. One decoder is used for a whole extraction run so it can
/// record which generated struct literals were used.
pub struct Decoder<'r, 'a> {
    pub catalog: &'a Catalog,
    pub resolver: &'r Resolver<'a>,
    pub crates: &'a [UserCrate],
    pub macros: &'a MacroArena,
    depth: usize,
    /// Consts/statics/lets being decoded, to report cycles.
    active: Vec<SourcePos>,
    /// Positions of struct literals of root generated types that were decoded
    /// as declaration elements (directly, or through a let/const/static).
    consumed: BTreeSet<SourcePos>,
}

impl<'r, 'a> Decoder<'r, 'a> {
    pub fn new(resolver: &'r Resolver<'a>, macros: &'a MacroArena) -> Self {
        Decoder {
            catalog: resolver.catalog,
            resolver,
            crates: resolver.crates,
            macros,
            depth: 0,
            active: Vec::new(),
            consumed: BTreeSet::new(),
        }
    }

    /// The source position of a span read at `site`.
    pub fn pos(&self, site: Site, span: Span) -> SourcePos {
        self.crates[site.krate].pos(site.module, span)
    }

    fn fail(&self, site: Site, span: Span, message: impl Into<String>) -> ProfilerError {
        ProfilerError::at(Stage::Extract, self.pos(site, span).to_string(), message)
    }

    fn cannot(&self, site: Site, expr: &syn::Expr) -> ProfilerError {
        self.fail(site, first_span(expr), CANNOT)
    }

    /// Resolves a path read at `cx`.
    pub fn resolve(
        &self,
        cx: Context<'_, 'a>,
        path: &syn::Path,
        ns: Namespace,
    ) -> Result<Resolved<'a>> {
        let pos = self.pos(cx.site, path_span(path));
        self.resolver
            .resolve_value(cx.site, cx.locals, path, ns, &pos)
    }

    /// Resolves an expression that is a plain path (no `<T as U>::` part).
    fn resolve_expr(
        &self,
        cx: Context<'_, 'a>,
        expr: &syn::Expr,
        ns: Namespace,
    ) -> Result<Option<Resolved<'a>>> {
        match expr {
            syn::Expr::Path(p) if p.qself.is_none() => self.resolve(cx, &p.path, ns).map(Some),
            _ => Ok(None),
        }
    }

    /// True when `func` (a callee) is the given std associated function.
    fn is_std_fn(&self, cx: Context<'_, 'a>, func: &syn::Expr, name: &str) -> Result<bool> {
        let func = strip_parens(func);
        Ok(matches!(
            self.resolve_expr(cx, func, Namespace::Value)?,
            Some(Resolved::Std(StdItem::Other(ref path))) if path == name
        ))
    }

    /// True when the macro is the standard `vec!`.
    pub fn is_vec_macro(&self, cx: Context<'_, 'a>, mac: &syn::Macro) -> Result<bool> {
        let pos = self.pos(cx.site, path_span(&mac.path));
        Ok(matches!(
            self.resolver
                .resolve(cx.site, cx.locals, &mac.path, Namespace::Macro, &pos)?,
            Resolved::Std(StdItem::VecMacro)
        ))
    }

    fn enter(&mut self, site: Site, expr: &syn::Expr) -> Result<()> {
        if self.depth >= MAX_DEPTH {
            return Err(self.fail(site, first_span(expr), "this value is nested too deeply"));
        }
        self.depth += 1;
        Ok(())
    }

    /// Removes parentheses, invisible groups and `Box::new(..)`, and rejects
    /// cfg attributes on the expression.
    fn strip(&self, cx: Context<'_, 'a>, mut expr: &'a syn::Expr) -> Result<&'a syn::Expr> {
        loop {
            if expr_attrs(expr)
                .iter()
                .any(|a| a.path().is_ident("cfg") || a.path().is_ident("cfg_attr"))
            {
                return Err(self.fail(
                    cx.site,
                    first_span(expr),
                    "a value under #[cfg(...)] cannot be read statically",
                ));
            }
            match expr {
                syn::Expr::Paren(p) => expr = &p.expr,
                syn::Expr::Group(g) => expr = &g.expr,
                syn::Expr::Call(c)
                    if c.args.len() == 1 && self.is_std_fn(cx, &c.func, "Box::new")? =>
                {
                    expr = &c.args[0];
                }
                _ => return Ok(expr),
            }
        }
    }

    /// When `expr` is a path to an immutable let with an initializer, or to a
    /// const or static, returns its initializer and the context to read it in.
    /// A path to a parameter or other opaque local, a `static mut`, or an item
    /// under a non-test cfg is an error.
    pub fn follow(&self, cx: Context<'_, 'a>, expr: &'a syn::Expr) -> Result<Option<Followed<'a>>> {
        let syn::Expr::Path(p) = expr else {
            return Ok(None);
        };
        if p.qself.is_some() {
            return Ok(None);
        }
        let name = path_text(&p.path);
        match self.resolve(cx, &p.path, Namespace::Value)? {
            Resolved::Local(Local::Let { init, mark }) => {
                let site = Site {
                    krate: cx.site.krate,
                    module: cx.site.module,
                    mark,
                    items_only: false,
                };
                Ok(Some(Followed {
                    site,
                    expr: init,
                    key: self.pos(site, first_span(init)),
                    name,
                }))
            }
            Resolved::Local(Local::Opaque) => Err(self.fail(
                cx.site,
                first_span(expr),
                format!(
                    "{name} is not a value the profiler can read; use an immutable let, a const or a static with a literal value"
                ),
            )),
            Resolved::UserItem(item) => {
                let (attrs, init, ident) = match item.item {
                    syn::Item::Const(c) => (&c.attrs, &*c.expr, &c.ident),
                    syn::Item::Static(s) => {
                        if matches!(s.mutability, syn::StaticMutability::Mut(_)) {
                            return Err(self.fail(
                                cx.site,
                                first_span(expr),
                                format!("{name} is a static mut, which cannot be read statically"),
                            ));
                        }
                        (&s.attrs, &*s.expr, &s.ident)
                    }
                    _ => return Ok(None),
                };
                let module_cfg = self.crates[item.krate].modules[item.module].cfg.is_some();
                if module_cfg || matches!(cfg_status(attrs), CfgStatus::Conditional(_)) {
                    return Err(self.fail(
                        cx.site,
                        first_span(expr),
                        format!("{name} is under #[cfg(...)] and cannot be read statically"),
                    ));
                }
                let site = Site {
                    krate: item.krate,
                    module: item.module,
                    mark: item.block.unwrap_or_default(),
                    items_only: true,
                };
                Ok(Some(Followed {
                    site,
                    expr: init,
                    key: self.pos(site, ident.span()),
                    name,
                }))
            }
            _ => Ok(None),
        }
    }

    /// Reads a followed definition with `read`, reporting cycles.
    fn with_target<'s, T>(
        &mut self,
        cx: Context<'s, 'a>,
        at: &syn::Expr,
        target: Followed<'a>,
        read: impl FnOnce(&mut Self, Context<'s, 'a>, &'a syn::Expr) -> Result<T>,
    ) -> Result<T> {
        if self.active.contains(&target.key) {
            return Err(self.fail(
                cx.site,
                first_span(at),
                format!("{} refers to itself", target.name),
            ));
        }
        self.enter(cx.site, at)?;
        self.active.push(target.key);
        let inner = Context {
            site: target.site,
            locals: cx.locals,
        };
        let result = read(self, inner, target.expr);
        self.active.pop();
        self.depth -= 1;
        result
    }

    fn type_entry(&self, binding: BindingId, name: &str) -> Result<&'a TypeEntry> {
        self.catalog.get(binding).type_entry(name).ok_or_else(|| {
            ProfilerError::new(
                Stage::Internal,
                format!(
                    "{} has no type {name} in its binding manifest",
                    self.catalog.get(binding).label
                ),
            )
        })
    }

    /// Decodes a value of the expected type (stage `extract`, location = the
    /// expression). Accepted forms (parentheses and `Box::new(x)` are see-through):
    /// - `String`: `"s".to_owned()`, `"s".to_string()`, `"s".into()`,
    ///   `String::from("s")`, `String::new()`, and the same with a `&str` const/static;
    /// - `i64`: integer literal (no suffix or `i64`), unary minus, int const;
    /// - `f64`: float literal (no suffix or `f64`), unary minus, float const;
    /// - `bool`: `true`/`false`, bool const; `()`: `()` → Null;
    /// - `JsonValue`: `JsonValue::Null|Bool(..)|Integer(..)|Number(..)|String(..)|
    ///   Array(vec![..])|Object(BTreeMap::from([(k, v), ..]) or BTreeMap::new())`,
    ///   with `JsonValue` from the same binding crate;
    /// - scalar: `Type::Member` (or a member imported by `use`), member value written;
    /// - object: struct literal of exactly the expected type, see [`Decoder::object`];
    /// - wrapper: struct literal with its one field; gives that field's value;
    /// - collection: `Type(vec![..])`, `Type(vec![])`, `Type(Vec::new())`,
    ///   `Type(Vec::from([..]))` → Seq;
    /// - map: `Type(BTreeMap::from([(k, v), ..]))`, `Type(BTreeMap::new())` → Map
    ///   sorted by key; duplicate keys are an error;
    /// - union: `Type::Variant<n>(x)`, x decoded as `variants[n-1]`;
    /// - any path to an immutable `let` with an initializer, or to a const/static,
    ///   is followed (cycle: "<name> refers to itself").
    ///
    /// Anything else: "this value cannot be determined statically".
    /// A generated path of another type: "expected <Type>, found <path>".
    pub fn decode(
        &mut self,
        cx: Context<'_, 'a>,
        expr: &'a syn::Expr,
        expected: Expected<'_>,
    ) -> Result<Value> {
        self.enter(cx.site, expr)?;
        let result = self.decode_inner(cx, expr, expected);
        self.depth -= 1;
        result
    }

    fn decode_inner(
        &mut self,
        cx: Context<'_, 'a>,
        expr: &'a syn::Expr,
        expected: Expected<'_>,
    ) -> Result<Value> {
        let expr = self.strip(cx, expr)?;
        if let Some(target) = self.follow(cx, expr)? {
            return self.with_target(cx, expr, target, |d, cx, e| d.decode(cx, e, expected));
        }
        match expected.value {
            ValueRef::Builtin(builtin) => self.builtin(cx, expr, expected.binding, *builtin),
            ValueRef::Type(name) => {
                let ty = self.type_entry(expected.binding, name)?;
                match ty.construct {
                    Construct::Object | Construct::Wrapper => {
                        self.object(cx, expr, expected.binding, ty)
                    }
                    Construct::Scalar => self.scalar(cx, expr, expected.binding, ty),
                    Construct::Collection => self.collection(cx, expr, expected.binding, ty),
                    Construct::Map => self.map(cx, expr, expected.binding, ty),
                    Construct::Union => self.union(cx, expr, expected.binding, ty),
                    Construct::Any => self.json(cx, expr, expected.binding),
                }
            }
        }
    }

    /// "expected <Type>, found <path>" when `resolved` is another generated
    /// item, else the generic message.
    fn mismatch(
        &self,
        cx: Context<'_, 'a>,
        resolved: &Resolved<'a>,
        path: &syn::Path,
        expected: &str,
    ) -> ProfilerError {
        match resolved {
            Resolved::GeneratedType { .. }
            | Resolved::GeneratedMember { .. }
            | Resolved::JsonValue { .. }
            | Resolved::DeclarationStruct { .. } => self.fail(
                cx.site,
                path_span(path),
                format!("expected {expected}, found {}", path_text(path)),
            ),
            _ => self.fail(cx.site, path_span(path), CANNOT),
        }
    }

    fn scalar(
        &mut self,
        cx: Context<'_, 'a>,
        expr: &'a syn::Expr,
        binding: BindingId,
        ty: &'a TypeEntry,
    ) -> Result<Value> {
        let syn::Expr::Path(p) = expr else {
            return Err(self.cannot(cx.site, expr));
        };
        if p.qself.is_some() {
            return Err(self.cannot(cx.site, expr));
        }
        match self.resolve(cx, &p.path, Namespace::Value)? {
            Resolved::GeneratedMember {
                binding: b,
                native_name,
                member,
            } if b == binding && native_name == ty.native_name => match ty.member(&member) {
                Some(entry) => Ok(entry.value.clone()),
                None => Err(self.fail(
                    cx.site,
                    path_span(&p.path),
                    format!("{} has no member {member}", ty.native_name),
                )),
            },
            other => Err(self.mismatch(cx, &other, &p.path, &ty.native_name)),
        }
    }

    /// Checks that a call is `Type(arg)` for the expected newtype and returns the argument.
    fn newtype_arg(
        &self,
        cx: Context<'_, 'a>,
        expr: &'a syn::Expr,
        binding: BindingId,
        ty: &TypeEntry,
    ) -> Result<&'a syn::Expr> {
        let syn::Expr::Call(call) = expr else {
            return Err(self.cannot(cx.site, expr));
        };
        let func = strip_parens(&call.func);
        let syn::Expr::Path(p) = func else {
            return Err(self.cannot(cx.site, expr));
        };
        if p.qself.is_some() {
            return Err(self.cannot(cx.site, expr));
        }
        match self.resolve(cx, &p.path, Namespace::Value)? {
            Resolved::GeneratedType {
                binding: b,
                native_name,
            } if b == binding && native_name == ty.native_name => {}
            other => return Err(self.mismatch(cx, &other, &p.path, &ty.native_name)),
        }
        if call.args.len() != 1 {
            return Err(self.cannot(cx.site, expr));
        }
        Ok(&call.args[0])
    }

    fn collection(
        &mut self,
        cx: Context<'_, 'a>,
        expr: &'a syn::Expr,
        binding: BindingId,
        ty: &'a TypeEntry,
    ) -> Result<Value> {
        let arg = self.newtype_arg(cx, expr, binding, ty)?;
        let element = ty.element.as_ref().ok_or_else(|| {
            ProfilerError::new(
                Stage::Internal,
                format!("the collection {} has no element type", ty.native_name),
            )
        })?;
        let (site, items) = self.list(cx, arg)?;
        let item_cx = Context {
            site,
            locals: cx.locals,
        };
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            out.push(self.decode(
                item_cx,
                item,
                Expected {
                    binding,
                    value: element,
                },
            )?);
        }
        Ok(Value::Seq(out))
    }

    /// The elements of `vec![..]`, `Vec::new()` or `Vec::from([..])`, with the
    /// site they are written at.
    fn list(
        &mut self,
        cx: Context<'_, 'a>,
        expr: &'a syn::Expr,
    ) -> Result<(Site, Vec<&'a syn::Expr>)> {
        let expr = self.strip(cx, expr)?;
        if let Some(target) = self.follow(cx, expr)? {
            return self.with_target(cx, expr, target, |d, cx, e| d.list(cx, e));
        }
        match expr {
            syn::Expr::Macro(m) if self.is_vec_macro(cx, &m.mac)? => match self.macros.list(&m.mac)
            {
                Some(items) => Ok((cx.site, items.iter().collect())),
                None => Err(self.cannot(cx.site, expr)),
            },
            syn::Expr::Call(c)
                if c.args.is_empty() && self.is_std_fn(cx, &c.func, "Vec::new")? =>
            {
                Ok((cx.site, Vec::new()))
            }
            syn::Expr::Call(c)
                if c.args.len() == 1 && self.is_std_fn(cx, &c.func, "Vec::from")? =>
            {
                match self.strip(cx, &c.args[0])? {
                    syn::Expr::Array(array) => Ok((cx.site, array.elems.iter().collect())),
                    other => Err(self.cannot(cx.site, other)),
                }
            }
            _ => Err(self.cannot(cx.site, expr)),
        }
    }

    /// The `(key, value)` pairs of `BTreeMap::from([..])` or `BTreeMap::new()`.
    fn pairs(
        &mut self,
        cx: Context<'_, 'a>,
        expr: &'a syn::Expr,
    ) -> Result<(Site, Vec<(&'a syn::Expr, &'a syn::Expr)>)> {
        let expr = self.strip(cx, expr)?;
        if let Some(target) = self.follow(cx, expr)? {
            return self.with_target(cx, expr, target, |d, cx, e| d.pairs(cx, e));
        }
        let syn::Expr::Call(call) = expr else {
            return Err(self.cannot(cx.site, expr));
        };
        if call.args.is_empty() && self.is_std_fn(cx, &call.func, "BTreeMap::new")? {
            return Ok((cx.site, Vec::new()));
        }
        if call.args.len() != 1 || !self.is_std_fn(cx, &call.func, "BTreeMap::from")? {
            return Err(self.cannot(cx.site, expr));
        }
        let array = self.strip(cx, &call.args[0])?;
        let syn::Expr::Array(array) = array else {
            return Err(self.cannot(cx.site, array));
        };
        let mut out = Vec::with_capacity(array.elems.len());
        for elem in &array.elems {
            let pair = self.strip(cx, elem)?;
            match pair {
                syn::Expr::Tuple(t) if t.elems.len() == 2 => out.push((&t.elems[0], &t.elems[1])),
                _ => return Err(self.cannot(cx.site, pair)),
            }
        }
        Ok((cx.site, out))
    }

    /// Decodes map entries with string keys, sorted by key.
    fn entries(
        &mut self,
        cx: Context<'_, 'a>,
        expr: &'a syn::Expr,
        binding: BindingId,
        value: Option<&'a ValueRef>,
    ) -> Result<Value> {
        let (site, pairs) = self.pairs(cx, expr)?;
        let pair_cx = Context {
            site,
            locals: cx.locals,
        };
        let mut map = Map::new();
        for (key_expr, value_expr) in pairs {
            let key = match self.builtin(pair_cx, key_expr, binding, Builtin::String)? {
                Value::String(key) => key,
                _ => return Err(self.cannot(site, key_expr)),
            };
            if map.contains_key(&key) {
                return Err(self.fail(
                    site,
                    first_span(key_expr),
                    format!("the key \"{key}\" is given twice"),
                ));
            }
            let decoded = match value {
                Some(value) => self.decode(pair_cx, value_expr, Expected { binding, value })?,
                None => self.json(pair_cx, value_expr, binding)?,
            };
            map.insert(key, decoded);
        }
        map.sort_keys();
        Ok(Value::Map(map))
    }

    fn map(
        &mut self,
        cx: Context<'_, 'a>,
        expr: &'a syn::Expr,
        binding: BindingId,
        ty: &'a TypeEntry,
    ) -> Result<Value> {
        let arg = self.newtype_arg(cx, expr, binding, ty)?;
        let element = ty.element.as_ref().ok_or_else(|| {
            ProfilerError::new(
                Stage::Internal,
                format!("the map {} has no value type", ty.native_name),
            )
        })?;
        self.enter(cx.site, expr)?;
        let result = self.entries(cx, arg, binding, Some(element));
        self.depth -= 1;
        result
    }

    fn union(
        &mut self,
        cx: Context<'_, 'a>,
        expr: &'a syn::Expr,
        binding: BindingId,
        ty: &'a TypeEntry,
    ) -> Result<Value> {
        let syn::Expr::Call(call) = expr else {
            if let syn::Expr::Path(p) = expr
                && p.qself.is_none()
            {
                let resolved = self.resolve(cx, &p.path, Namespace::Value)?;
                return Err(self.mismatch(cx, &resolved, &p.path, &ty.native_name));
            }
            return Err(self.cannot(cx.site, expr));
        };
        let syn::Expr::Path(p) = strip_parens(&call.func) else {
            return Err(self.cannot(cx.site, expr));
        };
        if p.qself.is_some() {
            return Err(self.cannot(cx.site, expr));
        }
        let variant = match self.resolve(cx, &p.path, Namespace::Value)? {
            Resolved::GeneratedMember {
                binding: b,
                native_name,
                member,
            } if b == binding && native_name == ty.native_name => {
                variant_index(&member, ty.variants.len())
            }
            other => return Err(self.mismatch(cx, &other, &p.path, &ty.native_name)),
        };
        let Some(n) = variant else {
            return Err(self.cannot(cx.site, expr));
        };
        if call.args.len() != 1 {
            return Err(self.cannot(cx.site, expr));
        }
        self.decode(
            cx,
            &call.args[0],
            Expected {
                binding,
                value: &ty.variants[n - 1],
            },
        )
    }

    /// Decodes a generated `JsonValue` of `binding`.
    fn json(
        &mut self,
        cx: Context<'_, 'a>,
        expr: &'a syn::Expr,
        binding: BindingId,
    ) -> Result<Value> {
        self.enter(cx.site, expr)?;
        let result = self.json_inner(cx, expr, binding);
        self.depth -= 1;
        result
    }

    fn json_inner(
        &mut self,
        cx: Context<'_, 'a>,
        expr: &'a syn::Expr,
        binding: BindingId,
    ) -> Result<Value> {
        let expr = self.strip(cx, expr)?;
        if let Some(target) = self.follow(cx, expr)? {
            return self.with_target(cx, expr, target, |d, cx, e| d.json(cx, e, binding));
        }
        let (path, args) = match expr {
            syn::Expr::Path(p) if p.qself.is_none() => (&p.path, None),
            syn::Expr::Call(c) => match strip_parens(&c.func) {
                syn::Expr::Path(p) if p.qself.is_none() => (&p.path, Some(&c.args)),
                _ => return Err(self.cannot(cx.site, expr)),
            },
            _ => return Err(self.cannot(cx.site, expr)),
        };
        let member = match self.resolve(cx, path, Namespace::Value)? {
            Resolved::GeneratedMember {
                binding: b,
                native_name,
                member,
            } if b == binding && native_name == "JsonValue" => member,
            other => return Err(self.mismatch(cx, &other, path, "JsonValue")),
        };
        match (member.as_str(), args) {
            ("Null", None) => Ok(Value::Null),
            (_, Some(args)) if args.len() == 1 => {
                let arg = &args[0];
                match member.as_str() {
                    "Bool" => self.builtin(cx, arg, binding, Builtin::Bool),
                    "Integer" => self.builtin(cx, arg, binding, Builtin::I64),
                    "Number" => self.builtin(cx, arg, binding, Builtin::F64),
                    "String" => self.builtin(cx, arg, binding, Builtin::String),
                    "Array" => {
                        let (site, items) = self.list(cx, arg)?;
                        let item_cx = Context {
                            site,
                            locals: cx.locals,
                        };
                        let mut out = Vec::with_capacity(items.len());
                        for item in items {
                            out.push(self.json(item_cx, item, binding)?);
                        }
                        Ok(Value::Seq(out))
                    }
                    "Object" => self.entries(cx, arg, binding, None),
                    _ => Err(self.cannot(cx.site, expr)),
                }
            }
            _ => Err(self.cannot(cx.site, expr)),
        }
    }

    /// Decodes one struct-literal field. When `field.required` is false the
    /// expression must be `None` (→ `Ok(None)`, the key is left out) or
    /// `Some(x)` / `Option::Some(x)`.
    pub fn field(
        &mut self,
        cx: Context<'_, 'a>,
        expr: &'a syn::Expr,
        binding: BindingId,
        field: &FieldEntry,
    ) -> Result<Option<Value>> {
        let expected = Expected {
            binding,
            value: &field.value,
        };
        if field.required {
            return self.decode(cx, expr, expected).map(Some);
        }
        self.enter(cx.site, expr)?;
        let result = self.optional(cx, expr, expected);
        self.depth -= 1;
        result
    }

    fn optional(
        &mut self,
        cx: Context<'_, 'a>,
        expr: &'a syn::Expr,
        expected: Expected<'_>,
    ) -> Result<Option<Value>> {
        let expr = self.strip(cx, expr)?;
        if let Some(target) = self.follow(cx, expr)? {
            return self.with_target(cx, expr, target, |d, cx, e| d.optional(cx, e, expected));
        }
        match expr {
            syn::Expr::Path(p) if p.qself.is_none() => {
                match self.resolve(cx, &p.path, Namespace::Value)? {
                    Resolved::Std(StdItem::None) => Ok(None),
                    _ => Err(self.fail(
                        cx.site,
                        path_span(&p.path),
                        "an optional field must be None or Some(..)",
                    )),
                }
            }
            syn::Expr::Call(c) if c.args.len() == 1 => {
                match self.resolve_expr(cx, strip_parens(&c.func), Namespace::Value)? {
                    Some(Resolved::Std(StdItem::Some)) => {
                        self.decode(cx, &c.args[0], expected).map(Some)
                    }
                    _ => Err(self.fail(
                        cx.site,
                        first_span(expr),
                        "an optional field must be None or Some(..)",
                    )),
                }
            }
            _ => Err(self.fail(
                cx.site,
                first_span(expr),
                "an optional field must be None or Some(..)",
            )),
        }
    }

    /// Decodes an object or wrapper literal of `ty`:
    /// `Type { f: v, .. }`; field names are matched with `r#` removed
    /// ("<Type> has no field <f>"); a field given twice is an error; a missing field
    /// is an error unless the literal ends with `..Default::default()` or
    /// `..Type::default()` and every missing field is optional ("<Type> is missing
    /// the field <f>"). Any other `..base` is read as a value of the same type
    /// (a const, static, immutable let or literal) and gives the missing fields.
    /// `Type::default()` and `Default::default()` are accepted when every field
    /// is optional.
    /// Objects give a Map in manifest field order keyed by sourceName; wrappers
    /// give their field's value.
    pub fn object(
        &mut self,
        cx: Context<'_, 'a>,
        expr: &'a syn::Expr,
        binding: BindingId,
        ty: &TypeEntry,
    ) -> Result<Value> {
        let fields = self.object_fields(cx, expr, binding, ty)?;
        Ok(build(ty, fields))
    }

    /// The field values of an object or wrapper literal, in manifest order
    /// (`None` for an absent optional field).
    fn object_fields(
        &mut self,
        cx: Context<'_, 'a>,
        expr: &'a syn::Expr,
        binding: BindingId,
        ty: &TypeEntry,
    ) -> Result<Vec<Option<Value>>> {
        self.enter(cx.site, expr)?;
        let result = self.object_inner(cx, expr, binding, ty);
        self.depth -= 1;
        result
    }

    fn object_inner(
        &mut self,
        cx: Context<'_, 'a>,
        expr: &'a syn::Expr,
        binding: BindingId,
        ty: &TypeEntry,
    ) -> Result<Vec<Option<Value>>> {
        let expr = self.strip(cx, expr)?;
        if let Some(target) = self.follow(cx, expr)? {
            return self.with_target(cx, expr, target, |d, cx, e| {
                d.object_fields(cx, e, binding, ty)
            });
        }
        match expr {
            syn::Expr::Struct(s) => self.struct_literal(cx, s, binding, ty),
            syn::Expr::Call(c)
                if c.args.is_empty() && self.is_default_call(cx, &c.func, binding, ty)? =>
            {
                if let Some(missing) = ty.fields.iter().find(|f| f.required) {
                    return Err(self.fail(
                        cx.site,
                        first_span(expr),
                        format!(
                            "{} is missing the field {}",
                            ty.native_name,
                            unraw(&missing.native_name)
                        ),
                    ));
                }
                Ok(vec![None; ty.fields.len()])
            }
            syn::Expr::Path(p) if p.qself.is_none() => {
                let resolved = self.resolve(cx, &p.path, Namespace::Value)?;
                Err(self.mismatch(cx, &resolved, &p.path, &ty.native_name))
            }
            _ => Err(self.cannot(cx.site, expr)),
        }
    }

    fn struct_literal(
        &mut self,
        cx: Context<'_, 'a>,
        s: &'a syn::ExprStruct,
        binding: BindingId,
        ty: &TypeEntry,
    ) -> Result<Vec<Option<Value>>> {
        let at = path_span(&s.path);
        if s.qself.is_some() {
            return Err(self.fail(cx.site, at, CANNOT));
        }
        match self.resolve(cx, &s.path, Namespace::Type)? {
            Resolved::GeneratedType {
                binding: b,
                native_name,
            } if b == binding && native_name == ty.native_name => {}
            _ => {
                return Err(self.fail(
                    cx.site,
                    at,
                    format!("expected {}, found {}", ty.native_name, path_text(&s.path)),
                ));
            }
        }
        let mut given: Vec<Option<Value>> = vec![None; ty.fields.len()];
        let mut seen = vec![false; ty.fields.len()];
        for fv in &s.fields {
            let member_span = match &fv.member {
                syn::Member::Named(ident) => ident.span(),
                syn::Member::Unnamed(index) => index.span,
            };
            if fv
                .attrs
                .iter()
                .any(|a| a.path().is_ident("cfg") || a.path().is_ident("cfg_attr"))
            {
                return Err(self.fail(
                    cx.site,
                    member_span,
                    "a field under #[cfg(...)] cannot be read statically",
                ));
            }
            let name = match &fv.member {
                syn::Member::Named(ident) => ident_name(ident),
                syn::Member::Unnamed(index) => index.index.to_string(),
            };
            let Some(index) = ty.fields.iter().position(|f| unraw(&f.native_name) == name) else {
                return Err(self.fail(
                    cx.site,
                    member_span,
                    format!("{} has no field {name}", ty.native_name),
                ));
            };
            if seen[index] {
                return Err(self.fail(
                    cx.site,
                    member_span,
                    format!("{} has the field {name} twice", ty.native_name),
                ));
            }
            seen[index] = true;
            given[index] = self.field(cx, &fv.expr, binding, &ty.fields[index])?;
        }
        let defaulted = match &s.rest {
            Some(rest) => {
                let rest_expr = self.strip(cx, rest)?;
                match rest_expr {
                    syn::Expr::Call(c)
                        if c.args.is_empty()
                            && self.is_default_call(cx, &c.func, binding, ty)? =>
                    {
                        true
                    }
                    _ => {
                        let base = self.object_fields(cx, rest_expr, binding, ty)?;
                        for ((value, seen), from_base) in given.iter_mut().zip(&seen).zip(base) {
                            if !seen {
                                *value = from_base;
                            }
                        }
                        seen.iter_mut().for_each(|seen| *seen = true);
                        true
                    }
                }
            }
            None => false,
        };
        for (index, field) in ty.fields.iter().enumerate() {
            if !seen[index] && (field.required || !defaulted) {
                return Err(self.fail(
                    cx.site,
                    at,
                    format!(
                        "{} is missing the field {}",
                        ty.native_name,
                        unraw(&field.native_name)
                    ),
                ));
            }
        }
        if !ty.implements.is_empty() {
            self.consume(self.pos(cx.site, at));
        }
        Ok(given)
    }

    /// True for `Default::default` or `<Type>::default` where `Type` is `ty`.
    fn is_default_call(
        &self,
        cx: Context<'_, 'a>,
        func: &syn::Expr,
        binding: BindingId,
        ty: &TypeEntry,
    ) -> Result<bool> {
        let syn::Expr::Path(p) = strip_parens(func) else {
            return Ok(false);
        };
        if p.qself.is_some() {
            return Ok(false);
        }
        if matches!(
            self.resolve(cx, &p.path, Namespace::Value)?,
            Resolved::Std(StdItem::Other(ref name)) if name == "Default::default"
        ) {
            return Ok(true);
        }
        if p.path.segments.len() < 2 || p.path.segments.last().is_none_or(|s| s.ident != "default")
        {
            return Ok(false);
        }
        let mut prefix = p.path.clone();
        prefix.segments.pop();
        prefix.segments.pop_punct();
        Ok(matches!(
            self.resolve(cx, &prefix, Namespace::Type)?,
            Resolved::GeneratedType { binding: b, native_name }
                if b == binding && native_name == ty.native_name
        ))
    }

    /// Decodes a builtin.
    pub fn builtin(
        &mut self,
        cx: Context<'_, 'a>,
        expr: &'a syn::Expr,
        binding: BindingId,
        builtin: Builtin,
    ) -> Result<Value> {
        self.enter(cx.site, expr)?;
        let result = self.builtin_inner(cx, expr, binding, builtin);
        self.depth -= 1;
        result
    }

    fn builtin_inner(
        &mut self,
        cx: Context<'_, 'a>,
        expr: &'a syn::Expr,
        binding: BindingId,
        builtin: Builtin,
    ) -> Result<Value> {
        let expr = self.strip(cx, expr)?;
        if let Some(target) = self.follow(cx, expr)? {
            return self.with_target(cx, expr, target, |d, cx, e| {
                d.builtin(cx, e, binding, builtin)
            });
        }
        match builtin {
            Builtin::String => self.string(cx, expr).map(Value::String),
            Builtin::Bool => match expr {
                syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Bool(b),
                    ..
                }) => Ok(Value::Bool(b.value)),
                _ => Err(self.cannot(cx.site, expr)),
            },
            Builtin::I64 => self.number(cx, expr, binding, false),
            Builtin::F64 => self.number(cx, expr, binding, true),
            Builtin::Unit => match expr {
                syn::Expr::Tuple(t) if t.elems.is_empty() => Ok(Value::Null),
                _ => Err(self.cannot(cx.site, expr)),
            },
            Builtin::JsonValue => self.json(cx, expr, binding),
        }
    }

    fn string(&mut self, cx: Context<'_, 'a>, expr: &'a syn::Expr) -> Result<String> {
        match expr {
            syn::Expr::MethodCall(m)
                if m.args.is_empty()
                    && m.turbofish.is_none()
                    && matches!(
                        m.method.to_string().as_str(),
                        "to_owned" | "to_string" | "into"
                    ) =>
            {
                self.str_literal(cx, &m.receiver)
            }
            syn::Expr::Call(c) => {
                if c.args.len() == 1 && self.is_std_fn(cx, &c.func, "String::from")? {
                    self.str_literal(cx, &c.args[0])
                } else if c.args.is_empty() && self.is_std_fn(cx, &c.func, "String::new")? {
                    Ok(String::new())
                } else {
                    Err(self.cannot(cx.site, expr))
                }
            }
            _ => Err(self.cannot(cx.site, expr)),
        }
    }

    /// A `&str`: a string literal, or a const/static/let holding one.
    fn str_literal(&mut self, cx: Context<'_, 'a>, expr: &'a syn::Expr) -> Result<String> {
        let expr = self.strip(cx, expr)?;
        if let Some(target) = self.follow(cx, expr)? {
            return self.with_target(cx, expr, target, |d, cx, e| d.str_literal(cx, e));
        }
        match expr {
            syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(s),
                ..
            }) => Ok(s.value()),
            _ => Err(self.cannot(cx.site, expr)),
        }
    }

    /// An `i64` (`float == false`) or `f64` literal, possibly negated.
    fn number(
        &mut self,
        cx: Context<'_, 'a>,
        expr: &'a syn::Expr,
        binding: BindingId,
        float: bool,
    ) -> Result<Value> {
        match expr {
            syn::Expr::Unary(u) if matches!(u.op, syn::UnOp::Neg(_)) => {
                let inner = self.strip(cx, &u.expr)?;
                if !float
                    && let syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Int(i),
                        ..
                    }) = inner
                {
                    return self.integer(cx, i, true);
                }
                let builtin = if float { Builtin::F64 } else { Builtin::I64 };
                match self.builtin(cx, inner, binding, builtin)? {
                    Value::Int(n) => n.checked_neg().map(Value::Int).ok_or_else(|| {
                        self.fail(
                            cx.site,
                            first_span(expr),
                            "the integer does not fit in 64 bits",
                        )
                    }),
                    Value::Float(f) => Ok(Value::Float(-f)),
                    _ => Err(self.cannot(cx.site, expr)),
                }
            }
            syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Int(i),
                ..
            }) if !float => self.integer(cx, i, false),
            syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Int(i),
                ..
            }) if float && i.suffix() == "f64" => {
                let value: f64 = i
                    .base10_digits()
                    .parse()
                    .map_err(|_| self.fail(cx.site, i.span(), CANNOT))?;
                Ok(Value::Float(value))
            }
            syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Float(f),
                ..
            }) if float && matches!(f.suffix(), "" | "f64") => {
                let value: f64 = f
                    .base10_parse()
                    .map_err(|_| self.fail(cx.site, f.span(), CANNOT))?;
                if !value.is_finite() {
                    return Err(self.fail(cx.site, f.span(), "non-finite numbers are not allowed"));
                }
                Ok(Value::Float(value))
            }
            _ => Err(self.cannot(cx.site, expr)),
        }
    }

    fn integer(&self, cx: Context<'_, 'a>, lit: &syn::LitInt, negative: bool) -> Result<Value> {
        if !matches!(lit.suffix(), "" | "i64") {
            return Err(self.fail(cx.site, lit.span(), CANNOT));
        }
        let magnitude: i128 = lit
            .base10_parse()
            .map_err(|_| self.fail(cx.site, lit.span(), "the integer does not fit in 64 bits"))?;
        let value = if negative { -magnitude } else { magnitude };
        i64::try_from(value)
            .map(Value::Int)
            .map_err(|_| self.fail(cx.site, lit.span(), "the integer does not fit in 64 bits"))
    }

    /// Records a root generated struct literal as used by a declaration.
    pub fn consume(&mut self, pos: SourcePos) {
        self.consumed.insert(pos);
    }

    pub fn consumed(&self) -> &BTreeSet<SourcePos> {
        &self.consumed
    }
}

/// Removes parentheses and invisible groups.
pub fn strip_parens(mut expr: &syn::Expr) -> &syn::Expr {
    loop {
        match expr {
            syn::Expr::Paren(p) => expr = &p.expr,
            syn::Expr::Group(g) => expr = &g.expr,
            _ => return expr,
        }
    }
}

fn unraw(name: &str) -> &str {
    name.strip_prefix("r#").unwrap_or(name)
}

/// The value of a decoded literal: a Map in manifest field order for an
/// object (absent optional fields left out), the field's value for a wrapper.
fn build(ty: &TypeEntry, given: Vec<Option<Value>>) -> Value {
    if ty.construct == Construct::Wrapper {
        return given.into_iter().next().flatten().unwrap_or(Value::Null);
    }
    let mut map = Map::new();
    for (field, value) in ty.fields.iter().zip(given) {
        if let Some(value) = value {
            map.insert(field.source_name.clone(), value);
        }
    }
    Value::Map(map)
}

#[cfg(test)]
mod tests {
    use crate::extractor::testkit::{error, extract_lib, yaml};

    fn http_with(response_schema: &str) -> String {
        format!(
            "use rc::*;\nuse std::collections::BTreeMap;\nuse SimpleSchemaVariant3::*;\npub fn run() {{ api(&[&Http {{ operations: Some(HttpOperations(vec![HttpOperationsItem {{ method: Method::Post, path: \"/p\".into(), request_body_schema: None, response_schema: {response_schema} }}])), spec: None }}]); }}\n"
        )
    }

    fn target(value: &str) -> String {
        format!(
            "use rc_conformance_heterogeneous_union::*;\npub fn run() {{ selector(&[&InterfaceTarget {{}}, &TargetTarget {{ value: {value} }}]); }}\n"
        )
    }

    fn read(source: &str) -> String {
        yaml(&extract_lib(source).unwrap_or_else(|e| panic!("{e:?}")))
    }

    #[test]
    fn unions_pick_the_written_variant() {
        let out = read(&http_with(
            "Some(ResponseSchema::Variant1(ResponseSchemaVariant1(vec![SimpleSchema::Variant3(Number), SimpleSchema::Variant1(SimpleSchemaVariant1(Vec::new())), SimpleSchema::Variant2(SimpleSchemaVariant2(BTreeMap::new()))])))",
        ));
        assert!(
            out.contains("responseSchema:\n          - number\n          - []\n          - {}\n"),
            "{out}"
        );
        let out = read(&http_with(
            "Some(ResponseSchema::Variant3(ResponseSchemaVariant3::Null))",
        ));
        assert!(
            out.contains("responseSchema: \"null\"\n") || out.contains("responseSchema: 'null'\n"),
            "{out}"
        );
        assert!(
            error(&http_with("Some(ResponseSchema::Variant4(x))"))
                .ends_with("ResponseSchema has no member Variant4")
        );
        assert!(
            error(&http_with("Some(SimpleSchema::Variant3(Null))"))
                .ends_with("expected ResponseSchema, found SimpleSchema::Variant3")
        );
        // A union of an object and a string.
        assert_eq!(
            read(&target(
                "TargetValue::Variant1(TargetValueVariant1 { id: \"a\".into() })"
            )),
            "- kind: selector\n  interface:\n    type: target\n  target:\n    id: a\n"
        );
        assert_eq!(
            read(&target("TargetValue::Variant2(\"b\".to_owned())")),
            "- kind: selector\n  interface:\n    type: target\n  target: b\n"
        );
        assert!(
            error(&target("TargetValue::Variant3(String::new())"))
                .ends_with("TargetValue has no member Variant3")
        );
        assert!(
            error(&target("TargetValueVariant1 { id: String::new() }"))
                .ends_with("this value cannot be determined statically")
        );
    }

    #[test]
    fn options_strings_and_paths() {
        let out = read(
            r#"use rc::{api, Http, Spec, Format};
const VERSION: &str = "2.0";
static URI: &str = "u";
pub fn run() {
    let version = VERSION;
    api(&[&Http { operations: std::option::Option::None, spec: Option::Some(Spec { format: (Format::Openapi), uri: URI.to_string(), version: Some(version.into()) }) }]);
}
"#,
        );
        assert_eq!(
            out,
            "- kind: api\n  interface:\n    type: http\n    spec:\n      format: openapi\n      uri: u\n      version: '2.0'\n"
        );
        assert!(
            error("use rc::*;\npub fn run() { api(&[&Http { operations: None, spec: Some(Spec { format: Format::Openapi, uri: \"u\", version: None }) }]); }\n")
                .ends_with("this value cannot be determined statically")
        );
        assert!(
            error("use rc::*;\nstatic mut U: &str = \"u\";\npub fn run() { api(&[&Http { operations: None, spec: Some(Spec { format: Format::Openapi, uri: U.to_owned(), version: None }) }]); }\n")
                .ends_with("U is a static mut, which cannot be read statically")
        );
    }

    #[test]
    fn wrappers_and_defaults() {
        assert!(
            error("use rc::*;\npub fn run() { api(&[&Smtp::default()]); }\n")
                .ends_with("Smtp is missing the field operations")
        );
        assert!(
            error("use rc::*;\npub fn run() { cache(&[&Default::default()]); }\n")
                .ends_with("only types generated by a binding crate can be passed to cache")
        );
        let out = read(
            "use rc::*;\npub fn run() { api(&[&Smtp { operations: SmtpOperations(Vec::from([SmtpOperationsItem::Send, SmtpOperationsItem::Send])) }]); }\n",
        );
        assert_eq!(
            out,
            "- kind: api\n  interface:\n    type: smtp\n    operations:\n      - send\n      - send\n"
        );
        // A required field of an interface, and the value of a wrapper.
        let owned = "use rc_conformance_owned_kind_interface::*;\n";
        assert!(
            error(&format!(
                "{owned}pub fn run() {{ service(&[&Http::default()]); }}\n"
            ))
            .ends_with("Http is missing the field endpoint")
        );
        assert!(
            error(&format!(
                "{owned}pub fn run() {{ service(&[&Http {{ endpoint: String::new() }}, &Region::default()]); }}\n"
            ))
            .ends_with("Region is missing the field value")
        );
        assert!(
            error(&format!(
                "{owned}pub fn run() {{ service(&[&Http {{ endpoint: String::new() }}, &Region {{ value: None }}]); }}\n"
            ))
            .ends_with("this value cannot be determined statically")
        );
    }

    #[test]
    fn struct_update_reads_a_const_or_let_base() {
        let out = read(
            "use rc::*;\nconst BASE: KeyValue = KeyValue { engine: Some(KeyValueEngine::Redis) };\npub fn run() { cache(&[&KeyValue { ..BASE }]); }\n",
        );
        assert_eq!(
            out,
            "- kind: cache\n  interface:\n    type: key_value\n    engine: redis\n"
        );
        let out = read(
            "use rc::*;\npub fn run() { let base = HttpOperationsItem { method: Method::Post, path: \"/p\".into(), request_body_schema: None, response_schema: None }; api(&[&Http { operations: Some(HttpOperations(vec![HttpOperationsItem { method: Method::Get, ..base }])), spec: None }]); }\n",
        );
        assert!(
            out.contains("method: GET") && out.contains("path: /p"),
            "{out}"
        );
        assert!(
            error("use rc::*;\nfn base() -> KeyValue { KeyValue::default() }\npub fn run() { cache(&[&KeyValue { ..base() }]); }\n")
                .ends_with("this value cannot be determined statically")
        );
    }

    /// A `widget` declaration of the made-up crate `demo` whose settings
    /// hold the given `JsonValue` items.
    fn settings(values: &str) -> String {
        format!(
            "use demo::*;\npub fn run() {{ widget(&[&Gadget {{ parts: Parts(vec![]), ratio: None }}, &Settings {{ values: SettingsValues(vec![{values}]) }}]); }}\n"
        )
    }

    #[test]
    fn json_values_must_come_from_the_same_crate() {
        assert!(
            error(&settings("JsonValue::Bool(1)"))
                .ends_with("this value cannot be determined statically")
        );
        let out = read(&settings(
            "JsonValue::Number(-2.5e3), JsonValue::Number(1f64)",
        ));
        assert!(
            out.contains("values:\n      - -2500.0\n      - 1.0\n"),
            "{out}"
        );
        // The JsonValue of another crate does not fit here.
        assert!(
            error(&settings("other::JsonValue::Null"))
                .ends_with("expected JsonValue, found other::JsonValue::Null"),
            "{}",
            error(&settings("other::JsonValue::Null"))
        );
    }

    #[test]
    fn deep_nesting_is_refused() {
        // Each const wraps the one before, so the value nests deeply while
        // the source text does not.
        let mut consts = String::from("const S0: SimpleSchema = SimpleSchema::Variant3(Null);\n");
        for i in 1..=80 {
            consts.push_str(&format!(
                "const S{i}: SimpleSchema = SimpleSchema::Variant1(SimpleSchemaVariant1(vec![S{}]));\n",
                i - 1
            ));
        }
        let source = format!(
            "{consts}{}",
            http_with("Some(ResponseSchema::Variant1(ResponseSchemaVariant1(vec![S80])))")
        );
        assert!(
            error(&source).ends_with("this value is nested too deeply"),
            "{}",
            error(&source)
        );
    }
}
