use ratatui::layout::Rect;

use crate::state::{DetailTab, InboxStatusFilter};

/// Returns true when `(col, row)` lies inside `rect`.
pub const fn rect_contains(rect: Rect, col: u16, row: u16) -> bool {
    rect.width > 0
        && rect.height > 0
        && col >= rect.x
        && col < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

/// Clips a single-row hit span starting at `(x, y)` to stay inside `container`.
pub(super) fn clipped_row_rect(container: Rect, x: u16, y: u16, width: u16) -> Option<Rect> {
    if width == 0 || container.width == 0 || container.height == 0 {
        return None;
    }
    let min_x = container.x;
    let max_x = container.x.saturating_add(container.width);
    let min_y = container.y;
    let max_y = container.y.saturating_add(container.height);
    if y < min_y || y >= max_y {
        return None;
    }
    let start_x = x.max(min_x);
    let end_x = x.saturating_add(width).min(max_x);
    let clipped_w = end_x.saturating_sub(start_x);
    if clipped_w == 0 {
        return None;
    }
    Some(Rect::new(start_x, y, clipped_w, 1))
}

/// Scrollable region recorded during rendering.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScrollRegion {
    pub area: Rect,
    pub max_scroll: usize,
}

/// Selectable list or table region recorded during rendering.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ListRegion {
    pub area: Rect,
    pub rows_area: Rect,
    pub scroll_offset: usize,
    pub total_items: usize,
}

impl ListRegion {
    /// Returns the item index rendered at `(col, row)`, or `None` outside visible rows.
    pub fn item_at(&self, col: u16, row: u16) -> Option<usize> {
        if !rect_contains(self.rows_area, col, row) {
            return None;
        }
        let idx = self
            .scroll_offset
            .saturating_add(usize::from(row - self.rows_area.y));
        (idx < self.total_items).then_some(idx)
    }
}

/// Hit region for one inbox status tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusTabHit {
    pub area: Rect,
    pub filter: InboxStatusFilter,
}

/// Hit region for one review detail tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DetailTabHit {
    pub area: Rect,
    pub tab: DetailTab,
}

/// Action triggered by clicking a findings summary pill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FindingsPillAction {
    ClearNodeFilter,
    SelectNode(String),
    ToggleHidden,
}

/// Hit region for one findings summary pill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindingsPillHit {
    pub area: Rect,
    pub action: FindingsPillAction,
}

/// Hit region for one graph node card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphNodeHit {
    pub area: Rect,
    pub node_index: usize,
}

/// Hit regions for the Inbox screen.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InboxLayout {
    pub status_tabs: Vec<StatusTabHit>,
    pub reviews_list: Option<ListRegion>,
    pub activity: Option<ScrollRegion>,
}

/// Hit regions for the review detail header.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DetailHeaderLayout {
    pub back_to_inbox: Option<Rect>,
    pub tabs: Vec<DetailTabHit>,
}

/// Hit regions for the `2:Findings` view.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FindingsLayout {
    pub pills: Vec<FindingsPillHit>,
    pub list: Option<ListRegion>,
    pub detail: Option<ScrollRegion>,
}

/// Hit regions for the `1:Graph` view.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphLayoutHits {
    pub canvas: Option<Rect>,
    pub nodes: Vec<GraphNodeHit>,
}

/// Hit regions for the active modal overlay.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModalLayout {
    pub popup: Option<Rect>,
    pub prompts_list: Option<ListRegion>,
    pub prompts_body: Option<ScrollRegion>,
    pub design_doc: Option<ScrollRegion>,
    pub revision_picker: Option<ListRegion>,
    pub submit_use_queued: Option<Rect>,
    pub submit_no_fixes: Option<Rect>,
}

/// Interactive hit-map returned by `ui::render` for mouse routing and scroll clamping.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UiLayout {
    pub inbox: InboxLayout,
    pub detail_header: DetailHeaderLayout,
    pub findings: FindingsLayout,
    pub graph: GraphLayoutHits,
    pub modal: ModalLayout,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_contains_checks_half_open_bounds_and_empty_rects() {
        let rect = Rect::new(4, 2, 5, 3);
        let cases = [
            (rect, 4, 2, true),
            (rect, 8, 4, true),
            (rect, 3, 2, false),
            (rect, 9, 2, false),
            (rect, 4, 1, false),
            (rect, 4, 5, false),
            (Rect::new(4, 2, 0, 3), 4, 2, false),
            (Rect::new(4, 2, 5, 0), 4, 2, false),
        ];
        for (target, col, row, expected) in cases {
            assert_eq!(
                rect_contains(target, col, row),
                expected,
                "rect={target:?} point=({col},{row})"
            );
        }
    }

    #[test]
    fn list_region_item_at_respects_scroll_bounds_and_empty_list() {
        let region = ListRegion {
            area: Rect::new(1, 5, 20, 6),
            rows_area: Rect::new(2, 6, 18, 4),
            scroll_offset: 3,
            total_items: 6,
        };
        assert_eq!(region.item_at(2, 6), Some(3));
        assert_eq!(region.item_at(19, 8), Some(5));
        assert_eq!(region.item_at(2, 9), None);
        assert_eq!(region.item_at(1, 6), None);
        assert_eq!(region.item_at(2, 5), None);

        let empty = ListRegion {
            area: Rect::new(1, 5, 20, 6),
            rows_area: Rect::default(),
            scroll_offset: 0,
            total_items: 0,
        };
        assert_eq!(empty.item_at(2, 6), None);
    }

    #[test]
    fn clipped_row_rect_clamps_to_container_bounds() {
        let container = Rect::new(2, 1, 10, 2);
        assert_eq!(
            clipped_row_rect(container, 1, 1, 5),
            Some(Rect::new(2, 1, 4, 1))
        );
        assert_eq!(
            clipped_row_rect(container, 9, 2, 6),
            Some(Rect::new(9, 2, 3, 1))
        );
        assert_eq!(clipped_row_rect(container, 12, 1, 3), None);
        assert_eq!(clipped_row_rect(container, 2, 3, 3), None);
    }
}
