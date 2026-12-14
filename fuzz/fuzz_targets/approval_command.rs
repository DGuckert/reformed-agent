#![no_main]
//! Command-approval pattern and authority-guard fuzz target.

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let command = String::from_utf8_lossy(data);
    let _ = hermes_tools::approval::detect_dangerous_command(&command);
    let _ = hermes_tools::approval::check_all_command_guards(&command, "local");
    let _ = hermes_tools::approval::detect_ship_code_command(&command);
    let _ = hermes_tools::approval::detect_windows_dangerous_command(&command);
});
