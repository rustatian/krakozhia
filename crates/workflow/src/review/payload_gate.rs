//! Lossless Temporal payload size gates alerting operators before payloads reach 2 MiB.

use std::io;

use serde::Serialize;

/// Soft warning threshold before payloads reach Temporal's 2 MiB limit (1.00 MiB).
pub(crate) const PAYLOAD_WARN_BYTES: usize = 1024 * 1024;
/// Hard lossless gate keeping single Temporal activity payloads under Temporal's 2 MiB limit (1.50 MiB).
pub(crate) const MAX_PAYLOAD_GATE_BYTES: usize = 3 * 512 * 1024;

/// Controls whether exceeding the 1.50 MiB gate skips an activity or only records a warning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GateAction {
    WarnOnly,
    SkipActivity,
}

/// Deterministic size-gate result for one Temporal payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PayloadGate {
    Ok,
    Warn(String),
    Exceeded(String),
}

struct ByteCounter(usize);

impl io::Write for ByteCounter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 = self.0.saturating_add(buf.len());
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Returns the deterministic serialized JSON byte length of `value`, or `None` on serialization error.
pub(crate) fn serialized_json_bytes<T: Serialize>(value: &T) -> Option<usize> {
    let mut counter = ByteCounter(0);
    serde_json::to_writer(&mut counter, value)
        .ok()
        .map(|()| counter.0)
}

/// Formats `bytes` as MiB rounded up to 0.01 MiB using integer arithmetic for deterministic replay.
pub(crate) fn format_mib(bytes: usize) -> String {
    const MIB: u64 = 1024 * 1024;
    let hundredths = (bytes as u64).saturating_mul(100).div_ceil(MIB);
    format!("{}.{:02} MiB", hundredths / 100, hundredths % 100)
}

/// Evaluates `value` against the 1.00 MiB soft warning and 1.50 MiB hard gate without mutating data.
pub(crate) fn check_payload_gate<T: Serialize>(
    label: &str,
    value: &T,
    action: GateAction,
) -> PayloadGate {
    match serialized_json_bytes(value) {
        None => {
            let msg = match action {
                GateAction::WarnOnly => format!(
                    "{label} payload size could not be measured. Move large payloads to RustFS."
                ),
                GateAction::SkipActivity => format!(
                    "{label} skipped: failed to measure payload size. Move large payloads to RustFS."
                ),
            };
            PayloadGate::Exceeded(msg)
        }
        Some(bytes) if bytes > MAX_PAYLOAD_GATE_BYTES => {
            let size = format_mib(bytes);
            let msg = match action {
                GateAction::WarnOnly => {
                    format!(
                        "{label} ({size}) exceeds 1.50 MiB gate. Move large payloads to RustFS."
                    )
                }
                GateAction::SkipActivity => format!(
                    "{label} skipped: payload {size} exceeds 1.50 MiB gate. Move large payloads to RustFS."
                ),
            };
            PayloadGate::Exceeded(msg)
        }
        Some(bytes) if bytes >= PAYLOAD_WARN_BYTES => PayloadGate::Warn(format!(
            "{label} payload ({}) approaches the 2.00 MiB Temporal limit. Plan RustFS offload.",
            format_mib(bytes)
        )),
        Some(_) => PayloadGate::Ok,
    }
}
