fn is_fork_bomb(command: &str) -> bool {
    hardline_reason(command, false) == Some("fork bomb")
}

#[test]
fn launcher_options_keep_the_program_and_its_operands() {
    for launcher in ["nice", "nice -n 4", "timeout 2", "timeout -s TERM 2"] {
        let ask = |args: &str| {
            pipe_shell::command_lines::command_lines(&format!("{launcher} {args}"))
                .unwrap()
                .ask
        };
        assert_eq!(ask("format report.txt"), None, "{launcher}");
        assert_eq!(ask("format X:"), Some("disk formatting"), "{launcher}");
    }
}

#[test]
fn posix_crlf_retains_the_second_command() {
    let parsed = pipe_shell::command_lines::command_lines("echo ok \\\r\nprintf next").unwrap();
    assert!(parsed.lines.iter().any(|line| line == "printf next"));
}

#[test]
fn disk_format_targets_are_checked_as_words() {
    for inert in [
        "format 1:",
        "format CC",
        "format plain.txt",
        "format /etc/hosts",
        "nvme list /dev/example",
        "cmd /c echo C:",
        "echo format D:",
        "echo a#b # format D:\nnext",
        "echo ok;# format D:\nnext",
        "echo a\\\rb",
        "echo \"$( (foo) bar)\"",
        "echo \"`# c` ok\"",
    ] {
        assert_eq!(
            check_approval(inert),
            ApprovalDecision::Approved,
            "{inert:?}"
        );
    }
    // The Windows parser may independently ask about ambiguous quoting.
    for text in [
        r#"echo "note \" format D:""#,
        r"echo \; format D:",
        "echo \"a\\\"b\\\\c\" \"two words\" 'd e'",
        r"format 'C:\'",
        "cmd /x format C:",
    ] {
        let read = pipe_shell::command_lines::command_lines(text).unwrap();
        assert_eq!(read.ask, None, "{text:?}");
    }
    for command in [
        r"format C:\",
        "format /DEV/example",
        "cmd.exe /k format C:",
        "format /dev/example",
        "format.com /dev/example",
        "for\\\nmat C:",
        "  mkfs test.img",
        "echo ok\n  mkfs.ext4 test.img",
        "format /d\\ev/example",
        "nvme format ./fixture",
        "echo \"$(format 'C:')\"",
        "env format D\\:",
        "format-volume",
        r"format \\?\Volume{fixture}\",
        "pwsh -Command 'Format-Volume'",
        "powershell.exe -c \"Format-Volume\"",
    ] {
        assert_eq!(
            check_approval(command),
            ApprovalDecision::RequiresConfirmation,
            "{command:?}"
        );
        assert!(detect_dangerous_command(command).is_some(), "{command:?}");
    }
}

#[test]
fn structural_checks_distinguish_data_from_commands() {
    // Definitions only. Never run these strings in a shell.
    let definition = ":(){ :|:& }";
    for text in [
        definition.replace('|', "|\n"),
        format!("if true; then {definition}; fi"),
        definition.replace("{ ", "{ { true; }; "),
        format!("eval '{definition}'"),
    ] {
        assert!(is_fork_bomb(&text), "{text:?}");
        assert_eq!(check_approval(&text), ApprovalDecision::Denied);
    }
    let data = format!("cat <<'DATA'\n{definition}\nDATA\n");
    assert!(!is_fork_bomb(&data));
    assert_eq!(check_approval(&data), ApprovalDecision::Approved);
    assert!(!is_fork_bomb("echo then :(){ :|:& }"));
    assert!(!is_fork_bomb(":(){ { true; }; }; :|:"));
}

#[test]
fn unreadable_nesting_is_denied_before_confirmation() {
    let text = format!("echo {}word{}", "\"$(".repeat(70), ")\"".repeat(70));
    assert_eq!(check_approval(&text), ApprovalDecision::Denied);
    assert!(hardline_reason(&text, false).is_some_and(|reason| reason.contains("nested")));
}

#[test]
fn colon_redirects_allow_output_sinks_only() {
    for sink in ["/dev/null", "/dev/stdout", "/dev/stderr"] {
        assert_eq!(
            check_approval(&format!("echo note: > {sink}")),
            ApprovalDecision::Approved
        );
    }
    for target in ["/dev/mapper/fixture", "/dev/unknown-fixture"] {
        assert_eq!(
            check_approval(&format!(": > '{target}'")),
            ApprovalDecision::Denied
        );
    }
}

#[test]
fn fork_bomb_tokeniser_handles_escapes_nesting_process_sub_and_boundaries() {
    // Escaped double-quote inside double quotes keeps the payload inert (kills '\\' arm & '!').
    assert!(!is_fork_bomb("echo \"\\\"; :(){ :|:& };:\""));
    // Line continuation before $(...) inside double quotes must not consume '$'.
    assert!(is_fork_bomb("echo \"\\\n$(:(){ :|:& };:)\""));
    // Nested parentheses inside $(...) both before and around a fork bomb, plus top-level parens.
    assert!(is_fork_bomb("echo \"$( (true) ; :(){ :|:& };: )\""));
    assert!(is_fork_bomb("echo \"$( (true) )\" ; :(){ :|:& };:"));
    assert!(is_fork_bomb("(true) ; :(){ :|:& };:"));
    // Double-quoted backticks with leading text before fork bomb (kills stop_at == -> !=).
    assert!(is_fork_bomb("echo \"`echo ok; :(){ :|:& };:`\""));
    // Process substitution <(...) triggers, plain redirection < does not.
    assert!(is_fork_bomb("cat <(:(){ :|:& };:)"));
    assert!(!is_fork_bomb("echo a < b"));
    // Backtick comments terminate at closing backtick or newline.
    assert!(is_fork_bomb("echo ` # c` ; :(){ :|:& };:"));
    assert!(!is_fork_bomb("echo ` # c` ; echo ok"));
    assert!(is_fork_bomb("echo `# c\n:(){ :|:& };:`"));
    // Non-command-position colon, malformed header, or non-recursive body must not match.
    assert!(!is_fork_bomb("echo \"$\\(:(){ :|:& };:)\""));
    assert!(!is_fork_bomb("echo :(){ :|:& };:"));
    assert!(!is_fork_bomb(":(x { :|:& };:"));
    assert!(!is_fork_bomb(":() echo ok"));
    assert!(!is_fork_bomb(":(){ :|:&"));
    assert!(!is_fork_bomb(":(){ echo :|:& };:"));
    assert!(!is_fork_bomb(":(){ :|echo & };:"));
    // Commented fork bomb inside backticks must not leak out (kills 98:45 && -> || & 98:54 == -> !=).
    assert!(!is_fork_bomb("echo `# :(){ :|:& };:\nhello`"));
    // Process substitution attached to ':' keeps token as ':<' rather than ':' (kills 124:26 guard -> false).
    assert!(!is_fork_bomb(":(){ :|:<(echo x)& };:"));
    // Closing backtick inside double quotes must return to double-quoted mode (kills 145:18 & 145:52).
    assert!(!is_fork_bomb("echo \"`echo hi` :(){ :|:& };:\""));
    // Newline between () and { still matches, and trailing () without body does not.
    assert!(is_fork_bomb(":()\n{ :|:& };:"));
    assert!(!is_fork_bomb(":()\n"));
}
