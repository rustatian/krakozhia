use std::io;
use std::process::ExitCode;

use krakozhia::{RunEnv, run};

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let env_url = std::env::var("KRAKOZHIA_URL").ok();
    let mut stdout = io::stdout();
    let mut stderr = io::stderr();
    let mut env = RunEnv {
        env_url: env_url.as_deref(),
        config_path: None,
        stdout: &mut stdout,
        stderr: &mut stderr,
    };
    match run(&args, &mut env).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let _ = writeln!(env.stderr, "error: {err}");
            ExitCode::FAILURE
        }
    }
}
