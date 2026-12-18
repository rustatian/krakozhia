use std::collections::BTreeSet;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::notification::NotificationType;
use gpui_component::{ActiveTheme as _, Disableable as _, IconName, Sizable as _, h_flex, v_flex};

use crate::api::{
    GrpcClient, ListReviewsFilter, ReviewSummary, is_blocking_audit_status, relative_time_label,
};
use crate::pb;
use crate::theme::GruvboxPalette;
use crate::ui::push_toast;

use super::badges::{
    audit_status_style, can_approve_summary, now_unix_secs, review_status_style, status_pill,
    tone_pill,
};

const INBOX_FETCH_LIMIT: i32 = 200;

/// Events emitted from `ReviewsInboxView` to `AppShell`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewsInboxEvent {
    OpenReview { id: String },
}

/// Status filter choices mirroring the web Reviews inbox filter bar.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum InboxStatusFilter {
    #[default]
    Active,
    All,
    Open,
    ChangesRequested,
    Approved,
    Archived,
    Draft,
}

struct StatusFilterQuery {
    all_statuses: bool,
    status: pb::ReviewStatus,
}

impl InboxStatusFilter {
    const ALL_OPTIONS: [Self; 7] = [
        Self::Active,
        Self::All,
        Self::Open,
        Self::ChangesRequested,
        Self::Approved,
        Self::Archived,
        Self::Draft,
    ];

    /// Human-readable label shown inside the status dropdown button and menu.
    pub fn label(self) -> &'static str {
        match self {
            Self::Active => "Active (non-archived)",
            Self::All => "All statuses",
            Self::Open => "open",
            Self::ChangesRequested => "changes_requested",
            Self::Approved => "approved",
            Self::Archived => "archived",
            Self::Draft => "draft",
        }
    }

    fn to_query(self) -> StatusFilterQuery {
        match self {
            Self::Active => StatusFilterQuery {
                all_statuses: false,
                status: pb::ReviewStatus::Unspecified,
            },
            Self::All => StatusFilterQuery {
                all_statuses: true,
                status: pb::ReviewStatus::Unspecified,
            },
            Self::Open => StatusFilterQuery {
                all_statuses: false,
                status: pb::ReviewStatus::Open,
            },
            Self::ChangesRequested => StatusFilterQuery {
                all_statuses: false,
                status: pb::ReviewStatus::ChangesRequested,
            },
            Self::Approved => StatusFilterQuery {
                all_statuses: false,
                status: pb::ReviewStatus::Approved,
            },
            Self::Archived => StatusFilterQuery {
                all_statuses: false,
                status: pb::ReviewStatus::Archived,
            },
            Self::Draft => StatusFilterQuery {
                all_statuses: false,
                status: pb::ReviewStatus::Draft,
            },
        }
    }
}

/// Interactive code reviews inbox view backed by `ReviewService.ListReviews`.
pub struct ReviewsInboxView {
    pub(crate) project_filter: String,
    pub(crate) project_filter_input: Entity<InputState>,
    pub(crate) status_filter: InboxStatusFilter,
    pub(crate) reviews: Vec<ReviewSummary>,
    known_projects: BTreeSet<String>,
    pub(crate) loading: bool,
    pub(crate) error: Option<String>,
    pub(super) busy: bool,
    connected: bool,
    load_task: Option<Task<()>>,
    action_task: Option<Task<()>>,
    load_generation: u64,
    connection_generation: u64,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ReviewsInboxEvent> for ReviewsInboxView {}

impl ReviewsInboxView {
    /// Initializes the reviews inbox view and fetches reviews when connected.
    pub fn new(connected: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let project_filter_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Project slug...")
                .clean_on_escape()
        });
        let filter_sub = cx.subscribe(&project_filter_input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.apply_project_input(cx);
            }
        });
        let mut view = Self {
            project_filter: String::new(),
            project_filter_input,
            status_filter: InboxStatusFilter::Active,
            reviews: Vec::new(),
            known_projects: BTreeSet::new(),
            loading: false,
            error: None,
            busy: false,
            connected,
            load_task: None,
            action_task: None,
            load_generation: 0,
            connection_generation: 0,
            _subscriptions: vec![filter_sub],
        };
        if connected {
            view.reload(cx);
        }
        view
    }

    /// Updates connection availability and resets cached review rows when switching endpoints.
    pub fn reset_for_connection(&mut self, connected: bool, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.connection_generation = self.connection_generation.wrapping_add(1);
        self.load_task = None;
        self.action_task = None;
        self.busy = false;
        self.connected = connected;
        self.reviews.clear();
        self.known_projects.clear();
        self.error = None;
        self.loading = false;
        if connected {
            self.reload(cx);
        } else {
            cx.notify();
        }
    }

    /// Clears the project slug filter and input text before switching to another server endpoint.
    pub(crate) fn clear_project_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.project_filter.clear();
        self.project_filter_input
            .update(cx, |input, cx| input.set_value("", window, cx));
    }

    /// Refreshes the inbox after connection recovery when rows are empty or an error is shown.
    pub(crate) fn reload_if_needed_on_recovery(&mut self, cx: &mut Context<Self>) {
        self.connected = true;
        if !self.loading && (self.error.is_some() || self.reviews.is_empty()) {
            self.reload(cx);
        }
    }

    /// Synchronizes connection state without dropping existing rows unless newly connected.
    pub fn set_connected(&mut self, connected: bool, cx: &mut Context<Self>) {
        let was_connected = self.connected;
        self.connected = connected;
        if connected && !was_connected && self.reviews.is_empty() && !self.loading {
            self.reload(cx);
        } else if !connected && was_connected {
            self.load_generation = self.load_generation.wrapping_add(1);
            self.connection_generation = self.connection_generation.wrapping_add(1);
            self.load_task = None;
            self.action_task = None;
            self.busy = false;
            self.loading = false;
            cx.notify();
        }
    }

    /// Updates the project slug filter and refreshes the review list.
    pub fn set_project_filter(&mut self, project: String, cx: &mut Context<Self>) {
        let next = project.trim().to_string();
        if self.project_filter == next {
            return;
        }
        self.project_filter = next;
        self.reload(cx);
    }

    fn set_project_filter_with_input(
        &mut self,
        project: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = project.trim().to_string();
        self.project_filter_input
            .update(cx, |input, cx| input.set_value(next.clone(), window, cx));
        self.set_project_filter(next, cx);
    }

    pub(super) fn apply_project_input(&mut self, cx: &mut Context<Self>) {
        let next = self
            .project_filter_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        self.set_project_filter(next, cx);
    }

    /// Updates the review status filter and refreshes the review list.
    pub fn set_status_filter(&mut self, status: InboxStatusFilter, cx: &mut Context<Self>) {
        if self.status_filter == status {
            return;
        }
        self.status_filter = status;
        self.reload(cx);
    }

    /// Reloads reviews from `ReviewService.ListReviews` using active filters.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
        let generation = self.load_generation;
        if !self.connected {
            self.loading = false;
            self.load_task = None;
            cx.notify();
            return;
        }

        let query = self.status_filter.to_query();
        let filter = ListReviewsFilter {
            project: self.project_filter.clone(),
            status: query.status,
            all_statuses: query.all_statuses,
            limit: INBOX_FETCH_LIMIT,
        };
        let call = cx.global::<GrpcClient>().list_reviews(filter);
        self.loading = true;
        self.error = None;
        cx.notify();

        self.load_task = Some(cx.spawn(async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update(cx, |this, cx| {
                if this.load_generation != generation {
                    return;
                }
                this.loading = false;
                this.load_task = None;
                match outcome {
                    Ok(rows) => {
                        for row in &rows {
                            let proj = row.review.project.trim();
                            if !proj.is_empty() {
                                this.known_projects.insert(proj.to_string());
                            }
                        }
                        this.reviews = rows;
                        this.error = None;
                    }
                    Err(err) => {
                        this.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Updates the status of one review row via `ReviewService.UpdateReviewStatus`.
    pub fn update_row_status(
        &mut self,
        review_id: String,
        status: pb::ReviewStatus,
        expected_revision: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let generation = self.connection_generation;
        let call =
            cx.global::<GrpcClient>()
                .update_review_status(review_id, status, expected_revision);
        self.busy = true;
        cx.notify();

        self.action_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.action_task = None;
                if this.connection_generation != generation {
                    cx.notify();
                    return;
                }
                match outcome {
                    Ok(_) => {
                        this.reload(cx);
                    }
                    Err(err) => {
                        push_toast(
                            window,
                            NotificationType::Error,
                            format!("Review status update failed: {err}"),
                            cx,
                        );
                        cx.notify();
                    }
                }
            });
        }));
    }

    fn project_options(&self) -> Vec<String> {
        let mut projects = self.known_projects.clone();
        if !self.project_filter.trim().is_empty() {
            projects.insert(self.project_filter.trim().to_string());
        }
        projects.into_iter().collect()
    }
}

impl Render for ReviewsInboxView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = GruvboxPalette::for_mode(cx.theme().mode);
        let now = now_unix_secs();
        let inbox_entity = cx.entity();
        let project_options = self.project_options();
        let active_project = self.project_filter.clone();
        let menu_project = active_project.clone();
        let active_status = self.status_filter;
        let project_label = if active_project.is_empty() {
            "All projects".to_string()
        } else {
            format!("Project: {active_project}")
        };

        let header = h_flex()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap_3()
            .child(
                v_flex()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_xl()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.fg)
                            .child("Code Reviews"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.fg_muted)
                            .child("Pre-push reviews, multi-agent audits, and approved fix queues"),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        Button::new("reviews-project-filter")
                            .outline()
                            .small()
                            .label(project_label)
                            .dropdown_menu(move |mut menu, _, _| {
                                let entity = inbox_entity.clone();
                                let current_proj = menu_project.clone();
                                menu = menu.item(
                                    PopupMenuItem::new("All projects")
                                        .checked(current_proj.is_empty())
                                        .on_click(move |_, window, cx| {
                                            entity.update(cx, |this, cx| {
                                                this.set_project_filter_with_input(
                                                    String::new(),
                                                    window,
                                                    cx,
                                                );
                                            });
                                        }),
                                );
                                for proj in &project_options {
                                    let proj_val = proj.clone();
                                    let is_selected = current_proj == proj_val;
                                    let entity = inbox_entity.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(proj.clone())
                                            .checked(is_selected)
                                            .on_click(move |_, window, cx| {
                                                entity.update(cx, |this, cx| {
                                                    this.set_project_filter_with_input(
                                                        proj_val.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            }),
                                    );
                                }
                                menu
                            }),
                    )
                    .child(
                        div()
                            .w(px(170.))
                            .child(Input::new(&self.project_filter_input).small()),
                    )
                    .child(
                        Button::new("reviews-project-apply")
                            .outline()
                            .small()
                            .label("Apply")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.apply_project_input(cx);
                            })),
                    )
                    .when(!active_project.is_empty(), |el| {
                        el.child(
                            Button::new("reviews-project-clear")
                                .ghost()
                                .small()
                                .label("Clear")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.set_project_filter_with_input(String::new(), window, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("reviews-status-filter")
                            .outline()
                            .small()
                            .label(format!("Status: {}", active_status.label()))
                            .dropdown_menu({
                                let inbox_entity = cx.entity();
                                move |mut menu, _, _| {
                                    for option in InboxStatusFilter::ALL_OPTIONS {
                                        let entity = inbox_entity.clone();
                                        menu = menu.item(
                                            PopupMenuItem::new(option.label())
                                                .checked(option == active_status)
                                                .on_click(move |_, _, cx| {
                                                    entity.update(cx, |this, cx| {
                                                        this.set_status_filter(option, cx);
                                                    });
                                                }),
                                        );
                                    }
                                    menu
                                }
                            }),
                    )
                    .child(
                        Button::new("reviews-refresh")
                            .outline()
                            .small()
                            .icon(IconName::RefreshCw)
                            .label(if self.loading {
                                "Loading..."
                            } else {
                                "Refresh"
                            })
                            .disabled(self.loading || !self.connected)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.reload(cx);
                            })),
                    ),
            );

        let body = if !self.connected && self.reviews.is_empty() {
            v_flex()
                .p(px(20.))
                .rounded(px(8.))
                .bg(palette.surface)
                .border_1()
                .border_color(palette.border)
                .gap(px(6.))
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(palette.fg)
                        .child("Connect to a server in Settings to load reviews."),
                )
                .into_any_element()
        } else if let Some(err) = &self.error {
            v_flex()
                .p(px(16.))
                .rounded(px(8.))
                .bg(palette.danger_bg)
                .border_1()
                .border_color(palette.danger_border)
                .gap(px(8.))
                .child(
                    div()
                        .text_sm()
                        .text_color(palette.danger)
                        .child(err.clone()),
                )
                .child(
                    h_flex().child(
                        Button::new("reviews-error-retry")
                            .outline()
                            .small()
                            .label("Retry")
                            .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                    ),
                )
                .into_any_element()
        } else if self.reviews.is_empty() && !self.loading {
            v_flex()
                .p(px(24.))
                .rounded(px(10.))
                .bg(palette.surface)
                .border_1()
                .border_color(palette.border)
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(palette.fg)
                        .child("No code reviews found"),
                )
                .child(
                    div()
                        .px(px(10.))
                        .py(px(4.))
                        .rounded(px(6.))
                        .bg(palette.surface_2)
                        .border_1()
                        .border_color(palette.border)
                        .font_family("OpenMono")
                        .text_xs()
                        .text_color(palette.fg_muted)
                        .child("krakozhia review push --base main"),
                )
                .into_any_element()
        } else {
            let mut list = v_flex().gap(px(8.));
            for summary in &self.reviews {
                let review_id = summary.review.id.clone();
                let current_rev = summary.review.current_revision;
                let busy = self.busy;
                let show_approve = can_approve_summary(summary);
                let is_archived = summary.review.status == pb::ReviewStatus::Archived;
                let rev_style = review_status_style(summary.review.status, palette);

                let audit_cell = if let Some(audit) = &summary.audit_summary {
                    let st = audit_status_style(audit.status, palette);
                    h_flex()
                        .items_center()
                        .gap(px(6.))
                        .child(status_pill(st.label, st))
                        .when(audit.confirmed_count > 0, |el| {
                            el.child(tone_pill(
                                format!("{} confirmed", audit.confirmed_count),
                                palette.warn_bg,
                                palette.warn_border,
                                palette.warn,
                            ))
                        })
                        .when(is_blocking_audit_status(audit.status), |el| {
                            el.child(div().text_xs().text_color(palette.ai).child(format!(
                                "{}/{}",
                                audit.done_reviewers, audit.total_reviewers
                            )))
                        })
                        .into_any_element()
                } else {
                    div()
                        .text_xs()
                        .text_color(palette.fg_muted)
                        .child("-")
                        .into_any_element()
                };

                list =
                    list.child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap(px(12.))
                            .px(px(14.))
                            .py(px(12.))
                            .rounded(px(8.))
                            .bg(palette.surface)
                            .border_1()
                            .border_color(palette.border)
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(4.))
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap(px(8.))
                                            .child(
                                                Button::new(SharedString::from(format!(
                                                    "inbox-open-{review_id}"
                                                )))
                                                .link()
                                                .small()
                                                .label(summary.review.title.clone())
                                                .on_click({
                                                    let id = review_id.clone();
                                                    cx.listener(move |_, _, _, cx| {
                                                        cx.emit(ReviewsInboxEvent::OpenReview {
                                                            id: id.clone(),
                                                        });
                                                    })
                                                }),
                                            )
                                            .child(tone_pill(
                                                summary.review.project.clone(),
                                                palette.surface_2,
                                                palette.border,
                                                palette.fg_muted,
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_family("OpenMono")
                                            .text_color(palette.fg_muted)
                                            .truncate()
                                            .child(format!(
                                                "{} <- {} · r{}",
                                                summary.review.branch,
                                                summary.review.base_ref,
                                                summary.review.current_revision
                                            )),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(10.))
                                    .flex_wrap()
                                    .child(status_pill(rev_style.label, rev_style))
                                    .when(summary.open_comment_count > 0, |el| {
                                        el.child(tone_pill(
                                            format!("{} open", summary.open_comment_count),
                                            palette.warn_bg,
                                            palette.warn_border,
                                            palette.warn,
                                        ))
                                    })
                                    .child(audit_cell)
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_family("OpenMono")
                                            .text_color(palette.fg_muted)
                                            .child(format!(
                                                "+{} -{} ({}f)",
                                                summary.added_lines,
                                                summary.deleted_lines,
                                                summary.file_count
                                            )),
                                    )
                                    .child(
                                        div()
                                            .w(px(72.))
                                            .text_xs()
                                            .text_color(palette.fg_subtle)
                                            .child(relative_time_label(
                                                summary.review.updated_at,
                                                now,
                                            )),
                                    )
                                    .when(show_approve, |el| {
                                        let id = review_id.clone();
                                        el.child(
                                            Button::new(SharedString::from(format!(
                                                "inbox-approve-{review_id}"
                                            )))
                                            .success()
                                            .xsmall()
                                            .label("Approve")
                                            .disabled(busy)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.update_row_status(
                                                    id.clone(),
                                                    pb::ReviewStatus::Approved,
                                                    current_rev,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                        )
                                    })
                                    .when(!is_archived, |el| {
                                        let id = review_id.clone();
                                        el.child(
                                            Button::new(SharedString::from(format!(
                                                "inbox-archive-{review_id}"
                                            )))
                                            .outline()
                                            .xsmall()
                                            .label("Archive")
                                            .disabled(busy)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.update_row_status(
                                                    id.clone(),
                                                    pb::ReviewStatus::Archived,
                                                    current_rev,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                        )
                                    })
                                    .when(is_archived, |el| {
                                        let id = review_id.clone();
                                        el.child(
                                            Button::new(SharedString::from(format!(
                                                "inbox-reopen-{review_id}"
                                            )))
                                            .outline()
                                            .xsmall()
                                            .label("Reopen")
                                            .disabled(busy)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.update_row_status(
                                                    id.clone(),
                                                    pb::ReviewStatus::Open,
                                                    current_rev,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                        )
                                    }),
                            ),
                    );
            }
            list.into_any_element()
        };

        div()
            .id("reviews-inbox-scroll")
            .size_full()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(24.))
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(1200.))
                    .gap(px(16.))
                    .child(header)
                    .child(body),
            )
    }
}
