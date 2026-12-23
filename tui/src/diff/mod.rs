pub mod highlight;
pub mod model;
pub mod unified;

pub use highlight::{HighlightedSegment, SyntaxHighlighter};
pub use model::{
    DiffDocument, DiffFileStatus, DiffLine, DiffLineKind, DiffLineSpan, DiffSegment, DisplayRow,
    FoldKey, MIN_FOLD_LINES, build_diff_from_compare, build_diff_from_review, build_folded_rows,
    normalize_language,
};
pub use unified::parse_unified_diff;
