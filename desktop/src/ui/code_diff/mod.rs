mod highlight;
mod model;
mod state;
mod unified_fallback;
mod view;

pub use model::{
    BuiltDiff, DiffAnnotation, DiffChangeIndicator, DiffDecoration, DiffDocument, DiffFileStatus,
    DiffGutterMarker, DiffHoverHighlight, DiffLine, DiffLineKind, DiffLinePosition, DiffLineRange,
    DiffMode, DiffSegment, DiffSide, InlineSpan, SourceLineRef, build_diff_from_compare,
    build_diff_from_review, build_diff_from_tutorial, build_excerpt_file_for_tutorial,
    build_full_file_for_tutorial, extract_tutorial_code_snippet, normalize_language,
};
pub use state::DiffState;
pub use view::{CODE_DIFF_CONTEXT, Diff};
