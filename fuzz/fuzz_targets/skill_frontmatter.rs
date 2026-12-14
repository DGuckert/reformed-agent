#![no_main]
//! Skill SKILL.md frontmatter and admission policy parser fuzz target.

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let raw = String::from_utf8_lossy(data);
    let _ = hermes_agent::skill_orchestrator::parse_frontmatter(&raw);
    let _ = hermes_skills::admission::parse_skill_admission_policy(&raw);
});
