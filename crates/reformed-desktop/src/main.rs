//! Argument parsing and window start-up; the window itself is in `ui`.

use std::process::ExitCode;

use clap::Parser;
use reformed_desktop::app::{self, DesktopApp, GatewayMode};
use reformed_desktop::{fonts, instance, ui};

#[derive(Parser)]
#[command(name = "reformed-desktop", version, about = "Reformed Agent Desktop")]
struct Cli {
    /// Draw one frame, report the graphics back end on stderr, then exit.
    #[arg(long, hide = true)]
    exit_after_first_frame: bool,
    /// Attach only to a shared gateway that is already running for this home; never start one.
    #[arg(long, conflicts_with = "private_engine")]
    attach_gateway: bool,
    /// Use a private engine that stops when the window closes, instead of the profile's shared
    /// gateway (which the app otherwise starts when none is running, and leaves running).
    #[arg(long)]
    private_engine: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let mode = match (cli.attach_gateway, cli.private_engine) {
        (true, _) => GatewayMode::AttachOnly,
        (_, true) => GatewayMode::Private,
        _ => GatewayMode::Shared,
    };
    // The agent's own selection, before the lock below can create the default
    // home; the app's gateways inherit the result.
    match hermes_config::select_home_at_start() {
        Ok(notice) => notice.into_iter().for_each(|notice| eprintln!("{notice}")),
        Err(refusal) => {
            eprintln!("{refusal}");
            return ExitCode::FAILURE;
        }
    }
    let home = hermes_config::hermes_home();
    let _lock = match instance::acquire(&home) {
        Ok(lock) => lock,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };
    let fonts = fonts::system_ui_fonts();
    if fonts.is_none() {
        eprintln!("{}", fonts::NO_FONT_MESSAGE);
    }
    let result = eframe::run_native(
        ui::TITLE,
        app::native_options(),
        Box::new(move |creation| {
            let app = DesktopApp::build_for_mode(
                &creation.egui_ctx,
                fonts,
                &home,
                mode,
                cli.exit_after_first_frame,
            );
            Ok(Box::new(app))
        }),
    );
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("Couldn't open the window: {err}");
            ExitCode::FAILURE
        }
    }
}
