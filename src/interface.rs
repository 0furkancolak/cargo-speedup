//! Hash of everything in a crate's source that other crates can depend on.
//!
//! Other crates see a function's signature. They see its *body* only when they
//! have to compile it themselves (generic, `#[inline]`, `const`) or when the
//! body decides a type (`async`, `-> impl Trait`). For every other function the
//! body is left out of the hash. So are test code, and private functions that
//! nothing visible mentions. When in doubt, things stay in.

use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens;
use std::collections::{BTreeMap, HashSet};
use syn::visit::{self, Visit};
use syn::{
    Attribute, Block, GenericParam, Generics, ImplItem, Item, Meta, Signature, Stmt, Visibility,
};

/// Takes all files of a crate by path.
pub fn hash(files: &BTreeMap<String, Vec<u8>>) -> String {
    let mut h = blake3::Hasher::new();
    let mut add = |s: &[u8]| {
        h.update(&(s.len() as u64).to_le_bytes());
        h.update(s);
    };
    let mut private = Vec::new();
    let mut visible = String::new();
    // Macros that glue names together could mention a function unseen.
    let mut unsure = false;
    for (path, bytes) in files {
        add(path.as_bytes());
        let text = std::str::from_utf8(bytes)
            .ok()
            .filter(|_| path.ends_with(".rs"));
        match text.and_then(|t| syn::parse_file(t).ok()) {
            Some(mut file) => {
                strip_items(&mut file.items, path, &mut private);
                let tokens = file.to_token_stream().to_string();
                add(tokens.as_bytes());
                visible.push_str(&tokens);
                visible.push(' ');
            }
            None => {
                add(bytes);
                visible.push_str(&String::from_utf8_lossy(bytes));
                visible.push(' ');
            }
        }
        unsure |= text.is_some_and(|t| t.contains("paste") || t.contains("concat_idents"));
    }
    // Private functions count once something visible mentions their name, also
    // inside a string, as in `#[serde(default = "name")]`. What they contain
    // is visible then, too.
    let mut words: HashSet<String> = split_words(&visible).collect();
    loop {
        let (seen, rest): (Vec<Private>, Vec<Private>) = private
            .into_iter()
            .partition(|p| unsure || words.contains(&p.name));
        private = rest;
        if seen.is_empty() {
            break;
        }
        for p in seen {
            add(p.place.as_bytes());
            add(p.tokens.as_bytes());
            words.extend(split_words(&p.tokens));
        }
    }
    h.finalize().to_string()
}

fn split_words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .map(Into::into)
}

struct Private {
    name: String,
    place: String,
    /// Without the body, if that is hidden.
    tokens: String,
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
        Item::Mod(i) => &i.attrs,
        Item::Static(i) => &i.attrs,
        Item::Struct(i) => &i.attrs,
        Item::Trait(i) => &i.attrs,
        Item::Type(i) => &i.attrs,
        Item::Use(i) => &i.attrs,
        _ => &[],
    }
}

/// `place` tells functions of the same name apart.
fn strip_items(items: &mut Vec<Item>, place: &str, private: &mut Vec<Private>) {
    items.retain_mut(|item| {
        if is_test(item_attrs(item)) {
            return false;
        }
        match item {
            Item::Fn(f) => {
                strip_fn(&mut f.attrs, &f.sig, &mut f.block);
                if is_public(&f.vis) || !plain_attrs(&f.attrs) {
                    return true;
                }
                private.push(Private {
                    name: f.sig.ident.to_string(),
                    place: place.into(),
                    tokens: f.to_token_stream().to_string(),
                });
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
                    private.push(Private {
                        name: f.sig.ident.to_string(),
                        place: place.clone(),
                        tokens: f.to_token_stream().to_string(),
                    });
                    false
                });
                // A new block of only private methods is no change.
                !(inherent && i.items.is_empty())
            }
            Item::Mod(m) if plain_attrs(&m.attrs) => {
                let place = format!("{place} mod {}", m.ident);
                if let Some((_, items)) = &mut m.content {
                    strip_items(items, &place, private);
                }
                true
            }
            // Default methods in traits are generic over `Self`.
            _ => true,
        }
    });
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

    fn hash(src: &str) -> String {
        super::hash(&BTreeMap::from([(
            "lib.rs".to_string(),
            src.as_bytes().to_vec(),
        )]))
    }

    /// Whether swapping `1 + 1` for `2 + 2` is invisible to other crates.
    fn hidden(src: &str) -> bool {
        assert!(src.contains("1 + 1"));
        hash(src) == hash(&src.replace("1 + 1", "let _x = 3; 2 + 2"))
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
            assert_eq!(hash(base), hash(&format!("{base} {more}")), "{more}");
        }
        for more in [
            "pub fn helper() {}",
            "impl S { pub fn helper(&self) {} }",
            "impl Drop for S { fn drop(&mut self) {} }",
            "#[weird] fn helper() {}",
            "#[cfg(not(test))] pub fn helper() {}",
            "use std::fmt;",
        ] {
            assert_ne!(hash(base), hash(&format!("{base} {more}")), "{more}");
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
            let with = |sig: &str| hash(&format!("{user} pub(crate) fn helper() -> {sig} {{ 1 }}"));
            assert_ne!(with("u8"), with("u16"), "{user}");
        }
        let with = |sig: &str| {
            hash(&format!(
                "pub fn g() {{ helper(); }} fn helper() -> {sig} {{ 1 }}"
            ))
        };
        assert_eq!(with("u8"), with("u16"));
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
            assert_ne!(hash(src), hash(&src.replace("1 + 1", "2 + 2")), "{src}");
        }
        assert_ne!(hash("pub const A: u32 = 1;"), hash("pub const A: u32 = 2;"));
        assert_ne!(hash("pub fn f(a: u8) {}"), hash("pub fn f(a: u16) {}"));
    }
}
