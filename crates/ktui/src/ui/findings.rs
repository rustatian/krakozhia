use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, Padding, Paragraph, Wrap};

use crate::state::{
    ActionableSendCounts, AppState, DetailState, FindingsPane, is_audit_findings_cleared,
    is_finding_visible_by_default, send_queue_block_reason,
};
use krakozhia_protocol::audit::{ReviewAuditDetailResponse, ReviewAuditStatus};
use krakozhia_protocol::finding::{
    FindingVerificationStatus, ReviewFinding, ReviewFindingCategory, ReviewFindingHumanDecision,
};

use super::highlight::{CodeCardSpec, render_code_card};
use super::markdown::{markdown_plain_excerpt, render_markdown_with_lang};
use super::theme::{
    BG_PANEL, Badge, FG_ACCENT, FG_ERROR, FG_PURPLE, FG_SUCCESS, FG_TEXT, FG_WARNING,
    active_pill_style, border_style, compact_decision_badge, compact_severity_badge,
    compact_verification_badge, decision_badge, focused_border_style, join_fitting_hints,
    list_scroll_offset, muted_style, render_scrolled_lines, render_vertical_scrollbar,
    sanitize_terminal_text, scroll_title_suffix, selected_style, severity_badge,
    truncate_display_width, verification_badge, wrap_styled_lines,
};
use super::{COMPACT_MAX_HEIGHT, COMPACT_MAX_WIDTH, RenderCache, WIDE_MIN_WIDTH};

pub(super) fn render_findings(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    detail_max_scroll: &mut Option<usize>,
    findings_single_pane: &mut bool,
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
        frame.render_widget(
            Paragraph::new("Loading review...").style(muted_style()),
            area,
        );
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

    let single_pane = area.width < COMPACT_MAX_WIDTH || area.height < COMPACT_MAX_HEIGHT;
    *findings_single_pane = single_pane;
    let compact_padding = area.width < COMPACT_MAX_WIDTH;
    let findings: Vec<&ReviewFinding> = detail_state.visible_findings_iter().collect();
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
    let selected = findings
        .get(
            detail_state
                .selected_finding_index
                .min(findings.len().saturating_sub(1)),
        )
        .copied();
    let audit_sent = is_audit_findings_cleared(audit.audit.status);
    let counts = detail_state.actionable_send_counts();
    let interactive =
        send_queue_block_reason(detail.review.status, audit.audit.status, counts.total).is_none();

    if single_pane {
        let queue_h = if area.height >= 11 { 2 } else { 1 };
        match detail_state.findings_pane {
            FindingsPane::List => {
                let summary_h = if area.height >= 12 { 2 } else { 1 };
                let chunks = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(summary_h),
                        Constraint::Min(3),
                        Constraint::Length(queue_h),
                    ])
                    .split(area);
                render_summary_strip(frame, chunks[0], detail_state, audit);
                render_findings_list(
                    frame,
                    chunks[1],
                    &findings,
                    detail_state.selected_finding_index,
                    true,
                    compact_padding,
                    true,
                    empty_message,
                );
                *detail_max_scroll = None;
                render_queue_bar(
                    frame,
                    chunks[2],
                    counts,
                    audit_sent,
                    interactive,
                    true,
                    FindingsPane::List,
                );
            }
            FindingsPane::Detail => {
                let chunks = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Min(4), Constraint::Length(queue_h)])
                    .split(area);
                render_finding_detail(
                    frame,
                    FindingDetailView {
                        area: chunks[0],
                        audit_id: &audit.audit.id,
                        audit_sent,
                        finding: selected,
                        scroll: detail_state.detail_scroll,
                        focused: true,
                        compact_padding,
                        single_pane: true,
                    },
                    detail_max_scroll,
                    cache,
                );
                render_queue_bar(
                    frame,
                    chunks[1],
                    counts,
                    audit_sent,
                    interactive,
                    true,
                    FindingsPane::Detail,
                );
            }
        }
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .spacing(u16::from(area.height >= 18))
        .constraints([
            Constraint::Length(2),
            Constraint::Min(4),
            Constraint::Length(2),
        ])
        .split(area);

    render_summary_strip(frame, chunks[0], detail_state, audit);

    let list_focused = detail_state.findings_pane == FindingsPane::List;
    let detail_focused = detail_state.findings_pane == FindingsPane::Detail;
    let wide = area.width >= WIDE_MIN_WIDTH;
    let split = Layout::default()
        .direction(if wide {
            Direction::Horizontal
        } else {
            Direction::Vertical
        })
        .spacing(u16::from(wide))
        .constraints(if wide {
            [Constraint::Percentage(42), Constraint::Percentage(58)]
        } else {
            [Constraint::Percentage(44), Constraint::Percentage(56)]
        })
        .split(chunks[1]);

    render_findings_list(
        frame,
        split[0],
        &findings,
        detail_state.selected_finding_index,
        list_focused,
        compact_padding,
        false,
        empty_message,
    );
    render_finding_detail(
        frame,
        FindingDetailView {
            area: split[1],
            audit_id: &audit.audit.id,
            audit_sent,
            finding: selected,
            scroll: detail_state.detail_scroll,
            focused: detail_focused,
            compact_padding,
            single_pane: false,
        },
        detail_max_scroll,
        cache,
    );

    render_queue_bar(
        frame,
        chunks[2],
        counts,
        audit_sent,
        interactive,
        false,
        detail_state.findings_pane,
    );
}

fn render_summary_strip(
    frame: &mut Frame<'_>,
    area: Rect,
    detail_state: &DetailState,
    audit: &ReviewAuditDetailResponse,
) {
    let mut visible_total = 0usize;
    let mut node_counts: BTreeMap<String, usize> = BTreeMap::new();
    for finding in &audit.findings {
        if !detail_state.show_hidden_findings
            && !is_finding_visible_by_default(audit.audit.status, finding)
        {
            continue;
        }
        visible_total += 1;
        let mut producers = BTreeSet::new();
        let primary = finding.node_key.trim();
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

    let max_w = usize::from(area.width);
    let active_filter = detail_state.findings_node_filter.as_deref();
    let active_style = active_pill_style();
    let hidden_label = match (
        area.width < 56,
        detail_state.show_hidden_findings,
        audit.audit.status,
    ) {
        (true, true, _) => "[h:all]",
        (true, false, ReviewAuditStatus::FixesApproved) => "[h:+sent]",
        (true, false, _) => "[h:+hid]",
        (false, true, _) => "[h: hiding none]",
        (false, false, ReviewAuditStatus::FixesApproved) => "[h: show sent]",
        (false, false, ReviewAuditStatus::Completed) => "[h: show hidden]",
        (false, false, _) => "[h: show dismissed/dup]",
    };

    let mut right_controls = Vec::new();
    if active_filter.is_some() {
        right_controls.push(Span::styled("[c:clear]", muted_style()));
        right_controls.push(Span::raw(" "));
    }
    right_controls.push(Span::styled(hidden_label, Style::new().fg(FG_PURPLE)));
    let right_w: usize = right_controls.iter().map(Span::width).sum();
    let left_budget = max_w.saturating_sub(right_w + usize::from(max_w > right_w));

    let mut pills = Vec::new();
    let mut used_w = 0usize;
    let try_push =
        |pills: &mut Vec<Span<'static>>, used_w: &mut usize, span: Span<'static>, gap: usize| {
            let w = span.width();
            if *used_w + w + gap <= left_budget {
                pills.push(span);
                if gap > 0 {
                    pills.push(Span::raw(" "));
                }
                *used_w += w + gap;
                true
            } else {
                false
            }
        };

    let all_span = Span::styled(
        format!(" All:{visible_total} "),
        if active_filter.is_none() {
            active_style
        } else {
            muted_style()
        },
    );
    let _ = try_push(&mut pills, &mut used_w, all_span, 1);

    if let Some(node_key) = active_filter {
        let text = if let Some(count) = node_counts.get(node_key) {
            format!(" {}:{count} ", sanitize_terminal_text(node_key))
        } else {
            format!(" {} ", sanitize_terminal_text(node_key))
        };
        let _ = try_push(&mut pills, &mut used_w, Span::styled(text, active_style), 1);
    }
    for (node, count) in &node_counts {
        if active_filter == Some(node.as_str()) {
            continue;
        }
        let span = Span::styled(
            format!(" {}:{count} ", sanitize_terminal_text(node)),
            Style::new().fg(FG_ACCENT),
        );
        if !try_push(&mut pills, &mut used_w, span, 1) {
            break;
        }
    }

    if used_w < max_w.saturating_sub(right_w) && !pills.is_empty() {
        let gap = max_w.saturating_sub(used_w + right_w);
        if gap > 0 {
            pills.push(Span::raw(" ".repeat(gap)));
        }
    }
    pills.extend(right_controls);

    if area.height == 1 {
        frame.render_widget(
            Paragraph::new(Line::from(pills)).style(Style::new().bg(BG_PANEL)),
            area,
        );
        return;
    }

    let summary_md = &audit.audit.summary_md;
    let summary = if summary_md.trim().is_empty() {
        "No audit summary yet.".to_string()
    } else {
        markdown_plain_excerpt(summary_md, area.width.saturating_sub(2) as usize)
    };
    let text = vec![
        Line::from(Span::styled(summary, Style::new().fg(FG_TEXT))),
        Line::from(pills),
    ];
    frame.render_widget(Paragraph::new(text).style(Style::new().bg(BG_PANEL)), area);
}

#[allow(clippy::too_many_arguments)]
fn render_findings_list(
    frame: &mut Frame<'_>,
    area: Rect,
    findings: &[&ReviewFinding],
    raw_selected: usize,
    focused: bool,
    compact_padding: bool,
    single_pane: bool,
    empty_message: &str,
) {
    let base_title = format!(" Findings ({}) ", findings.len());
    let title = if single_pane && usize::from(area.width) >= base_title.len() + 10 {
        format!(" Findings ({}) [Enter] ", findings.len())
    } else {
        base_title
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(if focused {
            focused_border_style()
        } else {
            border_style()
        })
        .padding(if compact_padding {
            Padding::ZERO
        } else {
            Padding::horizontal(1)
        })
        .title(title);
    let inner = block.inner(area);
    if findings.is_empty() {
        frame.render_widget(
            Paragraph::new(empty_message)
                .style(muted_style())
                .wrap(Wrap { trim: false })
                .block(block),
            area,
        );
        return;
    }

    let use_compact_badges = inner.width < 52;
    let selected = raw_selected.min(findings.len() - 1);
    let max_visible = inner.height as usize;
    let scroll = list_scroll_offset(selected, max_visible);
    let items: Vec<ListItem<'_>> = findings
        .iter()
        .enumerate()
        .skip(scroll)
        .take(max_visible.max(1))
        .map(|(idx, finding)| {
            let style = if idx == selected {
                selected_style()
            } else {
                Style::default()
            };
            let mut spans = if use_compact_badges {
                let mut s = vec![
                    compact_severity_badge(finding.severity).bold_span(),
                    compact_verification_badge(finding.verification_status).span(),
                ];
                if finding.human_decision != ReviewFindingHumanDecision::Pending {
                    s.push(compact_decision_badge(finding.human_decision).span());
                }
                s.push(Span::raw(" "));
                s
            } else {
                let mut s = vec![
                    severity_badge(finding.severity).bold_span(),
                    Span::raw(" "),
                    verification_badge(finding.verification_status).span(),
                    Span::raw(" "),
                ];
                if finding.human_decision != ReviewFindingHumanDecision::Pending {
                    let dec = decision_badge(finding.human_decision);
                    s.push(Span::styled(
                        format!("[{}] ", dec.label),
                        Style::new().fg(dec.color),
                    ));
                }
                s
            };
            let prefix_w: usize = spans.iter().map(Span::width).sum();
            let dup_tag = if finding.duplicate_of_id.is_some() {
                " [DUP]"
            } else {
                ""
            };
            let inner_w = usize::from(inner.width);
            const MIN_TITLE_WIDTH: usize = 6;
            let append_dup =
                !dup_tag.is_empty() && prefix_w + dup_tag.len() + MIN_TITLE_WIDTH <= inner_w;
            let title_max =
                inner_w.saturating_sub(prefix_w + if append_dup { dup_tag.len() } else { 0 });
            spans.push(Span::raw(truncate_display_width(&finding.title, title_max)));
            if append_dup {
                spans.push(Span::raw(dup_tag));
            }
            ListItem::new(Line::from(spans)).style(style)
        })
        .collect();
    frame.render_widget(List::new(items).block(block), area);
}

fn section_rule(title: &'static str, color: Color, width: u16) -> Line<'static> {
    let prefix_w = 5 + Span::raw(title).width() + 1;
    let fill_w = usize::from(width).saturating_sub(prefix_w);
    Line::from(vec![
        Span::styled("── ", border_style()),
        Span::styled("▍ ", Style::new().fg(color)),
        Span::styled(title, Style::new().fg(color).add_modifier(Modifier::BOLD)),
        Span::styled(format!(" {}", "─".repeat(fill_w)), border_style()),
    ])
}

const fn readable_verification_badge(status: FindingVerificationStatus) -> Badge {
    let color = verification_badge(status).color;
    let label = match status {
        FindingVerificationStatus::Verified => "VERIFIED",
        FindingVerificationStatus::Unverified => "UNVERIFIED",
        FindingVerificationStatus::Disputed => "DISPUTED",
        FindingVerificationStatus::VerifierDismissed => "VERIFIER DISMISSED",
        FindingVerificationStatus::HumanDismissed => "HUMAN DISMISSED",
        FindingVerificationStatus::Pending => "PENDING",
    };
    Badge::new(label, color)
}

const fn readable_decision_badge(
    decision: ReviewFindingHumanDecision,
    audit_sent: bool,
) -> Option<Badge> {
    let color = decision_badge(decision).color;
    match decision {
        ReviewFindingHumanDecision::Approved if audit_sent => Some(Badge::new("FIX SENT", color)),
        ReviewFindingHumanDecision::Approved => Some(Badge::new("FIX QUEUED", color)),
        ReviewFindingHumanDecision::Rejected => Some(Badge::new("SKIPPED", color)),
        ReviewFindingHumanDecision::Pending => None,
    }
}

const fn finding_category_label(category: ReviewFindingCategory) -> &'static str {
    match category {
        ReviewFindingCategory::DataLoss => "data-loss",
        ReviewFindingCategory::DeadTest => "dead-test",
        other => other.as_str(),
    }
}

fn build_finding_detail_lines(
    finding: &ReviewFinding,
    audit_sent: bool,
    width: u16,
) -> Vec<Line<'static>> {
    let clean_path = sanitize_terminal_text(&finding.file_path);

    let mut badge_spans = vec![severity_badge(finding.severity).bold_span()];
    if let Some(orig) = finding.original_severity
        && orig != finding.severity
    {
        badge_spans.push(Span::styled(
            format!(" (was {})", severity_badge(orig).label),
            muted_style(),
        ));
    }
    badge_spans.push(Span::raw("  "));
    badge_spans.push(readable_verification_badge(finding.verification_status).bold_span());
    if let Some(dec) = readable_decision_badge(finding.human_decision, audit_sent) {
        badge_spans.push(Span::raw("  "));
        badge_spans.push(dec.bold_span());
    }
    badge_spans.push(Span::styled(
        format!("  {}", finding_category_label(finding.category)),
        muted_style(),
    ));
    badge_spans.push(Span::styled(
        format!("  likelihood:{}", finding.likelihood.as_str()),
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
        let primary = finding.node_key.trim();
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
    let push_md_section =
        |lines: &mut Vec<Line<'static>>, title: &'static str, color: Color, md: &str| {
            if !md.trim().is_empty() {
                lines.push(Line::default());
                lines.push(section_rule(title, color, width));
                lines.extend(render_markdown_with_lang(md, width, fallback_path));
            }
        };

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
    push_md_section(&mut lines, "Trigger", FG_WARNING, &finding.trigger_md);
    push_md_section(
        &mut lines,
        "Suggested Fix",
        FG_SUCCESS,
        &finding.suggested_fix_md,
    );
    if !finding.references.is_empty() {
        lines.push(Line::default());
        lines.push(section_rule("References", FG_ACCENT, width));
        for r in &finding.references {
            let ref_path = sanitize_terminal_text(&r.file_path);
            let ref_loc = match (r.start_line, r.end_line) {
                (start @ 1.., end) if end > start => format!("{ref_path}:{start}-{end}"),
                (start @ 1.., _) => format!("{ref_path}:{start}"),
                _ => ref_path,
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
    push_md_section(
        &mut lines,
        "Verifier Note",
        FG_PURPLE,
        &finding.verifier_note,
    );
    push_md_section(&mut lines, "Dispute Proof", FG_ERROR, &finding.dispute_note);

    wrap_styled_lines(lines, width)
}

struct FindingDetailView<'a> {
    area: Rect,
    audit_id: &'a str,
    audit_sent: bool,
    finding: Option<&'a ReviewFinding>,
    scroll: usize,
    focused: bool,
    compact_padding: bool,
    single_pane: bool,
}

fn finding_content_hash(finding: &ReviewFinding, audit_sent: bool) -> u64 {
    let mut hasher = DefaultHasher::new();
    finding.title.hash(&mut hasher);
    severity_badge(finding.severity).label.hash(&mut hasher);
    finding
        .original_severity
        .map(|orig| severity_badge(orig).label)
        .hash(&mut hasher);
    readable_verification_badge(finding.verification_status)
        .label
        .hash(&mut hasher);
    audit_sent.hash(&mut hasher);
    readable_decision_badge(finding.human_decision, audit_sent)
        .map(|badge| badge.label)
        .hash(&mut hasher);
    finding_category_label(finding.category).hash(&mut hasher);
    finding.likelihood.as_str().hash(&mut hasher);
    finding.file_path.hash(&mut hasher);
    finding.start_line.hash(&mut hasher);
    finding.end_line.hash(&mut hasher);
    (finding.anchor_verified == Some(false)).hash(&mut hasher);
    finding.duplicate_of_id.is_some().hash(&mut hasher);
    finding.fixed_in_revision.hash(&mut hasher);
    finding.found_by_nodes.hash(&mut hasher);
    finding.node_key.trim().hash(&mut hasher);
    finding.body_md.hash(&mut hasher);
    finding.code_snippet.hash(&mut hasher);
    finding.trigger_md.hash(&mut hasher);
    finding.suggested_fix_md.hash(&mut hasher);
    finding.verifier_note.hash(&mut hasher);
    finding.dispute_note.hash(&mut hasher);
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
    detail_max_scroll: &mut Option<usize>,
    cache: &mut RenderCache,
) {
    let base_block = Block::default()
        .borders(Borders::ALL)
        .border_style(if view.focused {
            focused_border_style()
        } else {
            border_style()
        })
        .padding(if view.compact_padding {
            Padding::ZERO
        } else {
            Padding::horizontal(1)
        });
    let inner = base_block.inner(view.area);
    let Some(finding) = view.finding else {
        *detail_max_scroll = Some(0);
        let empty_title = if view.single_pane && view.area.width >= 24 {
            " Finding [Esc:List] "
        } else if view.single_pane {
            " Finding "
        } else {
            " Finding Detail "
        };
        frame.render_widget(
            Paragraph::new("Select a finding to inspect details.")
                .style(muted_style())
                .block(base_block.title(empty_title)),
            view.area,
        );
        return;
    };

    let cached = cache.get_or_build_finding_detail(
        view.audit_id,
        finding.id,
        finding.updated_at,
        inner.width,
        finding_content_hash(finding, view.audit_sent),
        || build_finding_detail_lines(finding, view.audit_sent, inner.width),
    );
    let max_scroll = cached.len().saturating_sub(usize::from(inner.height));
    let clamped_scroll = view.scroll.min(max_scroll);
    *detail_max_scroll = Some(max_scroll);
    let suffix = scroll_title_suffix(clamped_scroll, max_scroll);
    let title = if view.single_pane && usize::from(view.area.width) >= 24 + suffix.len() {
        format!(" Finding [Esc:List]{suffix} ")
    } else if view.single_pane {
        format!(" Finding{suffix} ")
    } else {
        format!(" Finding Detail{suffix} ")
    };
    frame.render_widget(base_block.title(title), view.area);
    render_scrolled_lines(frame, inner, cached, clamped_scroll);
    render_vertical_scrollbar(frame, view.area, clamped_scroll, max_scroll);
}

fn render_queue_bar(
    frame: &mut Frame<'_>,
    area: Rect,
    counts: ActionableSendCounts,
    sent: bool,
    interactive: bool,
    single_pane: bool,
    pane: FindingsPane,
) {
    let mode_note = match (sent, interactive) {
        (true, _) => "sent",
        (false, true) => "ready",
        (false, false) => "read-only",
    };
    let compact = area.width < 46;
    let mut line1_spans = vec![Span::styled(
        if compact {
            format!(" Q:{} ", counts.total)
        } else {
            format!(" Actionable: {} ", counts.total)
        },
        Style::new().fg(FG_TEXT).add_modifier(Modifier::BOLD),
    )];
    if counts.verified > 0 {
        line1_spans.push(Span::styled(
            if compact {
                format!("v:{} ", counts.verified)
            } else {
                format!("ver:{} ", counts.verified)
            },
            Style::new().fg(FG_SUCCESS),
        ));
    }
    if counts.unverified > 0 {
        line1_spans.push(Span::styled(
            if compact {
                format!("u:{} ", counts.unverified)
            } else {
                format!("unver:{} ", counts.unverified)
            },
            Style::new().fg(FG_WARNING),
        ));
    }
    if counts.disputed > 0 {
        line1_spans.push(Span::styled(
            if compact {
                format!("d:{} ", counts.disputed)
            } else {
                format!("disp:{} ", counts.disputed)
            },
            Style::new().fg(FG_ERROR),
        ));
    }
    line1_spans.push(Span::styled(format!("({mode_note})"), muted_style()));
    let max_w = usize::from(area.width);
    let mut bounded_line1 = Vec::with_capacity(line1_spans.len());
    let mut used_w = 0usize;
    for span in line1_spans {
        let w = span.width();
        if used_w + w <= max_w {
            used_w += w;
            bounded_line1.push(span);
        } else {
            let rem = max_w.saturating_sub(used_w);
            if rem > 0 {
                bounded_line1.push(Span::styled(
                    truncate_display_width(span.content.as_ref(), rem),
                    span.style,
                ));
            }
            break;
        }
    }

    let hints: &[&str] = match (single_pane, pane) {
        (true, FindingsPane::Detail) => &["Esc:List", "S:Send", "d:Dismiss", "j/k:Scroll"],
        (true, FindingsPane::List) => &["Enter:Open", "S:Send", "d:Dismiss", "h:Hidden", "c:Clear"],
        (false, _) => &[
            "Tab:Pane",
            "S:Send Queue",
            "d:Dismiss",
            "h:Hidden",
            "c:Clear",
        ],
    };
    if area.height == 1 {
        let rem = max_w.saturating_sub(used_w + 1);
        if rem >= 6 {
            let joined = join_fitting_hints(hints, "  ", rem);
            if !joined.is_empty() {
                bounded_line1.push(Span::raw(" "));
                bounded_line1.push(Span::styled(joined, muted_style()));
            }
        }
        frame.render_widget(
            Paragraph::new(Line::from(bounded_line1)).style(Style::new().bg(BG_PANEL)),
            area,
        );
        return;
    }

    let joined_hints = join_fitting_hints(hints, "  ", max_w.saturating_sub(1));
    let line2 = Line::from(Span::styled(format!(" {joined_hints}"), muted_style()));
    frame.render_widget(
        Paragraph::new(vec![Line::from(bounded_line1), line2]).style(Style::new().bg(BG_PANEL)),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finding_content_hash_changes_when_audit_sent_or_notes_flip() {
        let mut finding = ReviewFinding {
            id: 1,
            node_key: "general".to_string(),
            verification_status: FindingVerificationStatus::Verified,
            human_decision: ReviewFindingHumanDecision::Approved,
            ..Default::default()
        };
        let base = finding_content_hash(&finding, false);
        assert_ne!(base, finding_content_hash(&finding, true));
        finding.verifier_note = "Confirmed at src/lib.rs:10".to_string();
        assert_ne!(base, finding_content_hash(&finding, false));
        let with_ver = finding_content_hash(&finding, false);
        finding.dispute_note = "Test proves lock is released".to_string();
        assert_ne!(with_ver, finding_content_hash(&finding, false));
    }
}
