//! Raw import edge extraction across Go, JS/TS, Rust, Python, and Swift.

use tree_sitter::Node;

use crate::lang::{SourceLang, parse_tree, unquote_node_text};

/// Import edge extracted from a source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportRef {
    /// 1-based line number of the import statement.
    pub line: usize,
    /// Raw import specifier or path.
    pub spec: String,
    /// Import syntax category used during resolution.
    pub kind: ImportKind,
}

/// Kind of import edge used by the path resolver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportKind {
    GoPackage,
    JsModule,
    RustMod,
    RustUse,
    RustExternCrate,
    PythonAbsolute,
    PythonRelative { up_levels: usize },
    SwiftModule,
}

/// Extracted imports belonging to one repository-relative file path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileImports {
    /// Repository-relative importer path.
    pub path: String,
    /// Raw import references extracted from `path`.
    pub refs: Vec<ImportRef>,
}

/// Extracts raw import references from a parsed source file.
pub fn extract_imports(lang: SourceLang, source: &str) -> Vec<ImportRef> {
    if matches!(lang, SourceLang::Html | SourceLang::Sql) {
        return Vec::new();
    }
    let Some(tree) = parse_tree(lang, source) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    collect_imports_walk(lang, tree.root_node(), source.as_bytes(), &mut out);
    out
}

fn collect_imports_walk(lang: SourceLang, node: Node<'_>, src: &[u8], out: &mut Vec<ImportRef>) {
    match lang {
        SourceLang::Go => {
            if node.kind() == "import_spec"
                && let Some(path_node) = node.child_by_field_name("path")
                && let Some(spec) = unquote_node_text(path_node, src)
            {
                out.push(ImportRef {
                    line: node.start_position().row + 1,
                    spec,
                    kind: ImportKind::GoPackage,
                });
                return;
            }
        }
        SourceLang::TypeScript | SourceLang::Tsx | SourceLang::JavaScript | SourceLang::Jsx => {
            match node.kind() {
                "import_statement" | "export_statement" => {
                    if let Some(source_node) = node.child_by_field_name("source")
                        && let Some(spec) = unquote_node_text(source_node, src)
                    {
                        out.push(ImportRef {
                            line: node.start_position().row + 1,
                            spec,
                            kind: ImportKind::JsModule,
                        });
                    }
                }
                "call_expression" => {
                    if let Some(func) = node.child_by_field_name("function")
                        && let Ok(func_text) = func.utf8_text(src)
                        && matches!(func_text, "require" | "import")
                        && let Some(args) = node.child_by_field_name("arguments")
                        && let Some(first_arg) = args.named_child(0)
                        && let Some(spec) = unquote_node_text(first_arg, src)
                    {
                        out.push(ImportRef {
                            line: node.start_position().row + 1,
                            spec,
                            kind: ImportKind::JsModule,
                        });
                    }
                }
                _ => {}
            }
        }
        SourceLang::Rust => match node.kind() {
            "use_declaration" => {
                if let Some(arg) = node.child_by_field_name("argument") {
                    let line = node.start_position().row + 1;
                    let mut paths = Vec::new();
                    flatten_rust_use(arg, src, "", &mut paths);
                    for spec in paths {
                        out.push(ImportRef {
                            line,
                            spec,
                            kind: ImportKind::RustUse,
                        });
                    }
                }
                return;
            }
            "mod_item" => {
                if node.child_by_field_name("body").is_none()
                    && let Some(name_node) = node.child_by_field_name("name")
                    && let Ok(name) = name_node.utf8_text(src)
                {
                    out.push(ImportRef {
                        line: node.start_position().row + 1,
                        spec: name.to_string(),
                        kind: ImportKind::RustMod,
                    });
                }
            }
            "extern_crate_declaration" => {
                if let Some(name_node) = node.child_by_field_name("name")
                    && let Ok(name) = name_node.utf8_text(src)
                {
                    out.push(ImportRef {
                        line: node.start_position().row + 1,
                        spec: name.to_string(),
                        kind: ImportKind::RustExternCrate,
                    });
                }
                return;
            }
            _ => {}
        },
        SourceLang::Python => match node.kind() {
            "import_statement" => {
                let line = node.start_position().row + 1;
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    let target = if child.kind() == "aliased_import" {
                        child.child_by_field_name("name")
                    } else {
                        Some(child)
                    };
                    if let Some(name_node) = target
                        && let Ok(spec) = name_node.utf8_text(src)
                    {
                        out.push(ImportRef {
                            line,
                            spec: spec.to_string(),
                            kind: ImportKind::PythonAbsolute,
                        });
                    }
                }
                return;
            }
            "import_from_statement" => {
                let line = node.start_position().row + 1;
                if let Some(module_node) = node.child_by_field_name("module_name") {
                    if module_node.kind() == "relative_import" {
                        let raw = module_node.utf8_text(src).unwrap_or("");
                        let up_levels = raw.bytes().take_while(|b| *b == b'.').count();
                        let rest = raw[up_levels..].trim();
                        if rest.is_empty() {
                            emit_python_from_names(node, src, line, up_levels, out);
                        } else {
                            out.push(ImportRef {
                                line,
                                spec: rest.to_string(),
                                kind: ImportKind::PythonRelative { up_levels },
                            });
                            emit_python_from_submodules(node, src, line, rest, up_levels, out);
                        }
                    } else if let Ok(spec) = module_node.utf8_text(src) {
                        out.push(ImportRef {
                            line,
                            spec: spec.to_string(),
                            kind: ImportKind::PythonAbsolute,
                        });
                        emit_python_from_submodules(node, src, line, spec, 0, out);
                    }
                }
                return;
            }
            _ => {}
        },
        SourceLang::Swift => {
            if node.kind() == "import_declaration" {
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.kind() == "identifier"
                        && let Ok(raw) = child.utf8_text(src)
                    {
                        let module = raw.split('.').next().unwrap_or(raw).trim();
                        if !module.is_empty() {
                            out.push(ImportRef {
                                line: node.start_position().row + 1,
                                spec: module.to_string(),
                                kind: ImportKind::SwiftModule,
                            });
                            break;
                        }
                    }
                }
                return;
            }
        }
        SourceLang::Html | SourceLang::Sql => return,
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_imports_walk(lang, child, src, out);
    }
}

fn emit_python_from_names(
    node: Node<'_>,
    src: &[u8],
    line: usize,
    up_levels: usize,
    out: &mut Vec<ImportRef>,
) {
    let mut cursor = node.walk();
    for child in node.children_by_field_name("name", &mut cursor) {
        let target = if child.kind() == "aliased_import" {
            child.child_by_field_name("name")
        } else {
            Some(child)
        };
        if let Some(name_node) = target
            && let Ok(name) = name_node.utf8_text(src)
            && name != "*"
        {
            out.push(ImportRef {
                line,
                spec: name.to_string(),
                kind: ImportKind::PythonRelative { up_levels },
            });
        }
    }
}

fn emit_python_from_submodules(
    node: Node<'_>,
    src: &[u8],
    line: usize,
    base: &str,
    up_levels: usize,
    out: &mut Vec<ImportRef>,
) {
    let mut cursor = node.walk();
    for child in node.children_by_field_name("name", &mut cursor) {
        let target = if child.kind() == "aliased_import" {
            child.child_by_field_name("name")
        } else {
            Some(child)
        };
        if let Some(name_node) = target
            && let Ok(name) = name_node.utf8_text(src)
            && name != "*"
        {
            let spec = format!("{base}.{name}");
            let kind = if up_levels > 0 {
                ImportKind::PythonRelative { up_levels }
            } else {
                ImportKind::PythonAbsolute
            };
            out.push(ImportRef { line, spec, kind });
        }
    }
}

fn flatten_rust_use(node: Node<'_>, src: &[u8], prefix: &str, out: &mut Vec<String>) {
    match node.kind() {
        "scoped_use_list" => {
            let next_prefix = match node.child_by_field_name("path") {
                Some(path_node) => {
                    let seg = path_node.utf8_text(src).unwrap_or("").trim();
                    join_rust_path(prefix, seg)
                }
                None => prefix.to_string(),
            };
            if let Some(list) = node.child_by_field_name("list") {
                let mut cursor = list.walk();
                for child in list.named_children(&mut cursor) {
                    flatten_rust_use(child, src, &next_prefix, out);
                }
            }
        }
        "use_list" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                flatten_rust_use(child, src, prefix, out);
            }
        }
        "use_as_clause" => {
            if let Some(path_node) = node.child_by_field_name("path") {
                flatten_rust_use(path_node, src, prefix, out);
            }
        }
        "use_wildcard" => {
            if let Some(path_node) = node.named_child(0) {
                flatten_rust_use(path_node, src, prefix, out);
            } else if !prefix.is_empty() {
                out.push(prefix.to_string());
            }
        }
        "scoped_identifier" | "identifier" | "crate" | "super" | "self" => {
            let raw = node.utf8_text(src).unwrap_or("").trim();
            if raw == "self" {
                if !prefix.is_empty() {
                    out.push(prefix.to_string());
                }
            } else if !raw.is_empty() {
                out.push(join_rust_path(prefix, raw));
            }
        }
        _ => {}
    }
}

fn join_rust_path(prefix: &str, seg: &str) -> String {
    if prefix.is_empty() {
        seg.to_string()
    } else if seg.is_empty() {
        prefix.to_string()
    } else {
        format!("{prefix}::{seg}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_imports_parses_all_code_languages() {
        let go_src = "package app\nimport (\n\t\"fmt\"\n\t\"github.com/acme/app/pkg/billing\"\n)\n";
        let go_refs = extract_imports(SourceLang::Go, go_src);
        assert!(
            go_refs
                .iter()
                .any(|r| r.spec == "github.com/acme/app/pkg/billing" && r.line == 4)
        );

        let ts_src = "import { App } from './App.js';\nexport * from './utils';\nconst x = require('../shared');\n";
        let ts_refs = extract_imports(SourceLang::TypeScript, ts_src);
        let ts_specs: Vec<&str> = ts_refs.iter().map(|r| r.spec.as_str()).collect();
        assert_eq!(ts_specs, vec!["./App.js", "./utils", "../shared"]);

        let rs_src = "mod helper;\nuse crate::api::{foo, bar::baz};\nuse super::util;\nextern crate serde;\n";
        let rs_refs = extract_imports(SourceLang::Rust, rs_src);
        let rs_specs: Vec<&str> = rs_refs.iter().map(|r| r.spec.as_str()).collect();
        assert_eq!(
            rs_specs,
            vec![
                "helper",
                "crate::api::foo",
                "crate::api::bar::baz",
                "super::util",
                "serde"
            ]
        );

        let py_src = "import pkg.mod_a as a\nfrom .sub import helper\n";
        let py_refs = extract_imports(SourceLang::Python, py_src);
        assert!(py_refs.iter().any(|r| r.spec == "pkg.mod_a"));
        assert!(
            py_refs
                .iter()
                .any(|r| r.spec == "sub" && r.kind == ImportKind::PythonRelative { up_levels: 1 })
        );

        let swift_src = "import Foundation\nimport AppCore.Models\n";
        let swift_refs = extract_imports(SourceLang::Swift, swift_src);
        assert!(swift_refs.iter().any(|r| r.spec == "AppCore"));
    }
}
