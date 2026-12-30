//! Temporal workflow host for `ReviewWorkflow` and trusted KB review history sync.

mod activities;
pub mod audit_pass;
mod internal_http;
pub mod kb_sync;
pub mod lsp_sync;
pub mod review;

use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};

pub(crate) fn system_time_to_utc(raw: Option<SystemTime>) -> DateTime<Utc> {
    DateTime::<Utc>::from(raw.unwrap_or(UNIX_EPOCH))
}
