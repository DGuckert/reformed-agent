//! Thin binary entrypoint: parses CLI flags before Tauri initializes GTK or WebView2.

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use reformed_desktop_tauri::LaunchPlan;
use reformed_desktop_tauri::ipc;
use reformed_desktop_tauri::prepare_launch;

fn main() -> ExitCode {
    let env_home = env::var_os("HERMES_HOME");
    let fallback_home = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from);

    let args: Vec<_> = env::args_os().collect();
    let (state, _lock) = match prepare_launch(&args, env_home, fallback_home) {
        Ok(LaunchPlan::DisplayAndExit(output)) => {
            print!("{output}");
            return ExitCode::SUCCESS;
        }
        Ok(LaunchPlan::Launch { state, lock }) => (state, lock),
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::from(err.exit_code());
        }
    };

    let result =
        ipc::configure_builder(tauri::Builder::default(), state).run(tauri::generate_context!());
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("Couldn't open the window: {err}");
            ExitCode::FAILURE
        }
    }
}
