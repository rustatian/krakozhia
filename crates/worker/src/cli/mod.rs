//! CLI argument builders, stream parsers, failure classification, and subprocess runner.

pub mod args;
pub mod classify;
pub mod stream;
pub mod subprocess;

pub use self::args::{
    ReviewerRunOptions, build_reviewer_command_args, ensure_codex_effort_profile_async,
    normalize_agent_kind,
};
pub use self::classify::{CliFailureHints, classify_cli_failure_hints};
pub use self::stream::{
    AgyStreamParser, CodexStreamParser, ParsedStreamResult, StreamLineParser,
    decode_structured_json,
};
pub use self::subprocess::{
    MAX_REVIEWER_JSONL_LINE_BYTES, MAX_REVIEWER_STDERR_BYTES, ReviewerCliResult, RunnerError,
    run_reviewer_cli,
};
