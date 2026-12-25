//! Decides whether other crates can tell two versions of a crate apart.
//!
//! Other crates see a function's signature. They see its *body* only when they
//! have to compile it themselves (generic, `#[inline]`, `const`) or when the
//! body decides a type (`async`, `-> impl Trait`). For every other function the
//! body does not count. Neither does test code, nor private items that nothing
//! visible mentions. When in doubt, things count.

use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use syn::visit::{self, Visit};
use syn::visit_mut::{self, VisitMut};
use syn::{
    Attribute, Block, GenericParam, Generics, ImplItem, Item, Meta, Signature, Stmt, UseTree,
    Visibility,
};

/// Names something in `new` or `old` that other crates could see changing, or
/// `None` if they cannot. Takes all files of the crate, by path.
pub fn visible_change(
    old: &BTreeMap<String, Vec<u8>>,
    new: &BTreeMap<String, Vec<u8>>,
) -> Option<String> {
    if let Some(p) = old.keys().find(|p| !new.contains_key(*p)) {
        return Some(format!("{} is gone", short(p)));
    }
    if let Some(p) = new.keys().find(|p| !old.contains_key(*p)) {
        return Some(format!("{} is new", short(p)));
    }
    let changed: Vec<&String> = new.keys().filter(|p| old[*p] != new[*p]).collect();
    let mut before: Crate = read_all(&changed, old);
    let mut after: Crate = read_all(&changed, new);
    if before.values().eq(after.values()) {
        return None;
    }
    if let Some(what) = before.iter().find_map(|(p, a)| a.differs(p, &after[p])) {
        return Some(what);
    }
    // Private items changed. They only matter if something visible, in any
    // file, leads to them.
    let same = new.keys().filter(|p| !after.contains_key(p.as_str()));
    let same = read_all(&same.collect::<Vec<_>>(), new);
    before.extend(same.iter().map(|(p, s)| (*p, s.clone())));
    after.extend(same);
    let (a, b) = (reached(&before), reached(&after));
    let item = b.symmetric_difference(&a).next()?;
    Some(format!("{} in {}", item.name, short(&item.place)))
}

/// All files, by path.
type Crate<'a> = BTreeMap<&'a str, Source>;

/// The directory where a file's submodules are.
fn home(path: &str) -> String {
    let stem = path.strip_suffix(".rs").unwrap_or(path);
    let (dir, name) = stem.rsplit_once(['/', '\\']).unwrap_or(("", stem));
    // Any file can be the root of a crate, but only these two usually are.
    let is_root = ["lib", "main", "mod"].contains(&name);
    if is_root { dir } else { stem }.to_string()
}

fn short(place: &str) -> &str {
    let file = place.split(" mod ").next().unwrap_or(place);
    let file = file.split(" impl ").next().unwrap_or(file);
    file.rsplit(['/', '\\']).next().unwrap_or(file)
}

fn read_all<'a>(paths: &[&'a String], files: &BTreeMap<String, Vec<u8>>) -> Crate<'a> {
    let next = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
    std::thread::scope(|s| {
        let work = || {
            let mut done = Vec::new();
            while let Some(p) = paths.get(next.fetch_add(1, Ordering::Relaxed)) {
                done.push((p.as_str(), Source::read(p, &files[*p])));
            }
            done
        };
        let handles: Vec<_> = (0..threads.min(paths.len()))
            .map(|_| s.spawn(work))
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().expect("parsing does not panic"))
            .collect()
    })
}

/// One file, taken apart.
#[derive(Clone, PartialEq)]
struct Source {
    visible: Vec<Visible>,
    private: BTreeSet<Private>,
    words: HashSet<String>,
    /// Macros that glue names together could mention an item unseen.
    glues: bool,
    /// Pulls in files at unusual places.
    scattered: bool,
}

#[derive(Clone, PartialEq)]
struct Visible {
    name: String,
    tokens: String,
}

/// An item that other crates cannot name.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Private {
    /// Tells items of the same name apart. Starts with the file.
    place: String,
    name: String,
    /// Without the body, if that is hidden.
    tokens: String,
    kind: Kind,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Item,
    /// An import, which only this module and those inside it can use.
    Import,
    /// Counts even if nothing mentions it.
    Exposed,
}

impl Source {
    fn read(path: &str, bytes: &[u8]) -> Self {
        let text = String::from_utf8_lossy(bytes);
        let mut private = Vec::new();
        let file = if path.ends_with(".rs") {
            syn::parse_file(&text).ok()
        } else {
            None
        };
        let scattered = text.contains("include!") || text.contains("#[path");
        let mut glues = false;
        let visible = match file {
            Some(mut file) => {
                glues = mentions(file.to_token_stream(), &["paste", "concat_idents"]);
                file.attrs.retain(|a| !is_comment(a));
                file.items
                    .iter_mut()
                    .for_each(|i| Comments.visit_item_mut(i));
                let names = Names::read(&file.items);
                strip_items(&mut file.items, path, &names, &mut private);
                let attrs = file.attrs.iter().map(|a| Visible {
                    name: "an attribute".into(),
                    tokens: a.to_token_stream().to_string(),
                });
                let items = file.items.iter().map(|i| Visible {
                    name: item_name(i),
                    tokens: i.to_token_stream().to_string(),
                });
                attrs.chain(items).collect()
            }
            None => vec![Visible {
                name: "something".into(),
                tokens: text.to_string(),
            }],
        };
        Self {
            words: visible
                .iter()
                .flat_map(|v| split_words(&v.tokens))
                .collect(),
            visible,
            private: private.into_iter().collect(),
            glues,
            scattered,
        }
    }

    /// Names a visible item that is not the same in `new`.
    fn differs(&self, path: &str, new: &Self) -> Option<String> {
        // Order counts, so that macros stay defined before their use.
        let (a, b) = (&self.visible, &new.visible);
        let same = a.iter().zip(b).take_while(|(x, y)| x == y).count();
        let longer = if b.len() < a.len() { a } else { b };
        let item = longer.get(same)?;
        Some(format!("{} in {}", item.name, short(path)))
    }
}

/// An impl that cannot change what types the compiler infers elsewhere.
fn is_common(i: &syn::ItemImpl) -> bool {
    i.trait_.as_ref().is_none_or(|(_, path, _)| {
        let name = path.segments.last().map(|s| s.ident.to_string());
        name.is_some_and(|n| COMMON_TRAITS.contains(&n.as_str()))
    })
}

/// The private items that visible ones mention, directly or not.
///
/// A name counts wherever it appears, also inside a string, as in
/// `#[serde(default = "name")]`.
fn reached(all: &Crate) -> BTreeSet<Private> {
    let files = || all.iter().map(|(p, s)| (*p, s));
    let glues = files().any(|(_, s)| s.glues);
    let scattered = files().any(|(_, s)| s.scattered);
    let mut words: BTreeMap<&str, HashSet<String>> =
        files().map(|(p, s)| (p, s.words.clone())).collect();
    let mut waiting: Vec<(&str, &Private)> = files()
        .flat_map(|(p, s)| s.private.iter().map(move |i| (p, i)))
        .collect();
    let mut found = BTreeSet::new();
    loop {
        let before = waiting.len();
        let mut new_words = Vec::new();
        waiting.retain(|(path, item)| {
            let near = item.kind == Kind::Import && !scattered;
            let hit = glues
                || item.kind == Kind::Exposed
                || words
                    .iter()
                    .filter(|(p, _)| !near || is_below(p, path))
                    .any(|(_, w)| w.contains(&item.name));
            if hit {
                new_words.push((*path, split_words(&item.tokens).collect::<Vec<_>>()));
                found.insert((*item).clone());
            }
            !hit
        });
        for (path, new) in new_words {
            words.entry(path).or_default().extend(new);
        }
        if waiting.len() == before {
            return found;
        }
    }
}

/// Whether the module in file `inner` is that of `outer` or inside it.
fn is_below(inner: &str, outer: &str) -> bool {
    if inner == outer {
        return true;
    }
    let dir = home(outer);
    inner
        .strip_prefix(&dir)
        .is_some_and(|r| dir.is_empty() || r.starts_with(['/', '\\']))
}

fn split_words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .map(Into::into)
}

/// The names that a file mentions outside `use`, and those of its private types.
struct Names {
    mentioned: HashSet<String>,
    private_types: HashSet<String>,
}

impl Names {
    fn read(items: &[Item]) -> Self {
        let mut names = Self {
            mentioned: HashSet::new(),
            private_types: HashSet::new(),
        };
        let mut public = HashSet::new();
        names.collect(items, &mut public);
        names.private_types.retain(|t| !public.contains(t));
        names
    }

    fn collect(&mut self, items: &[Item], public: &mut HashSet<String>) {
        for item in items {
            let (vis, name) = match item {
                Item::Use(_) => continue,
                Item::Mod(m) if m.content.is_some() => {
                    self.collect(&m.content.as_ref().expect("checked").1, public);
                    continue;
                }
                Item::Struct(i) => (Some(&i.vis), i.ident.to_string()),
                Item::Enum(i) => (Some(&i.vis), i.ident.to_string()),
                _ => (None, String::new()),
            };
            self.mentioned
                .extend(split_words(&item.to_token_stream().to_string()));
            if let Some(vis) = vis {
                if is_public(vis) || !data_attrs(item_attrs(item)) {
                    public.insert(name);
                } else {
                    self.private_types.insert(name);
                }
            }
        }
    }

    /// What a `use` brings in: name, path, and whether that is all it does.
    /// Globs may do more, and so may traits that are only there for their
    /// methods. The latter are never mentioned by name.
    fn brought_by(&self, tree: &UseTree) -> Vec<(String, String, bool)> {
        let mut found = Vec::new();
        self.walk(tree, "", &mut found);
        found
    }

    fn walk(&self, tree: &UseTree, path: &str, found: &mut Vec<(String, String, bool)>) {
        let (name, path) = match tree {
            UseTree::Path(p) => {
                return self.walk(&p.tree, &format!("{path}{} :: ", p.ident), found);
            }
            UseTree::Group(g) => return g.items.iter().for_each(|t| self.walk(t, path, found)),
            UseTree::Name(n) if n.ident == "self" => {
                let path = path.trim_end_matches(" :: ");
                let name = path.rsplit(" :: ").next().unwrap_or("");
                (name.to_string(), path.to_string())
            }
            UseTree::Name(n) => (n.ident.to_string(), format!("{path}{}", n.ident)),
            UseTree::Rename(r) => (r.rename.to_string(), format!("{path}{}", r.ident)),
            UseTree::Glob(_) => ("*".to_string(), format!("{path}*")),
        };
        let simple = self.mentioned.contains(&name);
        found.push((name, path, simple));
    }
}

fn item_name(item: &Item) -> String {
    let (kind, name) = match item {
        Item::Const(i) => ("const", i.ident.to_string()),
        Item::Enum(i) => ("enum", i.ident.to_string()),
        Item::Fn(i) => ("fn", i.sig.ident.to_string()),
        Item::Macro(i) => match &i.ident {
            Some(name) => ("macro", name.to_string()),
            None => ("call of", i.mac.path.to_token_stream().to_string()),
        },
        Item::Mod(i) => ("mod", i.ident.to_string()),
        Item::Static(i) => ("static", i.ident.to_string()),
        Item::Struct(i) => ("struct", i.ident.to_string()),
        Item::Trait(i) => ("trait", i.ident.to_string()),
        Item::Type(i) => ("type", i.ident.to_string()),
        Item::Impl(i) => ("impl of", i.self_ty.to_token_stream().to_string()),
        Item::Use(_) => ("a `use`", String::new()),
        _ => ("something", String::new()),
    };
    format!("{kind} {name}").trim_end().to_string()
}

fn is_test(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|a| match &a.meta {
        Meta::Path(p) => p.is_ident("test"),
        Meta::List(l) => l.path.is_ident("cfg") && l.tokens.to_string() == "test",
        _ => false,
    })
}

fn item_attrs(item: &Item) -> &[Attribute] {
    match item {
        Item::Const(i) => &i.attrs,
        Item::Enum(i) => &i.attrs,
        Item::Fn(i) => &i.attrs,
        Item::Impl(i) => &i.attrs,
        Item::Macro(i) => &i.attrs,
        Item::Mod(i) => &i.attrs,
        Item::Static(i) => &i.attrs,
        Item::Struct(i) => &i.attrs,
        Item::Trait(i) => &i.attrs,
        Item::Type(i) => &i.attrs,
        Item::Union(i) => &i.attrs,
        Item::Use(i) => &i.attrs,
        _ => &[],
    }
}

fn item_attrs_mut(item: &mut Item) -> Option<&mut Vec<Attribute>> {
    match item {
        Item::Const(i) => Some(&mut i.attrs),
        Item::Enum(i) => Some(&mut i.attrs),
        Item::Fn(i) => Some(&mut i.attrs),
        Item::Impl(i) => Some(&mut i.attrs),
        Item::Macro(i) => Some(&mut i.attrs),
        Item::Mod(i) => Some(&mut i.attrs),
        Item::Static(i) => Some(&mut i.attrs),
        Item::Struct(i) => Some(&mut i.attrs),
        Item::Trait(i) => Some(&mut i.attrs),
        Item::Type(i) => Some(&mut i.attrs),
        Item::Union(i) => Some(&mut i.attrs),
        Item::Use(i) => Some(&mut i.attrs),
        _ => None,
    }
}

fn strip_items(items: &mut Vec<Item>, place: &str, names: &Names, private: &mut Vec<Private>) {
    items.retain(|i| !is_test(item_attrs(i)));
    let mut numbers = impl_numbers(items).into_iter();
    let number = std::cell::Cell::new(None);
    // Private items without attributes that could be macros.
    let mut hide = |name: String, item: &dyn ToTokens, place: &str| {
        private.push(Private {
            place: place.into(),
            name,
            tokens: format!("{} {:?}", item.to_token_stream(), number.get()),
            kind: Kind::Item,
        });
        false
    };
    let mut nested = Vec::new();
    let mut keep = |item: &mut Item| {
        match item {
            Item::Fn(f) => {
                strip_fn(&mut f.attrs, &f.sig, &mut f.block);
                if is_public(&f.vis) || !plain_attrs(&f.attrs) {
                    return true;
                }
                hide(f.sig.ident.to_string(), f, place)
            }
            Item::Struct(i) if !is_public(&i.vis) && data_attrs(&i.attrs) => {
                hide(i.ident.to_string(), i, place)
            }
            Item::Enum(i) if !is_public(&i.vis) && data_attrs(&i.attrs) => {
                hide(i.ident.to_string(), i, place)
            }
            Item::Type(i) if !is_public(&i.vis) && plain_attrs(&i.attrs) => {
                hide(i.ident.to_string(), i, place)
            }
            // `const _` is a place for code that applies elsewhere.
            Item::Const(i)
                if !is_public(&i.vis)
                    && i.ident != "_"
                    && plain_attrs(&i.attrs)
                    && !expr_leaks(&i.expr) =>
            {
                hide(i.ident.to_string(), i, place)
            }
            Item::Static(i)
                if !is_public(&i.vis) && plain_attrs(&i.attrs) && !expr_leaks(&i.expr) =>
            {
                hide(i.ident.to_string(), i, place)
            }
            Item::Use(i) if !is_public(&i.vis) && plain_attrs(&i.attrs) => {
                let near = matches!(i.vis, Visibility::Inherited);
                let attrs = i.attrs.iter().map(|a| a.to_token_stream().to_string());
                let attrs: String = attrs.collect();
                let found = names.brought_by(&i.tree).into_iter();
                nested.extend(found.map(|(name, path, simple)| Private {
                    place: place.into(),
                    name,
                    tokens: format!("{attrs} use {path}"),
                    kind: match simple {
                        false => Kind::Exposed,
                        true if near => Kind::Import,
                        true => Kind::Item,
                    },
                }));
                false
            }
            Item::Impl(i) if plain_attrs(&i.attrs) => {
                let generic = is_generic(&i.generics);
                let inherent = i.trait_.is_none();
                let place = format!(
                    "{place} impl {} {}",
                    i.generics.to_token_stream(),
                    i.self_ty.to_token_stream()
                );
                i.items.retain_mut(|item| {
                    let ImplItem::Fn(f) = item else { return true };
                    if is_test(&f.attrs) {
                        return false;
                    }
                    if !generic {
                        strip_fn(&mut f.attrs, &f.sig, &mut f.block);
                    }
                    if !inherent || is_public(&f.vis) || !plain_attrs(&f.attrs) {
                        return true;
                    }
                    hide(f.sig.ident.to_string(), f, &place)
                });
                // A new block of only private methods is no change.
                if inherent && i.items.is_empty() {
                    return false;
                }
                // What a private type can do only matters to those who have one.
                let common = is_common(i);
                match type_name(&i.self_ty) {
                    Some(name) if common && names.private_types.contains(&name) => {
                        let tokens = format!("{} {:?}", i.to_token_stream(), number.get());
                        nested.push(Private {
                            place,
                            name,
                            tokens,
                            kind: Kind::Item,
                        });
                        false
                    }
                    _ => true,
                }
            }
            // Default methods in traits are generic over `Self`.
            _ => true,
        }
    };
    items.retain_mut(|item| {
        number.set(numbers.next().flatten());
        let kept = keep(item);
        if let (true, Some((a, b)), Some(attrs)) = (kept, number.get(), item_attrs_mut(item)) {
            attrs.push(syn::parse_quote!(#[impl_number(#a, #b)]));
        }
        kept
    });
    private.append(&mut nested);
    for item in items {
        if let Item::Mod(m) = item
            && plain_attrs(&m.attrs)
            && let Some((_, items)) = &mut m.content
        {
            strip_items(items, &format!("{place} mod {}", m.ident), names, private);
        }
    }
}

/// rustc numbers the impls of a module, and the names of their functions in the
/// object files contain that number. Those written out come first, then those
/// that macros make. So a private one can rename the functions of a public one.
/// Derived functions are `#[inline]`, so their names do not matter.
fn impl_numbers(items: &[Item]) -> Vec<Option<(usize, usize)>> {
    let written = items.iter().filter(|i| matches!(i, Item::Impl(_))).count();
    let (mut before, mut made) = (0, 0);
    let number = |item: &Item| {
        let derives = item_attrs(item).iter().filter_map(|a| match &a.meta {
            Meta::List(l) if l.path.is_ident("derive") => Some(l.tokens.clone()),
            _ => None,
        });
        // One for each trait; a path like `a::B` counts for more, which is fine.
        let derives = derives.flatten();
        let derives = derives.filter(|t| matches!(t, TokenTree::Ident(_))).count();
        made += derives;
        if matches!(item, Item::Impl(_)) {
            before += 1;
            Some((before, 0))
        } else if matches!(item, Item::Macro(m) if m.ident.is_none()) {
            Some((written, made))
        } else {
            None
        }
    };
    items.iter().map(number).collect()
}

/// Traits with so many impls that one more or less cannot change what types
/// the compiler infers elsewhere.
const COMMON_TRAITS: &[&str] = &[
    "Clone",
    "Copy",
    "Debug",
    "Default",
    "Deref",
    "DerefMut",
    "Display",
    "Drop",
    "Eq",
    "Error",
    "Hash",
    "Iterator",
    "Ord",
    "PartialEq",
    "PartialOrd",
];

fn type_name(ty: &syn::Type) -> Option<String> {
    match ty {
        syn::Type::Path(p) if p.qself.is_none() => Some(p.path.get_ident().map_or_else(
            || {
                let only = p
                    .path
                    .segments
                    .first()
                    .filter(|_| p.path.segments.len() == 1);
                only.map(|s| s.ident.to_string())
            },
            |i| Some(i.to_string()),
        )?),
        _ => None,
    }
}

/// Removes comments, except where a macro could turn them into code.
struct Comments;

impl VisitMut for Comments {
    fn visit_item_mut(&mut self, i: &mut Item) {
        if data_attrs(item_attrs(i)) {
            visit_mut::visit_item_mut(self, i);
        }
    }

    fn visit_attributes_mut(&mut self, attrs: &mut Vec<Attribute>) {
        if data_attrs(attrs) {
            attrs.retain(|a| !is_comment(a));
        }
    }
}

fn is_comment(a: &Attribute) -> bool {
    matches!(&a.meta, Meta::NameValue(v) if v.path.is_ident("doc"))
}

/// Like `plain_attrs`, plus what is common on types and does nothing else.
fn data_attrs(attrs: &[Attribute]) -> bool {
    const DERIVES: &[&str] = &[
        "Clone",
        "Copy",
        "Debug",
        "Default",
        "Eq",
        "Hash",
        "Ord",
        "PartialEq",
        "PartialOrd",
    ];
    attrs.iter().all(|a| match &a.meta {
        Meta::List(l) if l.path.is_ident("derive") => {
            let known = |t: TokenTree| match t {
                TokenTree::Ident(i) => DERIVES.iter().any(|d| i == d),
                TokenTree::Punct(p) => p.as_char() == ',',
                _ => false,
            };
            l.tokens.clone().into_iter().all(known)
        }
        _ => a.path().is_ident("repr") || plain_attrs(std::slice::from_ref(a)),
    })
}

fn expr_leaks(e: &syn::Expr) -> bool {
    mentions(e.to_token_stream(), &["impl", "macro_rules", "derive"])
}

/// `pub(crate)` and the like cannot be reached from other crates.
fn is_public(v: &Visibility) -> bool {
    matches!(v, Visibility::Public(_))
}

fn strip_fn(attrs: &mut Vec<Attribute>, sig: &Signature, block: &mut Block) {
    let visible = !plain_attrs(attrs)
        || sig.constness.is_some()
        || sig.asyncness.is_some()
        || is_generic(&sig.generics)
        // On some targets rustc shares all functions with these float types.
        || mentions(sig.to_token_stream(), &["impl", "f16", "f128"])
        || leaks(block);
    if !visible {
        block.stmts.clear();
        attrs.retain(|a| !a.path().is_ident("doc"));
    }
}

/// Lifetimes do not exist at code generation, so they do not count.
fn is_generic(g: &Generics) -> bool {
    g.params
        .iter()
        .any(|p| !matches!(p, GenericParam::Lifetime(_)))
}

/// Attributes known not to rewrite the item or expose its body. Any other
/// could be a macro (or `#[inline]`).
fn plain_attrs(attrs: &[Attribute]) -> bool {
    const PLAIN: &[&str] = &[
        "allow",
        "cfg",
        "cold",
        "deny",
        "deprecated",
        "doc",
        "expect",
        "must_use",
        "no_mangle",
        "track_caller",
        "warn",
    ];
    attrs
        .iter()
        .all(|a| PLAIN.iter().any(|p| a.path().is_ident(p)))
}

fn mentions(tokens: TokenStream, words: &[&str]) -> bool {
    tokens.into_iter().any(|t| match t {
        TokenTree::Ident(i) => words.iter().any(|w| i == w),
        TokenTree::Group(g) => mentions(g.stream(), words),
        _ => false,
    })
}

/// Bodies can define things that apply outside them, such as trait impls.
fn leaks(block: &Block) -> bool {
    struct Finder(bool);
    impl<'a> Visit<'a> for Finder {
        fn visit_stmt(&mut self, s: &'a Stmt) {
            if let Stmt::Item(i) = s {
                self.0 |= !matches!(
                    i,
                    Item::Fn(_) | Item::Use(_) | Item::Const(_) | Item::Static(_)
                );
            }
            visit::visit_stmt(self, s);
        }
    }
    let mut f = Finder(false);
    f.visit_block(block);
    // Also look inside macro calls, which are only tokens here.
    f.0 || mentions(block.to_token_stream(), &["impl", "macro_rules", "derive"])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(src: &str) -> BTreeMap<String, Vec<u8>> {
        BTreeMap::from([("lib.rs".to_string(), src.as_bytes().to_vec())])
    }

    fn same(a: &str, b: &str) -> bool {
        let forth = visible_change(&file(a), &file(b)).is_none();
        assert_eq!(
            forth,
            visible_change(&file(b), &file(a)).is_none(),
            "{a} / {b}"
        );
        forth
    }

    /// Whether swapping `1 + 1` for `2 + 2` is invisible to other crates.
    fn hidden(src: &str) -> bool {
        assert!(src.contains("1 + 1"));
        same(src, &src.replace("1 + 1", "let _x = 3; 2 + 2"))
    }

    #[test]
    fn ordinary_bodies_are_hidden() {
        for src in [
            "pub fn f() -> u32 { 1 + 1 }",
            "/// Doc.\n#[must_use] pub fn f<'a>(x: &'a u32) -> u32 { 1 + 1 }",
            "impl S { pub fn f(&self) -> u32 { 1 + 1 } }",
            "impl<'a> Drop for S<'a> { fn drop(&mut self) { 1 + 1; } }",
            "mod m { fn f() -> u32 { fn g() {} println!(); 1 + 1 } }",
        ] {
            assert!(hidden(src), "{src}");
        }
    }

    #[test]
    fn private_functions_and_tests_can_come_and_go() {
        let base = "pub struct S; pub fn f() -> u32 { 1 }";
        for more in [
            "fn helper(x: u8) -> u8 { x }",
            "pub(crate) fn helper<T>(x: T) -> T { x }",
            "impl S { fn helper(&self) {} }",
            "#[cfg(test)] mod tests { impl Clone for S {} }",
            "#[test] fn t() {}",
        ] {
            assert!(same(base, &format!("{base} {more}")), "{more}");
        }
        for more in [
            "pub fn helper() {}",
            "impl S { pub fn helper(&self) {} }",
            "impl Drop for S { fn drop(&mut self) {} }",
            "#[weird] fn helper() {}",
            "#[cfg(not(test))] pub fn helper() {}",
            "use std::fmt;",
        ] {
            assert!(!same(base, &format!("{base} {more}")), "{more}");
        }
    }

    #[test]
    fn private_functions_count_when_visible_code_uses_them() {
        for user in [
            "pub fn g<T>() { helper(); }",
            "pub fn g<T>() { other(); } fn other<T>() { helper(); }",
            "#[derive(D)] pub struct Q { #[serde(default = \"helper\")] x: u8 }",
            "#[macro_export] macro_rules! m { () => { $crate::helper() } }",
            "paste! { [<hel per>]!() }",
        ] {
            let with = |sig: &str| format!("{user} pub(crate) fn helper() -> {sig} {{ 1 }}");
            assert!(!same(&with("u8"), &with("u16")), "{user}");
        }
        let with = |sig: &str| format!("pub fn g() {{ helper(); }} fn helper() -> {sig} {{ 1 }}");
        assert!(same(&with("u8"), &with("u16")));
    }

    #[test]
    fn bodies_that_other_crates_compile_or_depend_on_are_not() {
        for src in [
            "pub fn f<T>() -> u32 { 1 + 1 }",
            "pub fn f<const N: usize>() -> u32 { 1 + 1 }",
            "pub fn f(x: impl Clone) -> u32 { 1 + 1 }",
            "pub fn f() -> impl Copy { 1 + 1 }",
            "pub fn f(x: f16) -> u32 { 1 + 1 }",
            "pub fn f() -> Box<S<impl Copy>> { 1 + 1 }",
            "pub async fn f() -> u32 { 1 + 1 }",
            "pub const fn f() -> u32 { 1 + 1 }",
            "#[inline] pub fn f() -> u32 { 1 + 1 }",
            "#[cfg_attr(x, inline)] pub fn f() -> u32 { 1 + 1 }",
            "#[tokio::main] pub fn f() -> u32 { 1 + 1 }",
            "impl<T> S<T> { pub fn f(&self) -> u32 { 1 + 1 } }",
            "#[async_trait] impl S { pub fn f(&self) -> u32 { 1 + 1 } }",
            "#[weird] mod m { pub fn f() -> u32 { 1 + 1 } }",
            "trait T { fn f(&self) -> u32 { 1 + 1 } }",
            "pub fn f() -> u32 { impl Send for S {} 1 + 1 }",
            "pub fn f() -> u32 { if true { struct Q; } 1 + 1 }",
            "pub fn f() -> u32 { m!(impl Send for S {}); 1 + 1 }",
            "macro_rules! m { () => { 1 + 1 } }",
            "foo! { fn f() -> u32 { 1 + 1 } }",
        ] {
            // `let` is not valid everywhere, so compare plain replacements.
            assert!(!same(src, &src.replace("1 + 1", "2 + 2")), "{src}");
        }
        assert!(!same("pub const A: u32 = 1;", "pub const A: u32 = 2;"));
        assert!(!same("pub fn f(a: u8) {}", "pub fn f(a: u16) {}"));
    }

    #[test]
    fn private_types_values_and_imports_can_change() {
        for (a, b) in [
            ("struct Q(u8);", "struct Q(u16);"),
            ("", "#[derive(Clone, Debug)] pub(crate) enum E { A }"),
            ("const N: u8 = 1;", "const N: u8 = 2;"),
            ("static N: u8 = 1;", ""),
            (
                "impl S { pub fn f(&self) {} } struct Q;",
                "impl S { pub fn f(&self) {} } struct Q; impl Q { fn g(&self) {} }",
            ),
            (
                "#[derive(Clone)] pub struct R;",
                "#[derive(Clone)] struct Q; #[derive(Clone)] pub struct R;",
            ),
            ("type Al = u8;", "type Al = u16;"),
            (
                "use a::{Tr, B}; fn w(_: B) {}",
                "use a::{B, C, Tr}; fn w(_: B, _: C) {}",
            ),
            (
                "struct Q;",
                "struct Q; impl Q { pub fn f(&self) {} } impl Clone for Q {}",
            ),
            (
                "/// a\n pub struct R { /// b\n x: u8 }",
                "/// c\n pub struct R { x: u8 }",
            ),
            ("", "use std::fmt; fn w(_: fmt::Error) {}"),
            (
                "use a::{B, C}; fn w(_: B, _: C) {}",
                "use a::B; fn w(_: B) {}",
            ),
        ] {
            let base = "pub struct S; pub fn f<T>() -> u32 { 1 }";
            assert!(
                same(&format!("{base} {a}"), &format!("{base} {b}")),
                "{a} / {b}"
            );
        }
        for (a, b) in [
            // Something visible depends on it.
            (
                "struct Q(u8); pub struct R(Q);",
                "struct Q(u16); pub struct R(Q);",
            ),
            (
                "const N: u8 = 1; pub fn g<T>() { N; }",
                "const N: u8 = 2; pub fn g<T>() { N; }",
            ),
            (
                "type A = u8; type B = A; pub struct R(B);",
                "type A = u16; type B = A; pub struct R(B);",
            ),
            ("use a::B; pub fn g(_: B) {}", "use c::B; pub fn g(_: B) {}"),
            // It can act without being mentioned.
            ("", "use std::fmt::Write;"),
            ("", "use std::fmt::Write as _;"),
            ("", "use std::fmt::*; fn w(_: Error) {}"),
            ("", "pub use std::fmt; fn w(_: fmt::Error) {}"),
            ("", "#[derive(Serialize)] struct Q;"),
            ("", "const _: () = { impl Clone for S {} };"),
            ("", "const N: () = { impl Clone for S {} };"),
            ("struct Q;", "struct Q; impl Odd for Q {}"),
            // The names of public functions contain the number of their impl.
            (
                "struct Q; impl S { pub fn f(&self) {} }",
                "struct Q; impl Q { fn g(&self) {} } impl S { pub fn f(&self) {} }",
            ),
            (
                "struct Q; make_impls!();",
                "struct Q; impl Q { fn g(&self) {} } make_impls!();",
            ),
            ("pub struct Q;", "pub struct Q; impl Clone for Q {}"),
            (
                "struct Q; pub struct R(Q);",
                "struct Q; pub struct R(Q); impl Clone for Q {}",
            ),
            (
                "#[derive(Parser)] pub struct Q { /// a\n x: u8 }",
                "#[derive(Parser)] pub struct Q { /// b\n x: u8 }",
            ),
        ] {
            assert!(!same(a, b), "{a} / {b}");
        }
    }

    #[test]
    fn other_files_count() {
        let crate_with = |helper: &str, user: &str, user_file: &str| {
            BTreeMap::from([
                ("src/a.rs".to_string(), helper.as_bytes().to_vec()),
                (user_file.to_string(), user.as_bytes().to_vec()),
            ])
        };
        let same = |a: &str, b: &str, user: &str, file: &str| {
            visible_change(&crate_with(a, user, file), &crate_with(b, user, file)).is_none()
        };
        let user = "pub fn g<T>() { help(); }";
        let (a, b) = (
            "pub(crate) fn help() -> u8 {}",
            "pub(crate) fn help() -> i8 {}",
        );
        assert!(!same(a, b, user, "src/b.rs"));
        assert!(same(a, b, "pub fn g() { help(); }", "src/b.rs"));
        // Names reach modules inside their own, but no others.
        let (a, b) = (
            "use x::help; fn w() { help }",
            "use y::help; fn w() { help }",
        );
        assert!(same(a, b, user, "src/b.rs"));
        assert!(!same(a, b, user, "src/a/b.rs"));
        assert!(!same(a, b, &format!("include!(\"q\"); {user}"), "src/b.rs"));
        assert!(!same(
            &a.replace("use", "pub(crate) use"),
            &b.replace("use", "pub(crate) use"),
            user,
            "src/b.rs"
        ));
    }

    #[test]
    fn names_what_changed() {
        let what = |a: &str, b: &str| visible_change(&file(a), &file(b)).unwrap();
        assert_eq!(
            what("pub fn f() {}", "pub fn f(_: u8) {}"),
            "fn f in lib.rs"
        );
        assert_eq!(what("pub struct S;", ""), "struct S in lib.rs");
    }

    #[test]
    fn only_names_of_macros_count_as_glue() {
        assert!(same(
            "// paste\n fn f() -> u8 {}",
            "// paste\n fn f() -> u16 {}"
        ));
    }
}
