//! Changed declaration symbol extraction from tree-sitter AST nodes.

use std::collections::BTreeSet;

use tree_sitter::Node;

use crate::lang::{SourceLang, SymbolLangGroup, node_overlaps_lines, parse_tree};
use crate::tree::ChangedLines;

const IGNORED_SYMBOLS: &[&str] = &[
    "new",
    "get",
    "set",
    "run",
    "fmt",
    "err",
    "len",
    "main",
    "init",
    "test",
    "from",
    "into",
    "clone",
    "default",
    "parse",
    "build",
    "close",
    "start",
    "stop",
    "open",
    "read",
    "write",
    "next",
    "data",
    "name",
    "path",
    "type",
    "kind",
    "list",
    "save",
    "load",
    "send",
    "sync",
    "exec",
    "call",
    "render",
    "update",
    "handle",
    "status",
    "config",
    "result",
    "error",
    "value",
    "state",
    "index",
    "count",
    "check",
    "valid",
    "match",
    "query",
    "fetch",
    "constructor",
    "toString",
];

/// Changed declaration symbol extracted from AST nodes overlapping diff hunks.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SymbolToken {
    /// Identifier name or SQL object name.
    pub name: String,
    /// Language matching bucket.
    pub group: SymbolLangGroup,
}

/// Extracts declared symbol names from changed AST nodes on before and after sides.
pub fn extract_changed_symbols(
    lang: SourceLang,
    before_content: &str,
    after_content: &str,
    changed: &ChangedLines,
) -> Vec<SymbolToken> {
    if matches!(lang, SourceLang::Html | SourceLang::Sql) {
        return Vec::new();
    }
    let mut out = BTreeSet::new();
    extract_symbols_from_side(lang, before_content, &changed.before, &mut out);
    extract_symbols_from_side(lang, after_content, &changed.after, &mut out);
    out.into_iter().collect()
}

pub(crate) fn extract_sql_symbols_on_lines(
    source: &str,
    lines: &BTreeSet<usize>,
    out: &mut BTreeSet<SymbolToken>,
) {
    extract_symbols_from_side(SourceLang::Sql, source, lines, out);
}

pub(crate) fn is_valid_symbol_name(ident: &str) -> bool {
    if ident.chars().count() < 3 || IGNORED_SYMBOLS.contains(&ident) {
        return false;
    }
    let mut chars = ident.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|ch| ch.is_alphanumeric() || ch == '_')
}

fn extract_symbols_from_side(
    lang: SourceLang,
    source: &str,
    lines: &BTreeSet<usize>,
    out: &mut BTreeSet<SymbolToken>,
) {
    if source.is_empty() || lines.is_empty() {
        return;
    }
    let Some(tree) = parse_tree(lang, source) else {
        return;
    };
    walk_changed_symbols(lang, tree.root_node(), source.as_bytes(), lines, out);
}

fn walk_changed_symbols(
    lang: SourceLang,
    node: Node<'_>,
    src: &[u8],
    lines: &BTreeSet<usize>,
    out: &mut BTreeSet<SymbolToken>,
) {
    if !node_overlaps_lines(node, lines) {
        return;
    }
    let group = match lang {
        SourceLang::Rust => SymbolLangGroup::Rust,
        SourceLang::Go => SymbolLangGroup::Go,
        SourceLang::TypeScript | SourceLang::Tsx | SourceLang::JavaScript | SourceLang::Jsx => {
            SymbolLangGroup::JsTs
        }
        SourceLang::Python => SymbolLangGroup::Python,
        SourceLang::Swift => SymbolLangGroup::Swift,
        SourceLang::Sql => SymbolLangGroup::SqlAny,
        SourceLang::Html => return,
    };

    match lang {
        SourceLang::Rust => match node.kind() {
            "function_item" | "struct_item" | "enum_item" | "trait_item" | "type_item"
            | "const_item" | "static_item" | "macro_definition" => {
                push_field_ident(node, "name", src, group, out);
            }
            _ => {}
        },
        SourceLang::Go => match node.kind() {
            "function_declaration" | "method_declaration" | "type_spec" => {
                push_field_ident(node, "name", src, group, out);
            }
            "const_spec" | "var_spec" => {
                let mut cursor = node.walk();
                for name_node in node.children_by_field_name("name", &mut cursor) {
                    push_symbol_text(name_node, src, group, out);
                }
            }
            _ => {}
        },
        SourceLang::TypeScript | SourceLang::Tsx | SourceLang::JavaScript | SourceLang::Jsx => {
            match node.kind() {
                "function_declaration"
                | "class_declaration"
                | "abstract_class_declaration"
                | "interface_declaration"
                | "type_alias_declaration"
                | "enum_declaration"
                | "method_definition" => {
                    push_field_ident(node, "name", src, group, out);
                }
                "variable_declarator" if is_top_level_or_exported_js_var(node) => {
                    push_field_ident(node, "name", src, group, out);
                }
                _ => {}
            }
        }
        SourceLang::Python => match node.kind() {
            "function_definition" | "class_definition" => {
                push_field_ident(node, "name", src, group, out);
            }
            "assignment" if is_top_level_python_assignment(node) => {
                push_field_ident(node, "left", src, group, out);
            }
            _ => {}
        },
        SourceLang::Swift => match node.kind() {
            "function_declaration"
            | "class_declaration"
            | "protocol_declaration"
            | "typealias_declaration"
            | "property_declaration" => {
                push_field_ident(node, "name", src, group, out);
            }
            _ => {}
        },
        SourceLang::Sql => match node.kind() {
            "create_table" | "alter_table" | "drop_table" => {
                extract_sql_table_names(node, src, false, out);
            }
            "create_index" => {
                extract_sql_table_names(node, src, true, out);
            }
            _ => {}
        },
        SourceLang::Html => return,
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_changed_symbols(lang, child, src, lines, out);
    }
}

fn is_top_level_or_exported_js_var(node: Node<'_>) -> bool {
    let Some(decl) = node.parent() else {
        return false;
    };
    let Some(container) = decl.parent() else {
        return false;
    };
    matches!(container.kind(), "program" | "export_statement")
}

fn is_top_level_python_assignment(node: Node<'_>) -> bool {
    node.parent()
        .and_then(|parent| parent.parent())
        .is_some_and(|grand| grand.kind() == "module")
}

fn push_field_ident(
    node: Node<'_>,
    field: &str,
    src: &[u8],
    group: SymbolLangGroup,
    out: &mut BTreeSet<SymbolToken>,
) {
    if let Some(child) = node.child_by_field_name(field) {
        if child.kind() == "pattern" {
            let mut cursor = child.walk();
            if let Some(id) = child.named_children(&mut cursor).next() {
                push_symbol_text(id, src, group, out);
                return;
            }
        }
        push_symbol_text(child, src, group, out);
    }
}

fn push_symbol_text(
    node: Node<'_>,
    src: &[u8],
    group: SymbolLangGroup,
    out: &mut BTreeSet<SymbolToken>,
) {
    let Ok(raw) = node.utf8_text(src) else {
        return;
    };
    let ident = raw.trim().trim_matches(|c| matches!(c, '"' | '`' | '\''));
    if is_valid_symbol_name(ident) {
        out.insert(SymbolToken {
            name: ident.to_string(),
            group,
        });
    }
}

fn extract_sql_table_names(
    node: Node<'_>,
    src: &[u8],
    after_on: bool,
    out: &mut BTreeSet<SymbolToken>,
) {
    let mut saw_on = !after_on;
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "keyword_on" {
            saw_on = true;
            continue;
        }
        if saw_on
            && child.kind() == "object_reference"
            && let Some(name) = last_sql_identifier(child, src)
            && is_valid_symbol_name(&name)
        {
            out.insert(SymbolToken {
                name,
                group: SymbolLangGroup::SqlAny,
            });
            return;
        }
    }
}

fn last_sql_identifier(obj_ref: Node<'_>, src: &[u8]) -> Option<String> {
    let raw = obj_ref.utf8_text(src).ok()?;
    let last = raw.rsplit('.').next()?.trim();
    let clean = last.trim_matches(|c| matches!(c, '"' | '`' | '[' | ']'));
    (!clean.is_empty()).then(|| clean.to_string())
}
