use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, Padding, Paragraph, Wrap};

use crate::state::{
    AppState, DetailState, FindingsPane, can_send_confirmed_findings, is_actionable_finding,
    is_audit_findings_cleared, is_finding_visible_by_default,
};
use krakozhia_client::finding_effective_node_key;
use krakozhia_protocol::audit::ReviewAuditStatus;
use krakozhia_protocol::finding::{
    ReviewFinding, ReviewFindingCategory, ReviewFindingHumanDecision, ReviewFindingLikelihood,
    ReviewFindingTriageStatus,
};

use super::highlight::{CodeCardSpec, render_code_card};
use super::layout::{
    FindingsLayout, FindingsPillAction, FindingsPillHit, ListRegion, ScrollRegion, clipped_row_rect,
};
use super::markdown::{markdown_plain_excerpt, render_markdown_with_lang};
use super::theme::{
    BG_PANEL, FG_ACCENT, FG_PURPLE, FG_SUCCESS, FG_TEXT, FG_WARNING, badge_span, border_style,
    focused_border_style, muted_style, render_scrolled_lines, render_vertical_scrollbar,
    sanitize_terminal_text, scroll_title_suffix, selected_style, severity_badge, truncate_chars,
    truncate_display_width, wrap_styled_lines,
};
use super::{FindingRenderKeyRef, RenderCache};

/// Counts actionable primary unfixed findings relevant to `S:Send Confirmed`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConfirmedSendCounts {
    pub confirmed: usize,
    pub pending: usize,
}

/// Computes confirmed and pending counts across active actionable findings of the loaded audit.
pub fn confirmed_send_counts(detail_state: &DetailState) -> ConfirmedSendCounts {
    let mut counts = ConfirmedSendCounts::default();
    let Some(audit) = detail_state
        .detail
        .as_ref()
        .and_then(|d| d.latest_audit.as_ref())
    else {
        return counts;
    };
    if is_audit_findings_cleared(audit.audit.status) {
        return counts;
    }
    for finding in &audit.findings {
        if !is_actionable_finding(finding) {
            continue;
        }
        match finding.triage_status {
            ReviewFindingTriageStatus::Confirmed => counts.confirmed += 1,
            ReviewFindingTriageStatus::Pending => counts.pending += 1,
            ReviewFindingTriageStatus::Dismissed => {}
        }
    }
    counts
}

/// Renders the `2:Findings` view with summary strip, list, detail, and queue bar.
pub fn render_findings(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    layout: &mut FindingsLayout,
    cache: &mut RenderCache,
) {
    if area.width < 10 || area.height < 6 {
        return;
    }

    let Some(detail_state) = state.detail.as_ref() else {
        frame.render_widget(
            Paragraph::new("No review loaded.").style(muted_style()),
            area,
        );
        return;
    };
    let Some(detail) = detail_state.detail.as_ref() else {
        frame.render_widget(Paragraph::new("Loading review…").style(muted_style()), area);
        return;
    };
    let Some(audit) = detail.latest_audit.as_ref() else {
        frame.render_widget(
            Paragraph::new("No audit yet.")
                .style(muted_style())
                .block(Block::default().borders(Borders::ALL).title(" Findings ")),
            area,
        );
        return;
    };

    let v_spacing = u16::from(area.height >= 18);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .spacing(v_spacing)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(4),
            Constraint::Length(2),
        ])
        .split(area);

    render_summary_strip(
        frame,
        chunks[0],
        detail_state,
        &audit.audit.triage_summary_md,
        layout,
    );

    let findings: Vec<&ReviewFinding> = detail_state.visible_findings_iter().collect();
    let list_focused = detail_state.findings_pane == FindingsPane::List;
    let detail_focused = detail_state.findings_pane == FindingsPane::Detail;
    let (list_area, detail_area) = if area.width >= 110 {
        let split = Layout::default()
            .direction(Direction::Horizontal)
            .spacing(1)
            .constraints([Constraint::Percentage(42), Constraint::Percentage(58)])
            .split(chunks[1]);
        (split[0], split[1])
    } else {
        let split = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(44), Constraint::Percentage(56)])
            .split(chunks[1]);
        (split[0], split[1])
    };
    let empty_message = if !detail_state.show_hidden_findings {
        match audit.audit.status {
            ReviewAuditStatus::FixesApproved => {
                "Fix plan sent to agent. Press h to view sent findings."
            }
            ReviewAuditStatus::Completed if !audit.findings.is_empty() => {
                "Audit complete. Press h to view findings."
            }
            _ => "No findings match the current filter.",
        }
    } else {
        "No findings match the current filter."
    };
    render_findings_list(
        frame,
        list_area,
        &findings,
        detail_state.selected_finding_index,
        list_focused,
        empty_message,
        layout,
    );
    let selected = findings
        .get(
            detail_state
                .selected_finding_index
                .min(findings.len().saturating_sub(1)),
        )
        .copied();
    let audit_sent = is_audit_findings_cleared(audit.audit.status);
    render_finding_detail(
        frame,
        FindingDetailView {
            area: detail_area,
            audit_id: &audit.audit.id,
            audit_sent,
            finding: selected,
            scroll: detail_state.detail_scroll,
            focused: detail_focused,
        },
        layout,
        cache,
    );

    let counts = confirmed_send_counts(detail_state);
    let sent = is_audit_findings_cleared(audit.audit.status);
    let interactive = can_send_confirmed_findings(
        detail.review.status,
        audit.audit.status,
        counts.confirmed,
        detail.agent_online,
    );
    render_queue_bar(frame, chunks[2], counts, sent, interactive);
}

fn render_summary_strip(
    frame: &mut Frame<'_>,
    area: Rect,
    detail_state: &DetailState,
    triage_summary_md: &str,
    layout: &mut FindingsLayout,
) {
    let summary = if triage_summary_md.trim().is_empty() {
        "No triage summary yet.".to_string()
    } else {
        markdown_plain_excerpt(triage_summary_md, area.width.saturating_sub(4) as usize)
    };
    let mut visible_total = 0usize;
    let mut node_counts: BTreeMap<String, usize> = BTreeMap::new();
    if let Some(audit) = detail_state
        .detail
        .as_ref()
        .and_then(|d| d.latest_audit.as_ref())
    {
        for finding in &audit.findings {
            let visible = detail_state.show_hidden_findings
                || is_finding_visible_by_default(audit.audit.status, finding);
            if !visible {
                continue;
            }
            visible_total += 1;
            let mut producers = BTreeSet::new();
            let primary = finding_effective_node_key(finding).trim();
            if !primary.is_empty() {
                producers.insert(primary);
            }
            for node in &finding.found_by_nodes {
                let trimmed = node.trim();
                if !trimmed.is_empty() {
                    producers.insert(trimmed);
                }
            }
            for node in producers {
                *node_counts.entry(node.to_string()).or_insert(0) += 1;
            }
        }
    }

    let active_filter = detail_state.findings_node_filter.as_deref();
    let active_style = Style::new()
        .fg(BG_PANEL)
        .bg(FG_ACCENT)
        .add_modifier(Modifier::BOLD);
    let pills_row =
        (area.height >= 2).then(|| Rect::new(area.x, area.y.saturating_add(1), area.width, 1));
    let mut cursor_x = area.x;
    let mut pills = Vec::new();
    let mut push_pill =
        |label: String, style: Style, action: FindingsPillAction, trailing_space: bool| {
            let w = Span::raw(label.as_str()).width() as u16;
            if let Some(row) = pills_row
                && let Some(hit_area) = clipped_row_rect(row, cursor_x, row.y, w)
            {
                layout.pills.push(FindingsPillHit {
                    area: hit_area,
                    action,
                });
            }
            cursor_x = cursor_x.saturating_add(w);
            pills.push(Span::styled(label, style));
            if trailing_space {
                cursor_x = cursor_x.saturating_add(1);
                pills.push(Span::raw(" "));
            }
        };
    push_pill(
        format!(" All:{visible_total} "),
        if active_filter.is_none() {
            active_style
        } else {
            muted_style()
        },
        FindingsPillAction::ClearNodeFilter,
        true,
    );
    for (node, count) in &node_counts {
        let selected = active_filter == Some(node.as_str());
        let label = format!(" {}:{count} ", sanitize_terminal_text(node));
        push_pill(
            label,
            if selected {
                active_style
            } else {
                Style::new().fg(FG_ACCENT)
            },
            FindingsPillAction::SelectNode(node.clone()),
            true,
        );
    }
    if let Some(node_key) = active_filter
        && !node_counts.contains_key(node_key)
    {
        push_pill(
            format!(" {} ", sanitize_terminal_text(node_key)),
            active_style,
            FindingsPillAction::SelectNode(node_key.to_string()),
            true,
        );
    }
    if active_filter.is_some() {
        push_pill(
            "[c:clear]".to_string(),
            muted_style(),
            FindingsPillAction::ClearNodeFilter,
            true,
        );
    }
    let audit_status = detail_state
        .detail
        .as_ref()
        .and_then(|d| d.latest_audit.as_ref())
        .map(|a| a.audit.status);
    let hidden_label = if detail_state.show_hidden_findings {
        "[h: hiding none]"
    } else {
        match audit_status {
            Some(ReviewAuditStatus::FixesApproved) => "[h: show sent]",
            Some(ReviewAuditStatus::Completed) => "[h: show hidden]",
            _ => "[h: show dismissed/dup]",
        }
    };
    push_pill(
        hidden_label.to_string(),
        Style::new().fg(FG_PURPLE),
        FindingsPillAction::ToggleHidden,
        false,
    );

    let text = vec![
        Line::from(Span::styled(summary, Style::new().fg(FG_TEXT))),
        Line::from(pills),
    ];
    frame.render_widget(Paragraph::new(text).style(Style::new().bg(BG_PANEL)), area);
}

fn render_findings_list(
    frame: &mut Frame<'_>,
    area: Rect,
    findings: &[&ReviewFinding],
    raw_selected: usize,
    focused: bool,
    empty_message: &str,
    layout: &mut FindingsLayout,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(if focused {
            focused_border_style()
        } else {
            border_style()
        })
        .padding(Padding::horizontal(1))
        .title(format!(" Findings ({}) ", findings.len()));
    let inner = block.inner(area);
    if findings.is_empty() {
        layout.list = Some(ListRegion {
            area,
            rows_area: Rect::default(),
            scroll_offset: 0,
            total_items: 0,
        });
        frame.render_widget(
            Paragraph::new(empty_message)
                .style(muted_style())
                .wrap(Wrap { trim: false })
                .block(block),
            area,
        );
        return;
    }

    let selected = raw_selected.min(findings.len() - 1);
    let max_visible = inner.height as usize;
    let scroll = if max_visible > 0 && selected >= max_visible {
        selected + 1 - max_visible
    } else {
        0
    };
    layout.list = Some(ListRegion {
        area,
        rows_area: inner,
        scroll_offset: scroll,
        total_items: findings.len(),
    });
    let items: Vec<ListItem<'_>> = findings
        .iter()
        .enumerate()
        .skip(scroll)
        .take(max_visible.max(1))
        .map(|(idx, finding)| {
            let (sev_label, sev_color) = severity_badge(finding.severity);
            let (tri_label, tri_color) = super::theme::triage_badge(finding.triage_status);
            let style = if idx == selected {
                selected_style()
            } else {
                Style::default()
            };
            let mut spans = vec![
                badge_span(sev_label, sev_color),
                Span::raw(" "),
                Span::styled(tri_label, Style::new().fg(tri_color)),
                Span::raw(" "),
            ];
            if finding.human_decision != ReviewFindingHumanDecision::Pending {
                let (dec_label, dec_color) = super::theme::decision_badge(finding.human_decision);
                spans.push(Span::styled(
                    format!("[{dec_label}] "),
                    Style::new().fg(dec_color),
                ));
            }
            let prefix_w: usize = spans.iter().map(Span::width).sum();
            let dup_tag = if finding.duplicate_of_id.is_some() {
                " [DUP]"
            } else {
                ""
            };
            let dup_w = Span::raw(dup_tag).width();
            let inner_w = usize::from(inner.width);
            const MIN_TITLE_WIDTH: usize = 6;
            let append_dup = !dup_tag.is_empty() && prefix_w + dup_w + MIN_TITLE_WIDTH <= inner_w;
            let title_max = inner_w.saturating_sub(prefix_w + if append_dup { dup_w } else { 0 });
            let title = truncate_display_width(&finding.title, title_max);
            spans.push(Span::raw(title));
            if append_dup {
                spans.push(Span::raw(dup_tag));
            }
            ListItem::new(Line::from(spans)).style(style)
        })
        .collect();
    frame.render_widget(List::new(items).block(block), area);
}

fn section_rule(title: &'static str, color: Color, width: u16) -> Line<'static> {
    let label_w = Span::raw(title).width();
    let prefix_w = 5 + label_w + 1;
    let fill_w = usize::from(width).saturating_sub(prefix_w);
    Line::from(vec![
        Span::styled("── ", border_style()),
        Span::styled("▍ ", Style::new().fg(color)),
        Span::styled(title, Style::new().fg(color).add_modifier(Modifier::BOLD)),
        Span::styled(format!(" {}", "─".repeat(fill_w)), border_style()),
    ])
}

fn readable_triage_label(status: ReviewFindingTriageStatus) -> (&'static str, Color) {
    let (_, color) = super::theme::triage_badge(status);
    let label = match status {
        ReviewFindingTriageStatus::Confirmed => "triage:CONFIRMED",
        ReviewFindingTriageStatus::Dismissed => "triage:DISMISSED",
        ReviewFindingTriageStatus::Pending => "triage:PENDING",
    };
    (label, color)
}

fn readable_decision_label(
    decision: ReviewFindingHumanDecision,
    audit_sent: bool,
) -> Option<(&'static str, Color)> {
    let (_, color) = super::theme::decision_badge(decision);
    match decision {
        ReviewFindingHumanDecision::Approved if audit_sent => Some(("FIX SENT", color)),
        ReviewFindingHumanDecision::Approved => Some(("FIX QUEUED", color)),
        ReviewFindingHumanDecision::Rejected => Some(("SKIPPED", color)),
        ReviewFindingHumanDecision::Pending => None,
    }
}

const fn finding_category_label(category: ReviewFindingCategory) -> &'static str {
    match category {
        ReviewFindingCategory::Bug => "bug",
        ReviewFindingCategory::Security => "security",
        ReviewFindingCategory::Concurrency => "concurrency",
        ReviewFindingCategory::DataLoss => "data-loss",
        ReviewFindingCategory::Standards => "standards",
        ReviewFindingCategory::Spec => "spec",
        ReviewFindingCategory::Test => "test",
        ReviewFindingCategory::Performance => "performance",
        ReviewFindingCategory::Simplification => "simplification",
        ReviewFindingCategory::DeadTest => "dead-test",
        ReviewFindingCategory::Other => "other",
    }
}

const fn finding_likelihood_label(likelihood: ReviewFindingLikelihood) -> &'static str {
    match likelihood {
        ReviewFindingLikelihood::High => "high",
        ReviewFindingLikelihood::Medium => "medium",
        ReviewFindingLikelihood::Low => "low",
    }
}

fn build_finding_detail_lines(
    finding: &ReviewFinding,
    audit_sent: bool,
    width: u16,
) -> Vec<Line<'static>> {
    let (sev_label, sev_color) = severity_badge(finding.severity);
    let (tri_label, tri_color) = readable_triage_label(finding.triage_status);
    let clean_path = sanitize_terminal_text(&finding.file_path);

    let mut badge_spans = vec![
        badge_span(sev_label, sev_color),
        Span::raw("  "),
        Span::styled(
            tri_label,
            Style::new().fg(tri_color).add_modifier(Modifier::BOLD),
        ),
    ];
    if let Some((dec_label, dec_color)) =
        readable_decision_label(finding.human_decision, audit_sent)
    {
        badge_spans.push(Span::raw("  "));
        badge_spans.push(Span::styled(
            dec_label,
            Style::new().fg(dec_color).add_modifier(Modifier::BOLD),
        ));
    }
    badge_spans.push(Span::styled(
        format!("  {}", finding_category_label(finding.category)),
        muted_style(),
    ));
    badge_spans.push(Span::styled(
        format!(
            "  likelihood:{}",
            finding_likelihood_label(finding.likelihood)
        ),
        muted_style(),
    ));

    let loc = if finding.end_line > finding.start_line {
        format!("{clean_path}:{}-{}", finding.start_line, finding.end_line)
    } else {
        format!("{clean_path}:{}", finding.start_line)
    };
    let mut loc_spans = vec![
        Span::styled("Location  ", muted_style()),
        Span::styled(
            loc.clone(),
            Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
        ),
    ];
    if finding.anchor_verified == Some(false) {
        loc_spans.push(Span::styled(
            " [unverified]",
            Style::new().fg(FG_WARNING).add_modifier(Modifier::BOLD),
        ));
    }

    let mut found_by = BTreeSet::new();
    for node in &finding.found_by_nodes {
        let trimmed = node.trim();
        if !trimmed.is_empty() {
            found_by.insert(sanitize_terminal_text(trimmed));
        }
    }
    if found_by.is_empty() {
        let primary = finding_effective_node_key(finding).trim();
        if !primary.is_empty() {
            found_by.insert(sanitize_terminal_text(primary));
        }
    }
    let mut prov_spans = vec![
        Span::styled("Found by  ", muted_style()),
        Span::styled(
            found_by.into_iter().collect::<Vec<_>>().join(", "),
            Style::new().fg(FG_TEXT),
        ),
    ];
    if finding.duplicate_of_id.is_some() {
        prov_spans.push(Span::styled("  [duplicate]", muted_style()));
    }
    if finding.fixed_in_revision > 0 {
        prov_spans.push(Span::styled(
            format!("  fixed:r{}", finding.fixed_in_revision),
            Style::new().fg(FG_SUCCESS),
        ));
    }

    let divider = "─".repeat(width.max(1) as usize);
    let mut lines = vec![
        Line::from(Span::styled(
            sanitize_terminal_text(&finding.title),
            Style::new().fg(FG_TEXT).add_modifier(Modifier::BOLD),
        )),
        Line::from(badge_spans),
        Line::from(loc_spans),
        Line::from(prov_spans),
        Line::from(Span::styled(divider, border_style())),
    ];

    let fallback_path =
        (!finding.file_path.trim().is_empty()).then_some(finding.file_path.as_str());
    if !finding.body_md.trim().is_empty() {
        lines.push(Line::default());
        lines.extend(render_markdown_with_lang(
            &finding.body_md,
            width,
            fallback_path,
        ));
    }
    if !finding.code_snippet.trim().is_empty() {
        let code_header = if clean_path.is_empty() {
            "Code".to_string()
        } else {
            format!("Code · {loc}")
        };
        let start_line = (finding.start_line > 0).then_some(finding.start_line as usize);
        lines.push(Line::default());
        lines.extend(render_code_card(&CodeCardSpec {
            header: &code_header,
            code: &finding.code_snippet,
            lang_hint: None,
            file_path: fallback_path,
            start_line,
            width,
        }));
    }
    if !finding.trigger_md.trim().is_empty() {
        lines.push(Line::default());
        lines.push(section_rule("Trigger", FG_WARNING, width));
        lines.extend(render_markdown_with_lang(
            &finding.trigger_md,
            width,
            fallback_path,
        ));
    }
    if !finding.suggested_fix_md.trim().is_empty() {
        lines.push(Line::default());
        lines.push(section_rule("Suggested Fix", FG_SUCCESS, width));
        lines.extend(render_markdown_with_lang(
            &finding.suggested_fix_md,
            width,
            fallback_path,
        ));
    }
    if !finding.references.is_empty() {
        lines.push(Line::default());
        lines.push(section_rule("References", FG_ACCENT, width));
        for r in &finding.references {
            let ref_path = sanitize_terminal_text(&r.file_path);
            let ref_loc = if r.start_line > 0 && r.end_line > r.start_line {
                format!("{ref_path}:{}-{}", r.start_line, r.end_line)
            } else if r.start_line > 0 {
                format!("{ref_path}:{}", r.start_line)
            } else {
                ref_path
            };
            let label = if r.symbol.trim().is_empty() {
                format!("  • {ref_loc}")
            } else {
                format!(
                    "  • {ref_loc} ({})",
                    sanitize_terminal_text(r.symbol.trim())
                )
            };
            lines.push(Line::from(Span::styled(label, Style::new().fg(FG_ACCENT))));
        }
    }
    if !finding.main_agent_note.trim().is_empty() {
        lines.push(Line::default());
        lines.push(section_rule("Triage Note", FG_PURPLE, width));
        lines.extend(render_markdown_with_lang(
            &finding.main_agent_note,
            width,
            fallback_path,
        ));
    }

    wrap_styled_lines(lines, width)
}

struct FindingDetailView<'a> {
    area: Rect,
    audit_id: &'a str,
    audit_sent: bool,
    finding: Option<&'a ReviewFinding>,
    scroll: usize,
    focused: bool,
}

fn finding_content_hash(finding: &ReviewFinding, audit_sent: bool) -> u64 {
    let mut hasher = DefaultHasher::new();
    finding.title.hash(&mut hasher);
    severity_badge(finding.severity).0.hash(&mut hasher);
    readable_triage_label(finding.triage_status)
        .0
        .hash(&mut hasher);
    audit_sent.hash(&mut hasher);
    readable_decision_label(finding.human_decision, audit_sent)
        .map(|(label, _)| label)
        .hash(&mut hasher);
    finding_category_label(finding.category).hash(&mut hasher);
    finding_likelihood_label(finding.likelihood).hash(&mut hasher);
    finding.file_path.hash(&mut hasher);
    finding.start_line.hash(&mut hasher);
    finding.end_line.hash(&mut hasher);
    (finding.anchor_verified == Some(false)).hash(&mut hasher);
    finding.duplicate_of_id.is_some().hash(&mut hasher);
    finding.fixed_in_revision.hash(&mut hasher);
    finding.found_by_nodes.hash(&mut hasher);
    finding_effective_node_key(finding).hash(&mut hasher);
    finding.body_md.hash(&mut hasher);
    finding.code_snippet.hash(&mut hasher);
    finding.trigger_md.hash(&mut hasher);
    finding.suggested_fix_md.hash(&mut hasher);
    finding.main_agent_note.hash(&mut hasher);
    finding.references.len().hash(&mut hasher);
    for r in &finding.references {
        r.file_path.hash(&mut hasher);
        r.start_line.hash(&mut hasher);
        r.end_line.hash(&mut hasher);
        r.symbol.hash(&mut hasher);
    }
    hasher.finish()
}

fn render_finding_detail(
    frame: &mut Frame<'_>,
    view: FindingDetailView<'_>,
    layout: &mut FindingsLayout,
    cache: &mut RenderCache,
) {
    let base_block = Block::default()
        .borders(Borders::ALL)
        .border_style(if view.focused {
            focused_border_style()
        } else {
            border_style()
        })
        .padding(Padding::horizontal(1));
    let inner = base_block.inner(view.area);
    let Some(finding) = view.finding else {
        layout.detail = Some(ScrollRegion {
            area: view.area,
            max_scroll: 0,
        });
        frame.render_widget(
            Paragraph::new("Select a finding to inspect details.")
                .style(muted_style())
                .block(base_block.title(" Finding Detail ")),
            view.area,
        );
        return;
    };

    let key = FindingRenderKeyRef {
        audit_id: view.audit_id,
        finding_id: finding.id,
        updated_at: finding.updated_at,
        width: inner.width,
        content_hash: finding_content_hash(finding, view.audit_sent),
    };
    let cached = cache.get_or_build_finding_detail(key, || {
        build_finding_detail_lines(finding, view.audit_sent, inner.width)
    });
    let max_scroll = cached.len().saturating_sub(usize::from(inner.height));
    let clamped_scroll = view.scroll.min(max_scroll);
    layout.detail = Some(ScrollRegion {
        area: view.area,
        max_scroll,
    });
    let title = format!(
        " Finding Detail{} ",
        scroll_title_suffix(clamped_scroll, max_scroll)
    );
    frame.render_widget(base_block.title(title), view.area);
    render_scrolled_lines(frame, inner, cached, clamped_scroll);
    render_vertical_scrollbar(frame, view.area, clamped_scroll, max_scroll);
}

fn render_queue_bar(
    frame: &mut Frame<'_>,
    area: Rect,
    counts: ConfirmedSendCounts,
    sent: bool,
    interactive: bool,
) {
    let mode_note = if sent {
        "sent"
    } else if interactive {
        "ready"
    } else {
        "read-only"
    };
    let line1 = Line::from(vec![
        Span::styled(
            format!(" Confirmed: {}  ", counts.confirmed),
            Style::new().fg(FG_TEXT).add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("({mode_note})"), muted_style()),
    ]);
    let line2 = Line::from(Span::styled(
        truncate_chars(
            " Tab:Pane  S:Send Confirmed  h:Hidden  c:Clear",
            area.width as usize,
        ),
        muted_style(),
    ));
    frame.render_widget(
        Paragraph::new(vec![line1, line2]).style(Style::new().bg(BG_PANEL)),
        area,
    );
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};

    use super::*;
    use krakozhia_protocol::audit::{ReviewAudit, ReviewAuditDetailResponse, ReviewAuditMode};
    use krakozhia_protocol::finding::{ReviewFindingSeverity, ReviewFindingSide};
    use krakozhia_protocol::review::{
        Review, ReviewDetail, ReviewRevision, ReviewStatus, RevisionStatus, SnapshotOrigin,
    };

    fn ts() -> DateTime<Utc> {
        DateTime::from_timestamp(1_000, 0).expect("ts")
    }

    fn make_finding(
        id: i64,
        triage_status: ReviewFindingTriageStatus,
        duplicate_of_id: Option<i64>,
        fixed_in_revision: i32,
    ) -> ReviewFinding {
        ReviewFinding {
            id,
            audit_id: "aud_1".to_string(),
            review_id: "rev_1".to_string(),
            revision: 1,
            reviewer: "agy".to_string(),
            node_key: "agy".to_string(),
            found_by_nodes: Vec::new(),
            anchor_verified: None,
            duplicate_of_id,
            severity: ReviewFindingSeverity::Medium,
            likelihood: ReviewFindingLikelihood::Medium,
            category: ReviewFindingCategory::Other,
            file_path: "src/lib.rs".to_string(),
            side: ReviewFindingSide::After,
            start_line: 1,
            end_line: 1,
            code_snippet: String::new(),
            title: format!("f{id}"),
            body_md: String::new(),
            trigger_md: String::new(),
            suggested_fix_md: String::new(),
            references: Vec::new(),
            triage_status,
            main_agent_note: String::new(),
            human_decision: ReviewFindingHumanDecision::Pending,
            fixed_in_revision,
            created_at: ts(),
            updated_at: ts(),
        }
    }

    fn state_with_audit(status: ReviewAuditStatus, findings: Vec<ReviewFinding>) -> DetailState {
        let mut state = DetailState::new("rev_1");
        state.apply_detail(ReviewDetail {
            url: String::new(),
            audit_workflow_url: String::new(),
            temporal_ui_url: String::new(),
            agent_online: true,
            review: Review {
                id: "rev_1".to_string(),
                project: "krakozhia".to_string(),
                repo_full_name: String::new(),
                title: "Counts".to_string(),
                branch: String::new(),
                base_ref: String::new(),
                base_sha: String::new(),
                design_doc_md: String::new(),
                status: ReviewStatus::Open,
                current_revision: 1,
                created_at: ts(),
                updated_at: ts(),
            },
            revisions: Vec::new(),
            revision: ReviewRevision {
                review_id: "rev_1".to_string(),
                revision: 1,
                base_sha: String::new(),
                head_sha: String::new(),
                summary_md: String::new(),
                step_summary_md: String::new(),
                impact_md: String::new(),
                tests: Vec::new(),
                diagram: None,
                diagram_mermaid: String::new(),
                guidance_from_revision: 0,
                snapshot_origin: SnapshotOrigin::Commit,
                status: RevisionStatus::Ready,
                source_agent: String::new(),
                created_at: ts(),
            },
            files: Vec::new(),
            files_meta: Vec::new(),
            latest_audit: Some(ReviewAuditDetailResponse {
                audit: ReviewAudit {
                    id: "aud_1".to_string(),
                    review_id: "rev_1".to_string(),
                    revision: 1,
                    mode: ReviewAuditMode::Full,
                    base_revision: 0,
                    reviewer_scope: krakozhia_protocol::audit::ReviewerScope::Both,
                    workflow_id: String::new(),
                    workflow_run_id: String::new(),
                    status,
                    triage_summary_md: String::new(),
                    error_message: String::new(),
                    graph_edges: Vec::new(),
                    created_at: ts(),
                    updated_at: ts(),
                },
                runs: Vec::new(),
                findings,
                workflow_url: String::new(),
            }),
        });
        state
    }

    #[test]
    fn confirmed_send_counts_filters_actionable_and_cleared_audits() {
        let findings = vec![
            make_finding(1, ReviewFindingTriageStatus::Confirmed, None, 0),
            make_finding(2, ReviewFindingTriageStatus::Confirmed, None, 0),
            make_finding(3, ReviewFindingTriageStatus::Pending, None, 0),
            make_finding(4, ReviewFindingTriageStatus::Dismissed, None, 0),
            make_finding(5, ReviewFindingTriageStatus::Confirmed, Some(1), 0),
            make_finding(6, ReviewFindingTriageStatus::Confirmed, None, 2),
        ];

        let active = state_with_audit(ReviewAuditStatus::AwaitingHuman, findings.clone());
        assert_eq!(
            confirmed_send_counts(&active),
            ConfirmedSendCounts {
                confirmed: 2,
                pending: 1,
            }
        );

        for cleared in [
            ReviewAuditStatus::FixesApproved,
            ReviewAuditStatus::Completed,
        ] {
            let state = state_with_audit(cleared, findings.clone());
            assert_eq!(
                confirmed_send_counts(&state),
                ConfirmedSendCounts::default(),
                "{cleared:?}"
            );
        }
    }

    #[test]
    fn finding_content_hash_changes_when_audit_sent_flips() {
        let mut finding = make_finding(1, ReviewFindingTriageStatus::Confirmed, None, 0);
        finding.human_decision = ReviewFindingHumanDecision::Approved;
        assert_ne!(
            finding_content_hash(&finding, false),
            finding_content_hash(&finding, true)
        );
    }
}
