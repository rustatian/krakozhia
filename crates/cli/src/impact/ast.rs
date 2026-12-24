//! Tree-sitter AST extractors for imports, symbols, contracts, and UI literals.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use tree_sitter::{Node, Parser, Tree};

use super::tree::{ChangedLines, RepoMeta, normalize_rel_path};

const MAX_CONTAINER_LEVELS: usize = 3;
const MAX_CONTAINER_SPAN_LINES: usize = 200;
const MAX_LITERALS_PER_CONTAINER: usize = 64;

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

const IGNORED_ROUTE_PREFIXES: &[&str] = &[
    "/dev/", "/usr/", "/tmp/", "/etc/", "/var/", "/bin/", "/opt/", "/lib/", "/proc/", "/sys/",
];

const KNOWN_API_ROOTS: &[&str] = &[
    "/api/", "/v1/", "/v2/", "/mcp", "/healthz", "/metrics", "/reviews",
];

const SQL_STOPWORDS: &[&str] = &[
    "the", "a", "an", "this", "that", "it", "our", "your", "its", "each", "all", "any", "some",
    "new", "old", "null", "true", "false", "select", "where", "values", "set",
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

const IGNORED_ENV_VARS: &[&str] = &[
    "UTF_8",
    "HTTP_OK",
    "HTTP_GET",
    "HTTP_POST",
    "HTTP_PUT",
    "HTTP_DELETE",
    "NO_COLOR",
    "CONTENT_TYPE",
    "USER_AGENT",
];

const HTML_CONTRACT_TAGS: &[&str] = &[
    "nav", "ul", "ol", "menu", "form", "table", "section", "header", "footer", "select",
];

const SQL_CLAUSE_KEYWORDS: &[&str] = &[
    "CREATE", "ALTER", "DROP", "TABLE", "FROM", "INTO", "UPDATE", "JOIN",
];

/// Source language supported by tree-sitter parsers in `crates/cli`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceLang {
    Rust,
    Go,
    TypeScript,
    Tsx,
    JavaScript,
    Jsx,
    Python,
    Swift,
    Html,
    Sql,
}

/// Compatibility bucket for matching changed symbol declarations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SymbolLangGroup {
    Rust,
    Go,
    JsTs,
    Python,
    Swift,
    SqlAny,
}

impl SymbolLangGroup {
    /// Returns true when a symbol from `self` can match code inside `file_lang`.
    pub fn matches_lang(self, file_lang: Option<SourceLang>) -> bool {
        if self == Self::SqlAny {
            return true;
        }
        let Some(lang) = file_lang else {
            return false;
        };
        matches!(
            (self, lang),
            (Self::Rust, SourceLang::Rust)
                | (Self::Go, SourceLang::Go)
                | (
                    Self::JsTs,
                    SourceLang::TypeScript
                        | SourceLang::Tsx
                        | SourceLang::JavaScript
                        | SourceLang::Jsx,
                )
                | (Self::Python, SourceLang::Python)
                | (Self::Swift, SourceLang::Swift)
        )
    }
}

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

/// Changed declaration symbol extracted from AST nodes overlapping diff hunks.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SymbolToken {
    /// Identifier name or SQL object name.
    pub name: String,
    /// Language matching bucket.
    pub group: SymbolLangGroup,
}

/// Contract token extracted from changed lines (route, SQL table, CLI flag, or env var).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContractToken {
    /// Literal token text matched in untouched files.
    pub text: String,
    /// Category label used for matching boundaries and rendered reasons.
    pub kind: ContractKind,
}

/// Category of contract token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ContractKind {
    RoutePath,
    SqlTable,
    CliFlag,
    EnvVar,
}

impl ContractKind {
    /// Returns a concise human label for `IMPACT.md` reasons.
    pub fn label(self) -> &'static str {
        match self {
            Self::RoutePath => "route",
            Self::SqlTable => "sql table",
            Self::CliFlag => "flag",
            Self::EnvVar => "env",
        }
    }
}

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

/// Extracted imports belonging to one repository-relative file path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileImports {
    /// Repository-relative importer path.
    pub path: String,
    /// Raw import references extracted from `path`.
    pub refs: Vec<ImportRef>,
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

/// Resolved index mapping target file path -> importer entries.
#[derive(Debug, Clone, Default)]
pub struct ReverseImportIndex {
    importers_by_target: BTreeMap<String, Vec<ImporterEdge>>,
}

/// One reverse import edge pointing to a file that imports the target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImporterEdge {
    /// Importer repository-relative path.
    pub path: String,
    /// 1-based line number of the import statement in `path`.
    pub line: usize,
    /// Original import specifier.
    pub spec: String,
}

impl ReverseImportIndex {
    /// Returns all direct importers of `target_path`.
    pub fn importers_of(&self, target_path: &str) -> &[ImporterEdge] {
        self.importers_by_target
            .get(target_path)
            .map_or(&[], Vec::as_slice)
    }
}

struct FileInventory<'a> {
    all_paths: HashSet<String>,
    go_files_by_dir: HashMap<String, Vec<String>>,
    swift_files_by_module: HashMap<String, Vec<String>>,
    repo_meta: &'a RepoMeta,
}

/// Detects the supported tree-sitter language from a file path extension.
pub fn detect_lang(path: &str) -> Option<SourceLang> {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".rs") {
        Some(SourceLang::Rust)
    } else if lower.ends_with(".go") {
        Some(SourceLang::Go)
    } else if lower.ends_with(".tsx") {
        Some(SourceLang::Tsx)
    } else if lower.ends_with(".ts") || lower.ends_with(".mts") || lower.ends_with(".cts") {
        Some(SourceLang::TypeScript)
    } else if lower.ends_with(".jsx") {
        Some(SourceLang::Jsx)
    } else if lower.ends_with(".js") || lower.ends_with(".mjs") || lower.ends_with(".cjs") {
        Some(SourceLang::JavaScript)
    } else if lower.ends_with(".py") || lower.ends_with(".pyi") {
        Some(SourceLang::Python)
    } else if lower.ends_with(".swift") {
        Some(SourceLang::Swift)
    } else if lower.ends_with(".html") || lower.ends_with(".htm") {
        Some(SourceLang::Html)
    } else if lower.ends_with(".sql") {
        Some(SourceLang::Sql)
    } else {
        None
    }
}

/// Returns true for UI template/component languages eligible for Extractor 4.
pub fn is_ui_lang(lang: SourceLang) -> bool {
    matches!(lang, SourceLang::Tsx | SourceLang::Jsx | SourceLang::Html)
}

/// Parses `source` with the tree-sitter grammar for `lang`.
pub fn parse_tree(lang: SourceLang, source: &str) -> Option<Tree> {
    let mut parser = Parser::new();
    let ts_lang = match lang {
        SourceLang::Rust => tree_sitter_rust::LANGUAGE.into(),
        SourceLang::Go => tree_sitter_go::LANGUAGE.into(),
        SourceLang::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        SourceLang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        SourceLang::JavaScript | SourceLang::Jsx => tree_sitter_javascript::LANGUAGE.into(),
        SourceLang::Python => tree_sitter_python::LANGUAGE.into(),
        SourceLang::Swift => tree_sitter_swift::LANGUAGE.into(),
        SourceLang::Html => tree_sitter_html::LANGUAGE.into(),
        SourceLang::Sql => tree_sitter_sequel::LANGUAGE.into(),
    };
    parser.set_language(&ts_lang).ok()?;
    parser.parse(source, None)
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
    let bytes = source.as_bytes();
    collect_imports_walk(lang, tree.root_node(), bytes, &mut out);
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

/// Builds a reverse import index across all changed and untouched files.
pub fn build_reverse_import_index(
    all_paths: &[String],
    importers: &[FileImports],
    repo_meta: &RepoMeta,
) -> ReverseImportIndex {
    let mut path_set = HashSet::with_capacity(all_paths.len());
    let mut go_files_by_dir: HashMap<String, Vec<String>> = HashMap::new();
    let mut swift_files_by_module: HashMap<String, Vec<String>> = HashMap::new();

    for path in all_paths {
        let clean = normalize_rel_path(path);
        if clean.ends_with(".go") {
            let dir = parent_dir(&clean).to_string();
            go_files_by_dir.entry(dir).or_default().push(clean.clone());
        }
        if clean.ends_with(".swift")
            && let Some(module) = swift_module_for_path(&clean)
        {
            swift_files_by_module
                .entry(module.to_string())
                .or_default()
                .push(clean.clone());
        }
        path_set.insert(clean);
    }

    let inventory = FileInventory {
        all_paths: path_set,
        go_files_by_dir,
        swift_files_by_module,
        repo_meta,
    };

    let mut importers_by_target: BTreeMap<String, Vec<ImporterEdge>> = BTreeMap::new();
    for file_imports in importers {
        let clean_importer = normalize_rel_path(&file_imports.path);
        let mut seen = HashSet::new();
        for import_ref in &file_imports.refs {
            let targets = resolve_import_targets(&clean_importer, import_ref, &inventory);
            for target in targets {
                if target == clean_importer || !seen.insert((target.clone(), import_ref.line)) {
                    continue;
                }
                importers_by_target
                    .entry(target)
                    .or_default()
                    .push(ImporterEdge {
                        path: clean_importer.clone(),
                        line: import_ref.line,
                        spec: import_ref.spec.clone(),
                    });
            }
        }
    }

    for edges in importers_by_target.values_mut() {
        edges.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.line.cmp(&b.line)));
    }
    ReverseImportIndex {
        importers_by_target,
    }
}

fn swift_module_for_path(clean_path: &str) -> Option<&str> {
    let parts: Vec<&str> = clean_path.split('/').collect();
    for window in parts.windows(2) {
        if matches!(window[0], "Sources" | "Tests") && !window[1].is_empty() {
            return Some(window[1]);
        }
    }
    (parts.len() >= 2).then_some(parts[0])
}

fn resolve_import_targets(
    importer_path: &str,
    import_ref: &ImportRef,
    inv: &FileInventory<'_>,
) -> Vec<String> {
    let mut targets = Vec::new();
    match import_ref.kind {
        ImportKind::GoPackage => {
            if let Some(go_module) = inv.repo_meta.go_module.as_deref()
                && let Some(rel) = import_ref.spec.strip_prefix(go_module)
            {
                let pkg_dir = rel.trim_start_matches('/').trim_end_matches('/');
                if let Some(files) = inv.go_files_by_dir.get(pkg_dir) {
                    for file in files {
                        targets.push(file.clone());
                    }
                }
            }
        }
        ImportKind::JsModule => {
            resolve_js_import(importer_path, &import_ref.spec, inv, &mut targets);
        }
        ImportKind::RustMod => {
            resolve_rust_mod(importer_path, &import_ref.spec, inv, &mut targets);
        }
        ImportKind::RustUse => {
            resolve_rust_use(importer_path, &import_ref.spec, inv, &mut targets);
        }
        ImportKind::RustExternCrate => {
            let norm = import_ref.spec.replace('-', "_");
            if let Some(crate_dir) = inv.repo_meta.rust_crates.get(&norm) {
                let lib_rs = join_rel_path(crate_dir, "src/lib.rs");
                if inv.all_paths.contains(&lib_rs) {
                    targets.push(lib_rs);
                }
            }
        }
        ImportKind::PythonAbsolute => {
            resolve_python_abs(&import_ref.spec, inv, &mut targets);
        }
        ImportKind::PythonRelative { up_levels } => {
            resolve_python_rel(
                importer_path,
                &import_ref.spec,
                up_levels,
                inv,
                &mut targets,
            );
        }
        ImportKind::SwiftModule => {
            if let Some(files) = inv.swift_files_by_module.get(&import_ref.spec) {
                for file in files {
                    targets.push(file.clone());
                }
            }
        }
    }
    targets
}

fn resolve_js_import(
    importer_path: &str,
    raw_spec: &str,
    inv: &FileInventory<'_>,
    out: &mut Vec<String>,
) {
    let spec = raw_spec.split(['?', '#']).next().unwrap_or(raw_spec);
    let candidate_bases = if spec.starts_with("./") || spec.starts_with("../") {
        let base_dir = parent_dir(importer_path);
        match normalize_joined_path(base_dir, spec) {
            Some(joined) => vec![joined],
            None => Vec::new(),
        }
    } else if let Some(rest) = spec.strip_prefix("@/").or_else(|| spec.strip_prefix("~/")) {
        vec![format!("src/{rest}"), rest.to_string()]
    } else {
        return;
    };

    const EXTS: &[&str] = &[".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"];
    for base in candidate_bases {
        let base = base.trim_end_matches('/');
        if inv.all_paths.contains(base) {
            out.push(base.to_string());
            return;
        }
        // ESM TypeScript imports often write `./foo.js` for `./foo.ts` or `./foo.tsx`.
        for (js_ext, ts_exts) in [
            (".js", &[".ts", ".tsx"][..]),
            (".mjs", &[".mts"][..]),
            (".cjs", &[".cts"][..]),
            (".jsx", &[".tsx"][..]),
        ] {
            if let Some(stem) = base.strip_suffix(js_ext) {
                for ts_ext in ts_exts {
                    let candidate = format!("{stem}{ts_ext}");
                    if inv.all_paths.contains(&candidate) {
                        out.push(candidate);
                        return;
                    }
                }
            }
        }
        for ext in EXTS {
            let candidate = format!("{base}{ext}");
            if inv.all_paths.contains(&candidate) {
                out.push(candidate);
                return;
            }
        }
        for ext in EXTS {
            let candidate = format!("{base}/index{ext}");
            if inv.all_paths.contains(&candidate) {
                out.push(candidate);
                return;
            }
        }
    }
}

fn resolve_rust_mod(
    importer_path: &str,
    mod_name: &str,
    inv: &FileInventory<'_>,
    out: &mut Vec<String>,
) {
    let dir = parent_dir(importer_path);
    let file_name = importer_path
        .rsplit_once('/')
        .map_or(importer_path, |(_, name)| name);
    let search_dirs = if matches!(file_name, "mod.rs" | "lib.rs" | "main.rs") {
        vec![dir.to_string()]
    } else if let Some(stem) = file_name.strip_suffix(".rs") {
        vec![join_rel_path(dir, stem), dir.to_string()]
    } else {
        vec![dir.to_string()]
    };

    for search_dir in search_dirs {
        let direct = join_rel_path(&search_dir, &format!("{mod_name}.rs"));
        if inv.all_paths.contains(&direct) {
            out.push(direct);
            return;
        }
        let nested = join_rel_path(&search_dir, &format!("{mod_name}/mod.rs"));
        if inv.all_paths.contains(&nested) {
            out.push(nested);
            return;
        }
    }
}

fn resolve_rust_use(
    importer_path: &str,
    use_path: &str,
    inv: &FileInventory<'_>,
    out: &mut Vec<String>,
) {
    let segments: Vec<&str> = use_path.split("::").filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return;
    }
    if segments[0] == "crate" {
        if let Some(crate_dir) = find_owning_rust_crate_dir(importer_path, inv.repo_meta) {
            let src_dir = join_rel_path(crate_dir, "src");
            push_rust_segments_target(&src_dir, &segments[1..], inv, out);
        }
        return;
    }
    if segments[0] == "super" {
        let mut dir = parent_dir(importer_path).to_string();
        let file_name = importer_path
            .rsplit_once('/')
            .map_or(importer_path, |(_, name)| name);
        let mut idx = 0usize;
        if !matches!(file_name, "mod.rs" | "lib.rs" | "main.rs") && segments.len() > 1 {
            idx = 1;
        }
        while idx < segments.len() && segments[idx] == "super" {
            dir = parent_dir(&dir).to_string();
            idx += 1;
        }
        push_rust_segments_target(&dir, &segments[idx..], inv, out);
        return;
    }
    let first_norm = segments[0].replace('-', "_");
    if let Some(crate_dir) = inv.repo_meta.rust_crates.get(&first_norm) {
        let src_dir = join_rel_path(crate_dir, "src");
        let before = out.len();
        push_rust_segments_target(&src_dir, &segments[1..], inv, out);
        if out.len() == before {
            let lib_rs = join_rel_path(&src_dir, "lib.rs");
            if inv.all_paths.contains(&lib_rs) {
                out.push(lib_rs);
            }
        }
    }
}

fn find_owning_rust_crate_dir<'a>(path: &str, repo_meta: &'a RepoMeta) -> Option<&'a str> {
    let mut best: Option<&'a str> = None;
    for dir in repo_meta.rust_crates.values() {
        let matches = dir.is_empty()
            || path == dir.as_str()
            || path
                .strip_prefix(dir.as_str())
                .is_some_and(|rest| rest.starts_with('/'));
        if matches && best.is_none_or(|prev| dir.len() > prev.len()) {
            best = Some(dir.as_str());
        }
    }
    best
}

fn push_rust_segments_target(
    base_dir: &str,
    segments: &[&str],
    inv: &FileInventory<'_>,
    out: &mut Vec<String>,
) {
    for len in (1..=segments.len()).rev() {
        let rel = segments[..len].join("/");
        let rs_file = join_rel_path(base_dir, &format!("{rel}.rs"));
        if inv.all_paths.contains(&rs_file) {
            out.push(rs_file);
            return;
        }
        let mod_file = join_rel_path(base_dir, &format!("{rel}/mod.rs"));
        if inv.all_paths.contains(&mod_file) {
            out.push(mod_file);
            return;
        }
    }
}

fn resolve_python_abs(spec: &str, inv: &FileInventory<'_>, out: &mut Vec<String>) {
    let parts: Vec<&str> = spec.split('.').filter(|s| !s.is_empty()).collect();
    for len in (1..=parts.len()).rev() {
        let rel = parts[..len].join("/");
        for root in ["", "src"] {
            let py_file = join_rel_path(root, &format!("{rel}.py"));
            if inv.all_paths.contains(&py_file) {
                out.push(py_file);
                return;
            }
            let init_file = join_rel_path(root, &format!("{rel}/__init__.py"));
            if inv.all_paths.contains(&init_file) {
                out.push(init_file);
                return;
            }
        }
    }
}

fn resolve_python_rel(
    importer_path: &str,
    spec: &str,
    up_levels: usize,
    inv: &FileInventory<'_>,
    out: &mut Vec<String>,
) {
    let mut dir = parent_dir(importer_path).to_string();
    for _ in 1..up_levels {
        dir = parent_dir(&dir).to_string();
    }
    let rel = spec.replace('.', "/");
    let py_file = join_rel_path(&dir, &format!("{rel}.py"));
    if inv.all_paths.contains(&py_file) {
        out.push(py_file);
        return;
    }
    let init_file = join_rel_path(&dir, &format!("{rel}/__init__.py"));
    if inv.all_paths.contains(&init_file) {
        out.push(init_file);
    }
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
    let bytes = source.as_bytes();
    walk_changed_symbols(lang, tree.root_node(), bytes, lines, out);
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

fn is_valid_symbol_name(ident: &str) -> bool {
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

/// Extracts route/API paths, SQL table names, CLI flags, and env var names from changed lines.
pub fn extract_contract_tokens(
    lang: Option<SourceLang>,
    before_content: &str,
    after_content: &str,
    changed: &ChangedLines,
) -> Vec<ContractToken> {
    let mut out = BTreeSet::new();
    collect_contract_tokens_side(lang, before_content, &changed.before, &mut out);
    collect_contract_tokens_side(lang, after_content, &changed.after, &mut out);
    out.into_iter().collect()
}

fn collect_contract_tokens_side(
    lang: Option<SourceLang>,
    source: &str,
    lines: &BTreeSet<usize>,
    out: &mut BTreeSet<ContractToken>,
) {
    if source.is_empty() || lines.is_empty() {
        return;
    }
    if lang == Some(SourceLang::Sql)
        && let Some(tree) = parse_tree(SourceLang::Sql, source)
    {
        let mut syms = BTreeSet::new();
        walk_changed_symbols(
            SourceLang::Sql,
            tree.root_node(),
            source.as_bytes(),
            lines,
            &mut syms,
        );
        for sym in syms {
            out.insert(ContractToken {
                text: sym.name,
                kind: ContractKind::SqlTable,
            });
        }
    }

    for (idx, line) in source.lines().enumerate() {
        let line_no = idx + 1;
        if !lines.contains(&line_no) {
            continue;
        }
        extract_route_tokens(line, out);
        extract_sql_clause_tables(line, out);
        extract_cli_flags(line, out);
        extract_env_vars(line, out);
    }
}

fn extract_route_tokens(line: &str, out: &mut BTreeSet<ContractToken>) {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let quote = bytes[i];
        if !matches!(quote, b'"' | b'\'' | b'`') {
            i += 1;
            continue;
        }
        let start = i + 1;
        let mut j = start;
        while j < bytes.len() && bytes[j] != quote {
            if bytes[j] == b'\\' {
                j += 1;
            }
            j += 1;
        }
        if j < bytes.len()
            && let Some(raw) = line.get(start..j)
            && let Some(route) = normalize_route_literal(raw)
        {
            out.insert(ContractToken {
                text: route,
                kind: ContractKind::RoutePath,
            });
        }
        i = j + 1;
    }
}

fn normalize_route_literal(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('/') || trimmed.starts_with("//") || trimmed.len() < 4 {
        return None;
    }
    if trimmed.contains(char::is_whitespace) {
        return None;
    }
    if IGNORED_ROUTE_PREFIXES
        .iter()
        .any(|p| trimmed.starts_with(p))
    {
        return None;
    }
    let without_query = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    let mut static_segs = Vec::new();
    for seg in without_query.split('/').skip(1) {
        if seg.is_empty() || seg.starts_with('{') || seg.starts_with(':') || seg.starts_with("${") {
            break;
        }
        if !seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            break;
        }
        static_segs.push(seg);
    }
    if static_segs.is_empty() {
        return None;
    }
    let normalized = format!("/{}", static_segs.join("/"));
    let is_known_root = KNOWN_API_ROOTS
        .iter()
        .any(|root| normalized == root.trim_end_matches('/') || normalized.starts_with(root));
    if static_segs.len() >= 2 || is_known_root {
        Some(normalized)
    } else {
        None
    }
}

fn extract_sql_clause_tables(line: &str, out: &mut BTreeSet<ContractToken>) {
    let tokens: Vec<&str> = line
        .split(|c: char| {
            !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '"' | '`' | '[' | ']'))
        })
        .filter(|t| !t.is_empty())
        .collect();
    let mut i = 0usize;
    while i < tokens.len() {
        let upper = tokens[i].to_ascii_uppercase();
        if !SQL_CLAUSE_KEYWORDS.contains(&upper.as_str()) {
            i += 1;
            continue;
        }
        let is_ddl = matches!(upper.as_str(), "CREATE" | "ALTER" | "DROP");
        let table_idx = if is_ddl {
            let mut j = i + 1;
            if j < tokens.len() && tokens[j].eq_ignore_ascii_case("TABLE") {
                j += 1;
                if j + 2 < tokens.len()
                    && tokens[j].eq_ignore_ascii_case("IF")
                    && tokens[j + 1].eq_ignore_ascii_case("NOT")
                    && tokens[j + 2].eq_ignore_ascii_case("EXISTS")
                {
                    j += 3;
                } else if j + 1 < tokens.len()
                    && tokens[j].eq_ignore_ascii_case("IF")
                    && tokens[j + 1].eq_ignore_ascii_case("EXISTS")
                {
                    j += 2;
                }
                j
            } else {
                i += 1;
                continue;
            }
        } else if upper == "TABLE" {
            i += 1;
            continue;
        } else {
            i + 1
        };

        if let Some(raw) = tokens.get(table_idx) {
            let clean = raw
                .rsplit('.')
                .next()
                .unwrap_or(raw)
                .trim_matches(|c| matches!(c, '"' | '`' | '[' | ']'));
            let lower = clean.to_ascii_lowercase();
            let valid_table =
                is_valid_symbol_name(clean) && (is_ddl || !SQL_STOPWORDS.contains(&lower.as_str()));
            if valid_table {
                out.insert(ContractToken {
                    text: clean.to_string(),
                    kind: ContractKind::SqlTable,
                });
            }
        }
        i += 1;
    }
}

fn extract_cli_flags(line: &str, out: &mut BTreeSet<ContractToken>) {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i + 4 < bytes.len() {
        if bytes[i] == b'-' && bytes[i + 1] == b'-' && bytes[i + 2].is_ascii_lowercase() {
            let prev_ok = i == 0
                || !(bytes[i - 1].is_ascii_alphanumeric() || matches!(bytes[i - 1], b'-' | b'_'));
            if prev_ok {
                let mut j = i + 2;
                while j < bytes.len()
                    && (bytes[j].is_ascii_lowercase()
                        || bytes[j].is_ascii_digit()
                        || bytes[j] == b'-')
                {
                    j += 1;
                }
                if j - (i + 2) >= 3 && !line[i..j].ends_with('-') {
                    out.insert(ContractToken {
                        text: line[i..j].to_string(),
                        kind: ContractKind::CliFlag,
                    });
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }
}

fn extract_env_vars(line: &str, out: &mut BTreeSet<ContractToken>) {
    for token in line.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
        if token.len() < 6 || !token.contains('_') || IGNORED_ENV_VARS.contains(&token) {
            continue;
        }
        let bytes = token.as_bytes();
        if !bytes[0].is_ascii_uppercase() {
            continue;
        }
        if bytes
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
            && bytes.iter().filter(|b| b.is_ascii_uppercase()).count() >= 4
        {
            out.insert(ContractToken {
                text: token.to_string(),
                kind: ContractKind::EnvVar,
            });
        }
    }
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
    let mut seen: HashSet<(String, ContainerGroupId)> = HashSet::new();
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

struct DirectUiLeaf<'a> {
    node: Node<'a>,
    group: ContainerGroupId,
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

    let mut direct_texts: HashSet<String> = HashSet::new();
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

struct ExtractedLeaf {
    text: String,
    is_direct_or_attr: bool,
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
    let mut best: Option<Node<'a>> = None;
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
            "tag_name" => {
                tag_name = child.utf8_text(src).unwrap_or("");
            }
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
        SourceLang::Html => {
            let text = leaf.utf8_text(src).ok()?;
            text.trim()
                .trim_matches(|c| matches!(c, '"' | '\''))
                .to_string()
        }
        _ => return None,
    };

    let clean = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if !is_valid_ui_literal(&clean) {
        return None;
    }
    Some(ExtractedLeaf {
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
                let name_node = node.named_child(0)?;
                return name_node.utf8_text(src).ok();
            }
            SourceLang::Html if kind == "attribute" => {
                return html_attribute_name(node, src);
            }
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
    if trimmed.chars().count() < 3 || trimmed.len() > 120 {
        return false;
    }
    if !trimmed.chars().any(char::is_alphabetic) {
        return false;
    }
    if trimmed.starts_with("http://")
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
    if IGNORED_UI_LITERALS.contains(&lower.as_str()) {
        return false;
    }
    if looks_like_css_class_list(trimmed) {
        return false;
    }
    true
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

fn unquote_node_text(node: Node<'_>, src: &[u8]) -> Option<String> {
    let raw = node.utf8_text(src).ok()?.trim();
    if raw.len() >= 2
        && ((raw.starts_with('"') && raw.ends_with('"'))
            || (raw.starts_with('\'') && raw.ends_with('\''))
            || (raw.starts_with('`') && raw.ends_with('`')))
    {
        let inner = &raw[1..raw.len() - 1];
        if inner.contains("${") {
            return None;
        }
        return Some(inner.to_string());
    }
    None
}

fn node_overlaps_lines(node: Node<'_>, lines: &BTreeSet<usize>) -> bool {
    let start = node.start_position().row + 1;
    let end = node.end_position().row + 1;
    lines.range(start..=end).next().is_some()
}

fn parent_dir(clean_path: &str) -> &str {
    clean_path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn join_rel_path(dir: &str, child: &str) -> String {
    if dir.is_empty() {
        child.trim_start_matches('/').to_string()
    } else if child.is_empty() {
        dir.to_string()
    } else {
        format!(
            "{}/{}",
            dir.trim_end_matches('/'),
            child.trim_start_matches('/')
        )
    }
}

fn normalize_joined_path(base_dir: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = if base_dir.is_empty() {
        Vec::new()
    } else {
        base_dir.split('/').collect()
    };
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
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

    #[test]
    fn extract_contract_tokens_finds_routes_sql_flags_and_env_vars() {
        let src = "\
const endpoint = '/api/v1/orders/{id}';
const sql = 'ALTER TABLE billing_invoices ADD COLUMN total INT';
const flag = '--dry-run-mode';
const envKey = 'BILLING_WEBHOOK_URL';
";
        let mut changed = ChangedLines::default();
        changed.after.extend(1..=4);
        let tokens = extract_contract_tokens(Some(SourceLang::TypeScript), "", src, &changed);
        assert!(tokens.contains(&ContractToken {
            text: "/api/v1/orders".to_string(),
            kind: ContractKind::RoutePath
        }));
        assert!(tokens.contains(&ContractToken {
            text: "billing_invoices".to_string(),
            kind: ContractKind::SqlTable
        }));
        assert!(tokens.contains(&ContractToken {
            text: "--dry-run-mode".to_string(),
            kind: ContractKind::CliFlag
        }));
        assert!(tokens.contains(&ContractToken {
            text: "BILLING_WEBHOOK_URL".to_string(),
            kind: ContractKind::EnvVar
        }));
    }
}
