//! Temporal workflow definitions for `ReviewWorkflow` and `AuditPassWorkflow`.

mod activities;
pub mod audit_pass;
pub mod review;

use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};

pub(crate) fn system_time_to_utc(raw: Option<SystemTime>) -> DateTime<Utc> {
    DateTime::<Utc>::from(raw.unwrap_or(UNIX_EPOCH))
}
