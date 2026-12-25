//! UI and contract literal extraction from `.tsx`, `.jsx`, and `.html` files.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use tree_sitter::Node;

use crate::lang::{SourceLang, is_ui_lang, node_overlaps_lines, parse_tree, unquote_node_text};
use crate::tree::ChangedLines;

const MAX_CONTAINER_LEVELS: usize = 3;
const MAX_CONTAINER_SPAN_LINES: usize = 200;
const MAX_LITERALS_PER_CONTAINER: usize = 64;

const IGNORED_UI_ATTRS: &[&str] = &[
    "className",
    "class",
    "style",
    "key",
    "xmlns",
    "viewBox",
    "d",
    "fill",
    "stroke",
    "src",
    "srcSet",
    "type",
    "rel",
    "target",
    "width",
    "height",
    "strokeWidth",
    "strokeLinecap",
    "strokeLinejoin",
    "integrity",
    "crossorigin",
];
const IGNORED_OBJECT_KEYS: &[&str] = &["className", "class", "style", "icon", "color"];
const CONTRACT_UI_ATTRS: &[&str] = &[
    "aria-label",
    "data-testid",
    "data-test-id",
    "data-cy",
    "role",
    "title",
    "placeholder",
    "alt",
];
const IGNORED_UI_LITERALS: &[&str] = &[
    "true",
    "false",
    "null",
    "undefined",
    "none",
    "auto",
    "flex",
    "grid",
    "block",
    "hidden",
    "button",
    "submit",
    "text",
    "div",
    "span",
    "label",
    "value",
    "error",
    "loading",
    "default",
    "primary",
    "secondary",
    "small",
    "medium",
    "large",
    "left",
    "right",
    "center",
    "start",
    "end",
];
const TAILWIND_PREFIXES: &[&str] = &[
    "hover:",
    "focus:",
    "active:",
    "disabled:",
    "sm:",
    "md:",
    "lg:",
    "xl:",
    "2xl:",
    "dark:",
    "group-hover:",
];
const HTML_CONTRACT_TAGS: &[&str] = &[
    "nav", "ul", "ol", "menu", "form", "table", "section", "header", "footer", "select",
];

/// Identifier grouping sibling UI literals from the same enclosing AST container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContainerGroupId {
    /// Side marker (`0` = after, `1` = before).
    pub side: u8,
    /// Byte offset where the enclosing container starts.
    pub start_byte: usize,
    /// Byte offset where the enclosing container ends.
    pub end_byte: usize,
}

/// UI contract literal extracted from changed `.tsx`, `.jsx`, or `.html` files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiLiteral {
    /// Normalized literal text.
    pub text: String,
    /// Enclosing AST container shared by sibling literals.
    pub group: ContainerGroupId,
    /// True when taken directly from a changed line or a contract attribute (`aria-label`, etc.).
    pub is_direct_or_attr: bool,
}

struct DirectUiLeaf<'a> {
    node: Node<'a>,
    group: ContainerGroupId,
}

struct ExtractedLeaf {
    text: String,
    is_direct_or_attr: bool,
}

/// Extracts UI and contract literals from changed `.tsx`, `.jsx`, or `.html` files.
pub fn extract_ui_literals(
    lang: SourceLang,
    before_content: &str,
    after_content: &str,
    changed: &ChangedLines,
) -> Vec<UiLiteral> {
    if !is_ui_lang(lang) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    collect_ui_literals_side(lang, after_content, &changed.after, 0, &mut seen, &mut out);
    collect_ui_literals_side(
        lang,
        before_content,
        &changed.before,
        1,
        &mut seen,
        &mut out,
    );
    out
}

fn collect_ui_literals_side(
    lang: SourceLang,
    source: &str,
    lines: &BTreeSet<usize>,
    side: u8,
    seen: &mut HashSet<(String, ContainerGroupId)>,
    out: &mut Vec<UiLiteral>,
) {
    if source.is_empty() || lines.is_empty() {
        return;
    }
    let Some(tree) = parse_tree(lang, source) else {
        return;
    };
    let bytes = source.as_bytes();
    let mut containers: BTreeMap<ContainerGroupId, Node<'_>> = BTreeMap::new();
    let mut direct_nodes = Vec::new();

    collect_overlapping_ui_leaves(
        lang,
        tree.root_node(),
        bytes,
        lines,
        side,
        &mut containers,
        &mut direct_nodes,
    );

    let mut direct_texts = HashSet::new();
    for leaf in direct_nodes {
        if let Some(lit) = extract_ui_leaf_literal(lang, leaf.node, bytes, true) {
            direct_texts.insert(lit.text.clone());
            if seen.insert((lit.text.clone(), leaf.group)) {
                out.push(UiLiteral {
                    text: lit.text,
                    group: leaf.group,
                    is_direct_or_attr: true,
                });
            }
        }
    }

    for (group_id, container) in containers {
        let mut group_count = out.iter().filter(|l| l.group == group_id).count();
        let mut leaves = Vec::new();
        collect_container_ui_leaves(lang, container, &mut leaves);
        for leaf in leaves {
            if group_count >= MAX_LITERALS_PER_CONTAINER {
                break;
            }
            let Some(lit) = extract_ui_leaf_literal(lang, leaf, bytes, false) else {
                continue;
            };
            let priority = lit.is_direct_or_attr || direct_texts.contains(&lit.text);
            if seen.insert((lit.text.clone(), group_id)) {
                out.push(UiLiteral {
                    text: lit.text,
                    group: group_id,
                    is_direct_or_attr: priority,
                });
                group_count += 1;
            }
        }
    }
}

fn collect_overlapping_ui_leaves<'a>(
    lang: SourceLang,
    node: Node<'a>,
    src: &[u8],
    lines: &BTreeSet<usize>,
    side: u8,
    containers: &mut BTreeMap<ContainerGroupId, Node<'a>>,
    direct_nodes: &mut Vec<DirectUiLeaf<'a>>,
) {
    if !node_overlaps_lines(node, lines) || is_import_source_node(node) {
        return;
    }
    if is_ui_literal_leaf(lang, node) {
        let start_line = node.start_position().row + 1;
        let end_line = node.end_position().row + 1;
        if (start_line..=end_line).any(|l| lines.contains(&l))
            && !is_ignored_ui_leaf(lang, node, src)
        {
            let group = match find_enclosing_container(lang, node, src) {
                Some(container) => {
                    let id = ContainerGroupId {
                        side,
                        start_byte: container.start_byte(),
                        end_byte: container.end_byte(),
                    };
                    containers.entry(id).or_insert(container);
                    id
                }
                None => ContainerGroupId {
                    side,
                    start_byte: node.start_byte(),
                    end_byte: node.end_byte(),
                },
            };
            direct_nodes.push(DirectUiLeaf { node, group });
        }
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_overlapping_ui_leaves(lang, child, src, lines, side, containers, direct_nodes);
    }
}

fn is_ignored_ui_leaf(lang: SourceLang, leaf: Node<'_>, src: &[u8]) -> bool {
    if let Some(attr_name) = enclosing_ui_attribute_name(lang, leaf, src)
        && IGNORED_UI_ATTRS
            .iter()
            .any(|ignored| ignored.eq_ignore_ascii_case(attr_name))
    {
        return true;
    }
    is_ignored_object_value(leaf, src) || is_require_arg(leaf, src)
}

fn collect_container_ui_leaves<'a>(lang: SourceLang, node: Node<'a>, out: &mut Vec<Node<'a>>) {
    if is_import_source_node(node) {
        return;
    }
    if is_ui_literal_leaf(lang, node) {
        out.push(node);
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_container_ui_leaves(lang, child, out);
    }
}

fn is_ui_literal_leaf(lang: SourceLang, node: Node<'_>) -> bool {
    match lang {
        SourceLang::Tsx | SourceLang::Jsx => {
            matches!(node.kind(), "string" | "template_string" | "jsx_text")
        }
        SourceLang::Html => matches!(
            node.kind(),
            "quoted_attribute_value" | "attribute_value" | "text"
        ),
        _ => false,
    }
}

fn is_import_source_node(node: Node<'_>) -> bool {
    let mut cur = Some(node);
    for _ in 0..3 {
        let Some(n) = cur else {
            break;
        };
        if matches!(n.kind(), "import_statement" | "export_statement")
            && n.child_by_field_name("source").is_some_and(|s| {
                s.start_byte() <= node.start_byte() && node.end_byte() <= s.end_byte()
            })
        {
            return true;
        }
        cur = n.parent();
    }
    false
}

fn find_enclosing_container<'a>(lang: SourceLang, leaf: Node<'a>, src: &[u8]) -> Option<Node<'a>> {
    let mut best = None;
    let mut levels = 0usize;
    let mut cur = leaf.parent();
    while let Some(node) = cur {
        let kind = node.kind();
        if matches!(
            kind,
            "program"
                | "statement_block"
                | "function_declaration"
                | "arrow_function"
                | "method_definition"
                | "document"
        ) {
            break;
        }
        let span = node
            .end_position()
            .row
            .saturating_sub(node.start_position().row)
            + 1;
        if span > MAX_CONTAINER_SPAN_LINES {
            break;
        }
        let is_container = match lang {
            SourceLang::Tsx | SourceLang::Jsx => matches!(
                kind,
                "array"
                    | "object"
                    | "jsx_element"
                    | "jsx_self_closing_element"
                    | "jsx_opening_element"
                    | "enum_body"
                    | "type_alias_declaration"
            ),
            SourceLang::Html => kind == "element" && is_html_contract_element(node, src),
            _ => false,
        };
        if is_container {
            best = Some(node);
            levels += 1;
            if kind == "array" || levels >= MAX_CONTAINER_LEVELS {
                break;
            }
        }
        cur = node.parent();
    }
    best
}

fn is_html_contract_element(node: Node<'_>, src: &[u8]) -> bool {
    let mut cursor = node.walk();
    let Some(start_tag) = node
        .named_children(&mut cursor)
        .find(|c| c.kind() == "start_tag")
    else {
        return false;
    };
    let mut tag_cursor = start_tag.walk();
    let mut tag_name = "";
    let mut has_contract_attr = false;
    for child in start_tag.named_children(&mut tag_cursor) {
        match child.kind() {
            "tag_name" => tag_name = child.utf8_text(src).unwrap_or(""),
            "attribute" => {
                if let Some(name) = html_attribute_name(child, src)
                    && CONTRACT_UI_ATTRS.contains(&name)
                {
                    has_contract_attr = true;
                }
            }
            _ => {}
        }
    }
    HTML_CONTRACT_TAGS.contains(&tag_name.to_ascii_lowercase().as_str())
        || (tag_name.eq_ignore_ascii_case("div") && has_contract_attr)
}

fn extract_ui_leaf_literal(
    lang: SourceLang,
    leaf: Node<'_>,
    src: &[u8],
    is_direct: bool,
) -> Option<ExtractedLeaf> {
    let mut is_attr_contract = false;
    if let Some(attr_name) = enclosing_ui_attribute_name(lang, leaf, src) {
        if IGNORED_UI_ATTRS
            .iter()
            .any(|ignored| ignored.eq_ignore_ascii_case(attr_name))
        {
            return None;
        }
        if CONTRACT_UI_ATTRS
            .iter()
            .any(|contract| contract.eq_ignore_ascii_case(attr_name))
        {
            is_attr_contract = true;
        }
    }
    if is_ignored_object_value(leaf, src) || is_require_arg(leaf, src) {
        return None;
    }

    let raw = match lang {
        SourceLang::Tsx | SourceLang::Jsx => {
            if leaf.kind() == "jsx_text" {
                leaf.utf8_text(src).ok()?.to_string()
            } else {
                unquote_node_text(leaf, src)?
            }
        }
        SourceLang::Html => leaf
            .utf8_text(src)
            .ok()?
            .trim()
            .trim_matches(|c| matches!(c, '"' | '\''))
            .to_string(),
        _ => return None,
    };

    let clean = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    is_valid_ui_literal(&clean).then_some(ExtractedLeaf {
        text: clean,
        is_direct_or_attr: is_direct || is_attr_contract,
    })
}

fn enclosing_ui_attribute_name<'a>(
    lang: SourceLang,
    leaf: Node<'a>,
    src: &'a [u8],
) -> Option<&'a str> {
    let mut cur = leaf.parent();
    while let Some(node) = cur {
        let kind = node.kind();
        if matches!(
            kind,
            "jsx_element"
                | "jsx_self_closing_element"
                | "jsx_opening_element"
                | "element"
                | "statement_block"
                | "program"
                | "document"
        ) {
            return None;
        }
        match lang {
            SourceLang::Tsx | SourceLang::Jsx if kind == "jsx_attribute" => {
                return node.named_child(0)?.utf8_text(src).ok();
            }
            SourceLang::Html if kind == "attribute" => return html_attribute_name(node, src),
            _ => cur = node.parent(),
        }
    }
    None
}

fn html_attribute_name<'a>(attr_node: Node<'a>, src: &'a [u8]) -> Option<&'a str> {
    let mut cursor = attr_node.walk();
    attr_node
        .named_children(&mut cursor)
        .find(|c| c.kind() == "attribute_name")
        .and_then(|n| n.utf8_text(src).ok())
}

fn is_ignored_object_value(leaf: Node<'_>, src: &[u8]) -> bool {
    let Some(parent) = leaf.parent() else {
        return false;
    };
    if parent.kind() != "pair" {
        return false;
    }
    let Some(key_node) = parent.child_by_field_name("key") else {
        return false;
    };
    if key_node.id() == leaf.id() {
        return true;
    }
    let Ok(key_text) = key_node.utf8_text(src) else {
        return false;
    };
    let clean = key_text.trim_matches(|c| matches!(c, '"' | '\''));
    IGNORED_OBJECT_KEYS.contains(&clean)
}

fn is_require_arg(leaf: Node<'_>, src: &[u8]) -> bool {
    let Some(args) = leaf.parent() else {
        return false;
    };
    if args.kind() != "arguments" {
        return false;
    }
    let Some(call) = args.parent() else {
        return false;
    };
    call.kind() == "call_expression"
        && call
            .child_by_field_name("function")
            .and_then(|f| f.utf8_text(src).ok())
            .is_some_and(|name| matches!(name, "require" | "import"))
}

fn is_valid_ui_literal(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.chars().count() < 3
        || trimmed.len() > 120
        || !trimmed.chars().any(char::is_alphabetic)
        || trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.starts_with("${")
        || trimmed.contains('\n')
    {
        return false;
    }
    if trimmed.starts_with('#') && trimmed[1..].bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    !IGNORED_UI_LITERALS.contains(&lower.as_str()) && !looks_like_css_class_list(trimmed)
}

fn looks_like_css_class_list(text: &str) -> bool {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    if tokens.len() < 2 || !text.is_ascii() {
        return false;
    }
    let css_like = tokens
        .iter()
        .filter(|tok| {
            TAILWIND_PREFIXES.iter().any(|p| tok.starts_with(p))
                || (tok.contains('-')
                    && tok.bytes().all(|b| {
                        b.is_ascii_lowercase()
                            || b.is_ascii_digit()
                            || matches!(b, b'-' | b'/' | b'[' | b']')
                    }))
        })
        .count();
    css_like * 2 >= tokens.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_ui_literals_captures_siblings_and_filters_css_noise() {
        let src = "\
import { Menu } from './menu';
const navigation = ['Дневник', 'Тетрадь', 'Словарь', 'Олимпиады', 'Полено', 'Настройки'];
export function App() {
  return <nav className=\"flex items-center gap-2\" aria-label=\"Меню\">{navigation.length}</nav>;
}
";
        let mut changed = ChangedLines::default();
        changed.after.insert(2);
        changed.after.insert(4);
        let lits = extract_ui_literals(SourceLang::Tsx, "", src, &changed);
        let texts: HashSet<&str> = lits.iter().map(|l| l.text.as_str()).collect();
        for expected in [
            "Дневник",
            "Тетрадь",
            "Словарь",
            "Олимпиады",
            "Полено",
            "Настройки",
            "Меню",
        ] {
            assert!(texts.contains(expected), "missing {expected} in {texts:?}");
        }
        assert!(!texts.contains("flex items-center gap-2"));
        assert!(!texts.contains("./menu"));
        let poleno_group = lits.iter().find(|l| l.text == "Полено").unwrap().group;
        let dnevnik_group = lits.iter().find(|l| l.text == "Дневник").unwrap().group;
        assert_eq!(poleno_group, dnevnik_group);
    }
}
