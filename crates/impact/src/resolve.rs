//! Reverse import index resolution across Go, JS/TS, Rust, Python, and Swift.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::imports::{FileImports, ImportKind, ImportRef};
use crate::lang::{join_rel_path, normalize_joined_path, parent_dir};
use crate::tree::{RepoMeta, normalize_rel_path};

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
