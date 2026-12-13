fn append_gateway_check(cli: &Cli, checks: &mut Vec<serde_json::Value>) {
    let pid_path = gateway_pid_path_for_cli(cli);
    let pid = read_gateway_pid(&pid_path);
    let live = pid.map_or(Ok(false), |pid| gateway_record_is_live(cli, pid));
    checks.push(gateway_pid_diagnostic(&pid_path, pid, live));
}

fn gateway_pid_diagnostic(
    pid_path: &Path,
    pid: Option<u32>,
    live: std::io::Result<bool>,
) -> serde_json::Value {
    println!(
        "  gateway pid... {}",
        match live {
            Ok(true) => "✓",
            Ok(false) => "(not running)",
            Err(_) => "(could not verify)",
        }
    );
    serde_json::json!({
        "name": "gateway_pid",
        "ok": matches!(live, Ok(true)),
        "verified": live.is_ok(),
        "pid": pid,
        "pid_path": pid_path.display().to_string()
    })
}

fn append_gateway_pid_debug(report: &mut String, cli: &Cli) {
    let pid_path = gateway_pid_path_for_cli(cli);
    if let Some(pid) = read_gateway_pid(&pid_path) {
        report.push_str(&format!(
            "- gateway_pid: {} (alive={})\n",
            pid,
            gateway_record_is_live(cli, pid)
                .map(|live| live.to_string())
                .unwrap_or_else(|_| "unknown".to_string())
        ));
    } else {
        report.push_str("- gateway_pid: none\n");
    }
}

fn check_gateway_pid_file(cli: &Cli, actions: &mut Vec<serde_json::Value>) {
    let path = gateway_pid_path_for_cli(cli);
    if !path.exists() {
        return;
    }
    let record = hermes_config::read_regular_file_no_follow(&path)
        .ok()
        .and_then(|read| parse_gateway_pid(&read.content).map(|pid| (pid, read)));
    let Some((pid, read)) = record else {
        actions.push(serde_json::json!({
            "ok": true, "status": "noop",
            "detail": format!("pid file {} is unreadable; left unchanged", path.display()),
        }));
        return;
    };
    repair_gateway_record(actions, &path, read, pid, gateway_record_is_live(cli, pid));
}

fn repair_gateway_record(
    actions: &mut Vec<serde_json::Value>,
    path: &Path,
    read: hermes_config::NoFollowRead,
    pid: u32,
    live: std::io::Result<bool>,
) {
    match live {
        Ok(false) => push_self_heal_io_result(
            actions,
            // A new gateway can replace its record whilst we check the previous owner.
            hermes_config::remove_file_no_follow(path, read).map_err(std::io::Error::other),
            format!(
                "removed stale gateway pid file {} (pid {})",
                path.display(),
                pid
            ),
            &format!("remove stale pid {} failed", path.display()),
        ),
        Ok(true) => actions.push(serde_json::json!({
            "ok": true, "status": "noop",
            "detail": format!("gateway pid {} is active", pid),
        })),
        Err(_) => actions.push(serde_json::json!({
            "ok": false, "status": "warn",
            "detail": format!("could not verify gateway pid {pid}, left the record unchanged"),
        })),
    }
}

#[cfg(test)]
mod gateway_pid_repair_tests {
    use super::*;

    #[test]
    fn leaves_an_unverified_or_replaced_gateway_record_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gateway.pid");
        write_gateway_pid(&path, 41).unwrap();
        let denied = || Err(std::io::ErrorKind::PermissionDenied.into());
        let unknown = gateway_pid_diagnostic(&path, Some(41), denied());
        assert_eq!(unknown["verified"], false);
        assert_eq!(unknown["ok"], false);
        let stale = gateway_pid_diagnostic(&path, Some(41), Ok(false));
        assert_eq!(stale["verified"], true);
        assert_eq!(stale["ok"], false);
        assert_eq!(
            gateway_pid_diagnostic(&path, Some(41), Ok(true))["ok"],
            true
        );
        let mut actions = Vec::new();
        let read = || hermes_config::read_regular_file_no_follow(&path).unwrap();
        repair_gateway_record(&mut actions, &path, read(), 41, denied());
        assert_eq!(actions[0]["status"], "warn");
        assert_eq!(read_gateway_pid(&path), Some(41));
        let old = read();
        write_gateway_pid(&path, 42).unwrap();
        repair_gateway_record(&mut actions, &path, old, 41, Ok(false));
        assert_eq!(actions[1]["ok"], false);
        assert_eq!(read_gateway_pid(&path), Some(42));
        repair_gateway_record(&mut actions, &path, read(), 42, Ok(false));
        assert_eq!(actions[2]["status"], "fixed");
        assert!(!path.exists());
    }
}
