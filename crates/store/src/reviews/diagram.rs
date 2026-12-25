//! Diagram validation and secret-scanning helpers for review notes.

use std::collections::HashSet;

use krakozhia_protocol::review::{
    ReviewDiagram, ReviewDiagramEdge, ReviewDiagramGroup, ReviewDiagramNode,
};

use crate::{StoreError, normalize_code_references, scan_labeled_secrets};

const MAX_DIAGRAM_GROUPS: usize = 16;
const MAX_DIAGRAM_NODES: usize = 64;
const MAX_DIAGRAM_EDGES: usize = 128;

pub(crate) fn normalize_review_diagram(raw: &ReviewDiagram) -> Result<ReviewDiagram, StoreError> {
    if raw.nodes.is_empty() {
        return Err(StoreError::InvalidArgument(
            "diagram requires at least one node".to_string(),
        ));
    }
    if raw.groups.len() > MAX_DIAGRAM_GROUPS {
        return Err(StoreError::InvalidArgument(format!(
            "diagram allows at most {MAX_DIAGRAM_GROUPS} groups"
        )));
    }
    if raw.nodes.len() > MAX_DIAGRAM_NODES {
        return Err(StoreError::InvalidArgument(format!(
            "diagram allows at most {MAX_DIAGRAM_NODES} nodes"
        )));
    }
    if raw.edges.len() > MAX_DIAGRAM_EDGES {
        return Err(StoreError::InvalidArgument(format!(
            "diagram allows at most {MAX_DIAGRAM_EDGES} edges"
        )));
    }

    let title = clean_diagram_text("diagram.title", &raw.title, false)?;
    let subtitle = clean_diagram_text("diagram.subtitle", &raw.subtitle, false)?;
    let direction = validate_diagram_enum("diagram.direction", &raw.direction, &["lr", "tb"])?;

    let mut group_ids = HashSet::with_capacity(raw.groups.len());
    let mut groups = Vec::with_capacity(raw.groups.len());
    for (idx, group) in raw.groups.iter().enumerate() {
        let id = clean_diagram_text(&format!("diagram.groups[{idx}].id"), &group.id, true)?;
        if !group_ids.insert(id.clone()) {
            return Err(StoreError::InvalidArgument(format!(
                "duplicate diagram group id \"{id}\""
            )));
        }
        let g_title =
            clean_diagram_text(&format!("diagram.groups[{idx}].title"), &group.title, true)?;
        let tone = validate_diagram_enum(
            &format!("diagram.groups[{idx}].tone"),
            &group.tone,
            &["neutral", "blue", "green", "amber", "red", "purple"],
        )?;
        groups.push(ReviewDiagramGroup {
            id,
            title: g_title,
            tone,
        });
    }

    let mut node_ids = HashSet::with_capacity(raw.nodes.len());
    let mut nodes = Vec::with_capacity(raw.nodes.len());
    for (idx, node) in raw.nodes.iter().enumerate() {
        let id = clean_diagram_text(&format!("diagram.nodes[{idx}].id"), &node.id, true)?;
        if !node_ids.insert(id.clone()) {
            return Err(StoreError::InvalidArgument(format!(
                "duplicate diagram node id \"{id}\""
            )));
        }
        let group = clean_diagram_text(&format!("diagram.nodes[{idx}].group"), &node.group, false)?;
        if !group.is_empty() && !group_ids.contains(&group) {
            return Err(StoreError::InvalidArgument(format!(
                "diagram node \"{id}\" references unknown group \"{group}\""
            )));
        }
        let label = clean_diagram_text(&format!("diagram.nodes[{idx}].label"), &node.label, true)?;
        let detail =
            clean_diagram_text(&format!("diagram.nodes[{idx}].detail"), &node.detail, false)?;
        let role = validate_diagram_enum(
            &format!("diagram.nodes[{idx}].role"),
            &node.role,
            &[
                "default", "entry", "guard", "io", "warn", "error", "shutdown",
            ],
        )?;
        let references = normalize_code_references(&node.references)?;
        nodes.push(ReviewDiagramNode {
            id,
            group,
            label,
            detail,
            role,
            references,
        });
    }

    let mut edges = Vec::with_capacity(raw.edges.len());
    for (idx, edge) in raw.edges.iter().enumerate() {
        let from = clean_diagram_text(&format!("diagram.edges[{idx}].from"), &edge.from, true)?;
        let to = clean_diagram_text(&format!("diagram.edges[{idx}].to"), &edge.to, true)?;
        if !node_ids.contains(&from) {
            return Err(StoreError::InvalidArgument(format!(
                "diagram edge references unknown source node \"{from}\""
            )));
        }
        if !node_ids.contains(&to) {
            return Err(StoreError::InvalidArgument(format!(
                "diagram edge references unknown target node \"{to}\""
            )));
        }
        let label = clean_diagram_text(&format!("diagram.edges[{idx}].label"), &edge.label, false)?;
        let style = validate_diagram_enum(
            &format!("diagram.edges[{idx}].style"),
            &edge.style,
            &["solid", "dashed"],
        )?;
        edges.push(ReviewDiagramEdge {
            from,
            to,
            label,
            style,
        });
    }

    Ok(ReviewDiagram {
        title,
        subtitle,
        direction,
        groups,
        nodes,
        edges,
    })
}

fn clean_diagram_text(label: &str, raw: &str, required: bool) -> Result<String, StoreError> {
    if raw.contains('\0') {
        return Err(StoreError::InvalidArgument(format!(
            "binary NUL byte in {label}"
        )));
    }
    let clean = raw.trim();
    if required && clean.is_empty() {
        return Err(StoreError::InvalidArgument(format!("{label} is required")));
    }
    scan_labeled_secrets(label, clean)?;
    Ok(clean.to_string())
}

fn validate_diagram_enum(label: &str, raw: &str, allowed: &[&str]) -> Result<String, StoreError> {
    let clean = raw.trim().to_ascii_lowercase();
    if clean.is_empty() || allowed.contains(&clean.as_str()) {
        return Ok(clean);
    }
    Err(StoreError::InvalidArgument(format!(
        "invalid {label} \"{raw}\""
    )))
}
