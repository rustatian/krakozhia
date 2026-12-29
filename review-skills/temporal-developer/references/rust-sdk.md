# Temporal Rust SDK Review Traps (`temporalio-sdk` v1.x)

- `temporalio-sdk` is GA as of `v1.0.0` and requires Rust `1.92+` with edition `2024`.
- Macros: `#[workflow]` on the struct, `#[workflow_methods]` on the `impl`, `#[init]`, `#[run]`, `#[signal]`, `#[query]`, `#[update]`, `#[activities]` on the activity `impl`, and `#[activity]`.
- `temporalio-workflow` and `futures` must be listed as direct crate dependencies even when unnamed in user code because macro expansion references them.
- Tuple argument trap: `ctx.execute_activity()` expands a Rust tuple into separate payload arguments, whereas `client.start_workflow()` serializes a plain tuple as one composite JSON array. For multi-argument Workflows, require `temporalio_common::data_converters::MultiArgs2` (or matching arity).
- Input evolution: evolve inputs using one `serde` struct with `#[serde(default)]` on new fields. Flag changing an existing scalar input into a struct because older history payloads fail deserialization.
- Flag creating or using a Temporal Client inside Workflow code (allowed inside Activities only).
- Flag I/O, secrets, env access, `println!`, or external logging sinks inside `#[workflow_methods]` (`#[run]`, `#[signal]`, `#[query]`, `#[update]`).
- `OpenTelemetryPlugin` (Experimental; requires `experimental` and `opentelemetry` features): uses `_tracer-data` header, defaults `encode_client_headers(false)`, does not export spans during replay, and has no inbound Nexus handler interception.
- Worker heartbeat (`RuntimeOptions`): `heartbeat_interval` range is `1s` to `60s` (default `60s`; `None` disables); `disable_environment_info` omits host metadata.
- Standalone Activities are supported in Rust SDK `v1.0.0+` (requires Server `v1.32.0+`).
