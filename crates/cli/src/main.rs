use std::io::{self, Write};
use std::process::ExitCode;

use krakozhia::{RunEnv, run};

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let temporal_address = std::env::var("KRAKOZHIA_TEMPORAL_ADDRESS").ok();
    let temporal_namespace = std::env::var("KRAKOZHIA_TEMPORAL_NAMESPACE").ok();
    let temporal_task_queue = std::env::var("KRAKOZHIA_TEMPORAL_TASK_QUEUE").ok();
    let s3_endpoint = std::env::var("KRAKOZHIA_S3_ENDPOINT").ok();
    let mut stdout = io::stdout();
    let mut stderr = io::stderr();
    let mut env = RunEnv {
        temporal_address: temporal_address.as_deref(),
        temporal_namespace: temporal_namespace.as_deref(),
        temporal_task_queue: temporal_task_queue.as_deref(),
        s3_endpoint: s3_endpoint.as_deref(),
        stdout: &mut stdout,
        stderr: &mut stderr,
    };
    match run(&args, &mut env).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let _ = writeln!(io::stderr(), "error: {err}");
            ExitCode::FAILURE
        }
    }
}
