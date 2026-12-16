#[test]
fn strip_quoted_handles_escapes_substitutions_comments_and_nested_parens() {
    // Double-quoted escaped quotes and plain variable vs command substitution.
    assert_eq!(strip_quoted("echo \"a\\\"b\" ok"), "echo    ok");
    assert_eq!(strip_quoted("echo \"$x\""), "echo   ");
    assert_eq!(strip_quoted("echo \"$(rm -rf /)\""), "echo  ;rm -rf /; ");
    // Nested parentheses inside $(...) must balance cleanly.
    assert_eq!(
        strip_quoted("echo \"$( (foo) bar)\""),
        "echo  ; (foo) bar; "
    );
    // Double-quoted backtick substitution with # comment terminated by closing backtick.
    assert_eq!(strip_quoted("echo \"`# c` ok\""), "echo  ;; ");
    assert_eq!(strip_quoted("echo \"`a` b\""), "echo  ;a; ");
    assert_eq!(strip_quoted("echo \"`# c\nrm`\""), "echo  ;\nrm; ");
    // Unquoted # comment at word start vs mid-word, plus newline termination.
    assert_eq!(strip_quoted("echo a#b # trailing\nnext"), "echo a#b \nnext");
    assert_eq!(strip_quoted("echo ok;# c\nnext"), "echo ok;\nnext");
    // Top-level parentheses must not trigger early return (kills paren_depth > 0 -> true).
    assert_eq!(strip_quoted("(foo) bar"), "(foo) bar");
    // Unquoted backslash escape and single quotes (escaped quote stays literal, kills '\\' arm).
    assert_eq!(strip_quoted("echo \\a 'b c' d"), "echo \\a   d");
    assert_eq!(strip_quoted("echo \\'rm -rf /\\'"), "echo \\'rm -rf /\\'");
    // Backtick inside a top-level # comment must not terminate strip_quoted early (kills == -> !=).
    assert_eq!(strip_quoted("echo # `x`\nrm -rf /"), "echo \nrm -rf /");
}

#[test]
fn disk_format_target_and_words_enforce_exact_boundaries() {
    assert!(is_disk_format_target("C:"));
    assert!(is_disk_format_target("\"d:\""));
    assert!(is_disk_format_target("/dev/sda"));
    assert!(is_disk_format_target("/DEV/nvme0n1"));
    assert!(!is_disk_format_target("1:"));
    assert!(!is_disk_format_target("CC"));
    assert!(!is_disk_format_target("C:\\"));
    assert!(!is_disk_format_target("/etc/hosts"));

    assert!(!is_disk_format_words(&[]));
    assert!(is_disk_format_words(&["format-volume"]));
    assert!(is_disk_format_words(&["format", "C:"]));
    assert!(!is_disk_format_words(&["format", "plain.txt"]));
    assert!(is_disk_format_words(&["nvme", "format", "/dev/nvme0n1"]));
    assert!(!is_disk_format_words(&["nvme", "list", "/dev/nvme0n1"]));
    assert!(is_disk_format_words(&["cmd", "/c", "format", "C:"]));
    assert!(is_disk_format_words(&["cmd.exe", "/k", "format", "C:"]));
    assert!(!is_disk_format_words(&["cmd", "/x", "format", "C:"]));
    assert!(!is_disk_format_words(&["cmd", "/c", "echo", "C:"]));
}

#[test]
fn split_shell_commands_preserves_quotes_escapes_and_separators() {
    let cmds = split_shell_commands(
        "echo \"a\\\"b\\\\c\" \"two words\" 'd e'; next & third | fourth\n(fifth) && C:\\Windows\\System32\\format.com a\\ b; for\\\nmat C:",
    );
    assert_eq!(
        cmds,
        vec![
            vec!["echo", "a\"b\\c", "two words", "d e"],
            vec!["next"],
            vec!["third"],
            vec!["fourth"],
            vec!["fifth"],
            vec!["C:\\Windows\\System32\\format.com", "a b"],
            vec!["format", "C:"],
        ]
    );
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
