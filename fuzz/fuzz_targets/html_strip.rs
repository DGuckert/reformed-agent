#![no_main]
//! HTML tag-stripper fuzz target.

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let html = String::from_utf8_lossy(data);
    let _ = hermes_tools::backends::web::fuzz_strip_html_tags(&html);
});
