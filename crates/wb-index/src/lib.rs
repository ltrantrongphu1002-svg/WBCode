//! Rust AST indexing and bounded symbol lookup for WB Code.
//!
//! This crate parses source text only. It does not load models, execute code,
//! resolve dependencies, or access the filesystem.

#![forbid(unsafe_code)]

use std::fmt::Write as FmtWrite;

use proc_macro2::Span;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};

/// Deterministic index of Rust declarations found in a bounded project scan.
#[derive(Debug, Clone, Default)]
pub struct RustIndex {
    files_indexed: usize,
    parse_failures: usize,
    symbols: Vec<RustSymbol>,
}

/// A declaration and its source location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RustSymbol {
    pub file: String,
    pub kind: String,
    pub name: String,
    pub qualified_name: String,
    pub visibility: String,
    pub start_line: usize,
    pub end_line: usize,
}

impl RustIndex {
    /// Parse one Rust source file and append its declarations to the index.
    ///
    /// Parse failures are counted and skipped so a partially generated or
    /// unsupported file cannot prevent the rest of the project from indexing.
    pub fn index_file(&mut self, path: impl Into<String>, source: &str) {
        let path = path.into();
        match syn::parse_file(source) {
            Ok(file) => {
                let mut collector = SymbolCollector {
                    file: &path,
                    scopes: Vec::new(),
                    symbols: Vec::new(),
                };
                collector.visit_file(&file);
                self.symbols.extend(collector.symbols);
                self.files_indexed += 1;
            }
            Err(_) => self.parse_failures += 1,
        }

        self.symbols.sort_by(|left, right| {
            left.file
                .cmp(&right.file)
                .then_with(|| left.start_line.cmp(&right.start_line))
                .then_with(|| left.qualified_name.cmp(&right.qualified_name))
        });
    }

    /// Number of files parsed successfully.
    pub fn files_indexed(&self) -> usize {
        self.files_indexed
    }

    /// Number of Rust files skipped due to syntax errors.
    pub fn parse_failures(&self) -> usize {
        self.parse_failures
    }

    /// All declarations in deterministic file/line/name order.
    pub fn symbols(&self) -> &[RustSymbol] {
        &self.symbols
    }

    /// Case-insensitive substring lookup over names, paths, and declaration kinds.
    pub fn search(&self, query: &str, limit: usize) -> Vec<&RustSymbol> {
        let query = query.trim().to_lowercase();
        if query.is_empty() || limit == 0 {
            return Vec::new();
        }

        self.symbols
            .iter()
            .filter(|symbol| {
                symbol.name.to_lowercase().contains(&query)
                    || symbol.qualified_name.to_lowercase().contains(&query)
                    || symbol.file.to_lowercase().contains(&query)
                    || symbol.kind.to_lowercase().contains(&query)
            })
            .take(limit)
            .collect()
    }

    /// Compact navigation hints suitable for a model prompt.
    pub fn format_compact(&self, max_symbols: usize) -> String {
        if self.symbols.is_empty() {
            return String::new();
        }

        let mut output = format!(
            "Rust AST index: {} files parsed, {} symbols, {} parse failures\n",
            self.files_indexed,
            self.symbols.len(),
            self.parse_failures
        );
        let shown = self.symbols.len().min(max_symbols);
        for symbol in self.symbols.iter().take(shown) {
            let _ = writeln!(
                output,
                "- {}:{}-{} [{}; {}] {}",
                symbol.file,
                symbol.start_line,
                symbol.end_line,
                symbol.kind,
                symbol.visibility,
                symbol.qualified_name
            );
        }
        if shown < self.symbols.len() {
            let _ = writeln!(
                output,
                "- ... {} additional symbols omitted by the index context limit",
                self.symbols.len() - shown
            );
        }
        output
    }
}

struct SymbolCollector<'a> {
    file: &'a str,
    scopes: Vec<String>,
    symbols: Vec<RustSymbol>,
}

impl SymbolCollector<'_> {
    fn record(&mut self, name: &str, kind: &str, visibility: &str, span: Span) {
        let qualified_name = if self.scopes.is_empty() {
            name.to_owned()
        } else {
            format!("{}::{name}", self.scopes.join("::"))
        };
        let start = span.start().line.max(1);
        let end = span.end().line.max(start);
        self.symbols.push(RustSymbol {
            file: self.file.to_owned(),
            kind: kind.to_owned(),
            name: name.to_owned(),
            qualified_name,
            visibility: visibility.to_owned(),
            start_line: start,
            end_line: end,
        });
    }
}

fn visibility(value: &syn::Visibility) -> &'static str {
    match value {
        syn::Visibility::Public(_) => "public",
        syn::Visibility::Restricted(_) => "restricted",
        syn::Visibility::Inherited => "private",
    }
}

fn type_name(value: &syn::Type) -> String {
    match value {
        syn::Type::Path(path) => path
            .path
            .segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect::<Vec<_>>()
            .join("::"),
        syn::Type::Reference(reference) => type_name(&reference.elem),
        syn::Type::Ptr(pointer) => type_name(&pointer.elem),
        _ => "impl".to_owned(),
    }
}

impl<'ast> Visit<'ast> for SymbolCollector<'_> {
    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        self.record(
            &node.sig.ident.to_string(),
            "function",
            visibility(&node.vis),
            node.span(),
        );
        visit::visit_item_fn(self, node);
    }

    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        self.record(
            &node.ident.to_string(),
            "module",
            visibility(&node.vis),
            node.span(),
        );
        if let Some((_, items)) = &node.content {
            self.scopes.push(node.ident.to_string());
            for item in items {
                self.visit_item(item);
            }
            self.scopes.pop();
        }
    }

    fn visit_item_struct(&mut self, node: &'ast syn::ItemStruct) {
        self.record(
            &node.ident.to_string(),
            "struct",
            visibility(&node.vis),
            node.span(),
        );
        visit::visit_item_struct(self, node);
    }

    fn visit_item_enum(&mut self, node: &'ast syn::ItemEnum) {
        self.record(
            &node.ident.to_string(),
            "enum",
            visibility(&node.vis),
            node.span(),
        );
        visit::visit_item_enum(self, node);
    }

    fn visit_item_union(&mut self, node: &'ast syn::ItemUnion) {
        self.record(
            &node.ident.to_string(),
            "union",
            visibility(&node.vis),
            node.span(),
        );
        visit::visit_item_union(self, node);
    }

    fn visit_item_trait(&mut self, node: &'ast syn::ItemTrait) {
        let name = node.ident.to_string();
        self.record(&name, "trait", visibility(&node.vis), node.span());
        self.scopes.push(name);
        visit::visit_item_trait(self, node);
        self.scopes.pop();
    }

    fn visit_item_impl(&mut self, node: &'ast syn::ItemImpl) {
        self.scopes.push(type_name(&node.self_ty));
        visit::visit_item_impl(self, node);
        self.scopes.pop();
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        self.record(
            &node.sig.ident.to_string(),
            "method",
            visibility(&node.vis),
            node.span(),
        );
        visit::visit_impl_item_fn(self, node);
    }

    fn visit_impl_item_const(&mut self, node: &'ast syn::ImplItemConst) {
        self.record(
            &node.ident.to_string(),
            "associated const",
            visibility(&node.vis),
            node.span(),
        );
        visit::visit_impl_item_const(self, node);
    }

    fn visit_impl_item_type(&mut self, node: &'ast syn::ImplItemType) {
        self.record(
            &node.ident.to_string(),
            "associated type",
            visibility(&node.vis),
            node.span(),
        );
        visit::visit_impl_item_type(self, node);
    }

    fn visit_trait_item_fn(&mut self, node: &'ast syn::TraitItemFn) {
        self.record(
            &node.sig.ident.to_string(),
            "trait method",
            "trait",
            node.span(),
        );
        visit::visit_trait_item_fn(self, node);
    }

    fn visit_trait_item_const(&mut self, node: &'ast syn::TraitItemConst) {
        self.record(&node.ident.to_string(), "trait const", "trait", node.span());
        visit::visit_trait_item_const(self, node);
    }

    fn visit_trait_item_type(&mut self, node: &'ast syn::TraitItemType) {
        self.record(&node.ident.to_string(), "trait type", "trait", node.span());
        visit::visit_trait_item_type(self, node);
    }

    fn visit_item_type(&mut self, node: &'ast syn::ItemType) {
        self.record(
            &node.ident.to_string(),
            "type",
            visibility(&node.vis),
            node.span(),
        );
        visit::visit_item_type(self, node);
    }

    fn visit_item_const(&mut self, node: &'ast syn::ItemConst) {
        self.record(
            &node.ident.to_string(),
            "const",
            visibility(&node.vis),
            node.span(),
        );
        visit::visit_item_const(self, node);
    }

    fn visit_item_static(&mut self, node: &'ast syn::ItemStatic) {
        self.record(
            &node.ident.to_string(),
            "static",
            visibility(&node.vis),
            node.span(),
        );
        visit::visit_item_static(self, node);
    }

    fn visit_item_macro(&mut self, node: &'ast syn::ItemMacro) {
        if let Some(ident) = &node.ident {
            self.record(&ident.to_string(), "macro", "module", node.span());
        }
        visit::visit_item_macro(self, node);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexes_nested_modules_types_traits_and_impl_methods_with_spans() {
        let source = r#"
pub mod api {
    pub struct User;

    impl User {
        pub fn id(&self) -> u64 {
            7
        }
    }

    pub trait Store {
        fn get(&self);
    }
}
"#;
        let mut index = RustIndex::default();
        index.index_file("src/lib.rs", source);

        assert_eq!(index.files_indexed(), 1);
        assert_eq!(index.parse_failures(), 0);
        assert!(index.symbols().iter().any(|symbol| {
            symbol.qualified_name == "api::User::id"
                && symbol.kind == "method"
                && symbol.start_line == 6
                && symbol.end_line >= symbol.start_line
        }));
        assert!(index.symbols().iter().any(|symbol| {
            symbol.qualified_name == "api::Store::get" && symbol.kind == "trait method"
        }));
        assert!(
            index
                .symbols()
                .iter()
                .any(|symbol| { symbol.qualified_name == "api::User" && symbol.kind == "struct" })
        );
    }

    #[test]
    fn search_is_case_insensitive_and_bounded() {
        let mut index = RustIndex::default();
        index.index_file("src/user.rs", "pub struct User;\npub fn load_user() {}\n");

        let matches = index.search("USER", 1);
        assert_eq!(matches.len(), 1);
        assert!(matches[0].qualified_name.to_lowercase().contains("user"));
        assert!(index.search("", 10).is_empty());
    }

    #[test]
    fn malformed_files_are_counted_without_blocking_other_sources() {
        let mut index = RustIndex::default();
        index.index_file("src/broken.rs", "pub fn broken(");
        index.index_file("src/good.rs", "pub fn ready() {}\n");

        assert_eq!(index.files_indexed(), 1);
        assert_eq!(index.parse_failures(), 1);
        assert!(index.symbols().iter().any(|symbol| symbol.name == "ready"));
        assert!(index.format_compact(1).contains("parse failures"));
    }

    #[test]
    fn compact_context_reports_omitted_symbols() {
        let mut index = RustIndex::default();
        index.index_file("src/lib.rs", "pub fn first() {}\npub fn second() {}\n");

        let prompt_context = index.format_compact(1);
        assert!(prompt_context.contains("first"));
        assert!(prompt_context.contains("additional symbols omitted"));
        assert!(!prompt_context.contains("second"));
    }
}
