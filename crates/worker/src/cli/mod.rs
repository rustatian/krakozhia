//! CLI argument builder, stream parser, failure classification, and subprocess runner.

mod args;
mod classify;
mod stream;
mod subprocess;

pub use self::args::ReviewerRunOptions;
pub(crate) use self::classify::{CliFailureKind, classify_cli_failure};
pub(crate) use self::stream::decode_structured_json;
pub use self::subprocess::{
    MAX_REVIEWER_JSONL_LINE_BYTES, ReviewerCliResult, RunnerError, run_reviewer_cli,
};
