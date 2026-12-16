// `gateway.multiplex_profiles`: the default profile's gateway supervising one child gateway for
// each other served profile, and the per-profile lifecycle commands that reach it.

/// The supervising gateway's children run this binary's `gateway run`.
const SUPERVISED_CHILD_ARGS: [&str; 2] = ["gateway", "run"];

static SUPERVISOR_LAUNCH_TOKEN: std::sync::LazyLock<Option<String>> =
    std::sync::LazyLock::new(hermes_gateway::multiplex::supervisor_token);

/// Starts the supervisor when the gateway for `home` should be one: `home` is the default
/// profile's, its `config.yaml` (`config`) sets `gateway.multiplex_profiles`, and this process is
/// not itself a supervised child. With the setting off it does nothing, so the gateway runs
/// exactly as before.
fn profile_supervisor_for(
    home: &Path,
    config: &GatewayConfig,
    supervised: bool,
    program: fn() -> std::io::Result<PathBuf>,
) -> std::io::Result<Option<hermes_gateway::multiplex::Supervisor>> {
    let root = home;
    if !config.gateway.multiplex_profiles
        || supervised
        || hermes_cli::profiles::root_of_home(home) != home
    {
        return Ok(None);
    }
    use hermes_gateway::multiplex::{profiles_to_serve, Supervisor, SupervisorConfig};
    let set = profiles_to_serve(root)?;
    let args = SUPERVISED_CHILD_ARGS.map(Into::into).to_vec();
    let lock = Arc::new(gateway_lock_holder);
    let mut supervisor = SupervisorConfig::new(root.into(), program()?, args, lock);
    let holds = supervisor.admit_profiles(&set, config);
    let (mut children, mut held) = (Vec::new(), Vec::new());
    for (name, home) in set.served.into_iter().skip(1).chain(set.parked) {
        if let Some(reason) = holds.get(&name) {
            held.push((name, reason.to_string()));
        } else {
            if let Some(warning) = loose_env_warning(&name, &home) {
                println!("Warning: {warning}");
            }
            children.push((name, home));
        }
    }
    let names: Vec<&str> = children.iter().map(|(name, _)| name.as_str()).collect();
    if !names.is_empty() {
        println!(
            "Serving these profiles from this gateway too: {}",
            names.join(", ")
        );
    }
    Ok(Some(Supervisor::start(supervisor, children, held)))
}

/// A warning when `home`'s `.env` can be read by other users. Every child runs as the same user,
/// so a cleared environment keeps one profile's secrets out of another's process, not off disk.
fn loose_env_warning(name: &str, home: &Path) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(home.join(".env"))
            .ok()?
            .permissions()
            .mode();
        (mode & 0o077 != 0).then(|| {
            format!(
                "profiles/{name}/.env can be read by other users (mode {:o}); run `chmod 600` on it",
                mode & 0o777
            )
        })
    }
    #[cfg(not(unix))]
    {
        let _ = (name, home);
        None
    }
}

/// Whether another gateway holds `home`'s `gateway.lock`, and its pid when the record names one.
#[cfg(unix)]
fn gateway_lock_holder(home: &Path) -> Option<Option<u32>> {
    match hermes_desktop_gateway::local::lock_holder(home) {
        Ok(hermes_desktop_gateway::local::LockHolder::Held(pid)) => Some(pid),
        _ => None,
    }
}

#[cfg(windows)]
fn gateway_lock_holder(home: &Path) -> Option<Option<u32>> {
    hermes_desktop_gateway::local::running_pid(home)
        .ok()
        .flatten()
        .map(Some)
}

#[cfg(not(any(unix, windows)))]
fn gateway_lock_holder(_home: &Path) -> Option<Option<u32>> {
    None
}

/// Whether `pid`, from the status file, is the default profile's gateway now.
#[cfg(not(windows))]
fn supervisor_is_live(root: &Path, pid: u32) -> bool {
    gateway_pid_owns_home(root, pid)
}

#[cfg(windows)]
fn supervisor_is_live(root: &Path, pid: u32) -> bool {
    hermes_desktop_gateway::local::running_pid(root)
        .ok()
        .flatten()
        == Some(pid)
}

/// The live supervisor's status, if `home` is a named profile's that the default profile's
/// running gateway supervises: `(name, status)`.
fn supervising_gateway(
    home: &Path,
    live: impl Fn(&Path, u32) -> bool,
) -> Option<(String, hermes_gateway::multiplex::ChildrenStatus)> {
    let root = hermes_cli::profiles::root_of_home(home);
    let name = home.file_name()?.to_str()?.to_string();
    let status = hermes_gateway::multiplex::read_status(&root)?;
    (root != home && status.children.contains_key(&name) && live(&root, status.supervisor_pid))
        .then_some((name, status))
}

/// `reformed --profile <name> gateway stop|start|restart|status` for a profile the default
/// profile's gateway supervises: it acts on that profile's child alone, through its home's
/// markers. Any other case is `None`, and the command runs as it always has.
fn supervised_profile_action(
    home: &Path,
    action: Option<&str>,
    live: impl Fn(&Path, u32) -> bool,
    out: &mut dyn Write,
) -> Option<std::io::Result<()>> {
    use hermes_gateway::multiplex::{park, request_restart, unpark, ChildState};
    let action = action.filter(|a| matches!(*a, "stop" | "start" | "restart" | "status"))?;
    let (name, status) = supervising_gateway(home, live)?;
    let state = &status.children[&name];
    match state {
        ChildState::Held { .. } if gateway_lock_holder(home).is_none() => {
            let message = format!("Gateway {action}: '{name}' is {}.", state.describe());
            return Some(if action == "status" {
                writeln!(out, "{message}")
            } else {
                Err(std::io::Error::other(message))
            });
        }
        ChildState::Parked if gateway_lock_holder(home).is_none() => {}
        ChildState::Elsewhere { .. } | ChildState::Held { .. } | ChildState::Parked => {
            // Stop the independent gateway through its normal command. Park first
            // so the supervisor won't take over as soon as its lock is released.
            if action == "stop" {
                return park(home).err().map(Err);
            }
            return None;
        }
        _ => {}
    }
    let host = format!(
        "the default profile's gateway (PID {})",
        status.supervisor_pid
    );
    let result = match action {
        "stop" => park(home).and_then(|()| {
            writeln!(out, "Gateway stop: parked '{name}'; {host} stops its gateway. `reformed --profile {name} gateway start` serves it again.")
        }),
        "start" => unpark(home).and_then(|was_parked| match was_parked {
            true => writeln!(out, "Gateway start: unparked '{name}'; {host} starts its gateway."),
            false => writeln!(out, "Gateway start: '{name}' is served by {host}: {}.", state.describe()),
        }),
        "restart" if *state == ChildState::Parked => writeln!(out, "Gateway restart: '{name}' is parked; `reformed --profile {name} gateway start` serves it again."),
        "restart" => request_restart(home).and_then(|()| {
            writeln!(out, "Gateway restart: {host} restarts '{name}' alone.")
        }),
        _ => writeln!(out, "Gateway status: '{name}' is served by {host}: {}.", state.describe()),
    };
    Some(result)
}

/// `gateway status` on the default profile: the profiles its live gateway supervises.
fn supervised_children_report(home: &Path, live: impl Fn(&Path, u32) -> bool) -> Option<String> {
    let status = hermes_gateway::multiplex::read_status(home)?;
    live(home, status.supervisor_pid).then(|| status.render())
}

/// `signal`, or for a supervised child (`token` set) also its supervisor closing `input`, its
/// stdin.
async fn or_supervisor_gone(
    signal: impl std::future::Future<Output = ()>,
    token: Option<String>,
    input: impl std::io::Read + Send + 'static,
) {
    if token.is_none() {
        return signal.await;
    }
    tokio::select! {
        () = signal => {}
        () = hermes_gateway::multiplex::input_closed(input) => {}
    }
}

/// For a supervised child (`token` set): tells the supervisor it serves.
fn announce_ready_to_supervisor(token: Option<&str>, out: &mut dyn Write) -> std::io::Result<()> {
    match token {
        Some(token) => writeln!(out, "{}", hermes_gateway::multiplex::ready_line(token)),
        None => Ok(()),
    }
}

#[cfg(test)]
mod gateway_supervise_tests {
    use super::*;
    use hermes_gateway::multiplex::{ChildState, ChildrenStatus, PARKED_MARKER, RESTART_MARKER};

    fn hosting(multiplex: bool) -> GatewayConfig {
        let mut config = GatewayConfig::default();
        config.gateway.multiplex_profiles = multiplex;
        config
    }

    fn named(root: &Path, name: &str, env: &str) -> PathBuf {
        let home = root.join("profiles").join(name);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".env"), env).unwrap();
        home
    }

    fn no_program() -> std::io::Result<PathBuf> {
        Err(std::io::Error::other("no program"))
    }

    #[tokio::test]
    async fn with_the_setting_off_no_supervisor_starts() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let work = named(root, "work", "A=1\n");
        let missing = || Ok(PathBuf::from("/no/such/program"));
        assert!(
            profile_supervisor_for(root, &hosting(false), false, missing)
                .unwrap()
                .is_none()
        );
        assert!(profile_supervisor_for(root, &hosting(true), true, missing)
            .unwrap()
            .is_none());
        assert!(
            profile_supervisor_for(&work, &hosting(true), false, missing)
                .unwrap()
                .is_none()
        );
        assert!(!root.join(hermes_gateway::multiplex::CHILDREN_FILE).exists());
        assert!(profile_supervisor_for(root, &hosting(true), false, no_program).is_err());
    }

    #[tokio::test]
    async fn with_the_setting_on_each_named_profile_is_supervised_and_clashes_are_held() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mut config = hosting(true);
        config.platforms.insert(
            "telegram".into(),
            hermes_config::PlatformConfig {
                enabled: true,
                token: Some("shared".into()),
                ..Default::default()
            },
        );
        named(root, "clash", "TELEGRAM_BOT_TOKEN=shared\n");
        let broken = named(root, "broken", "B=1\n");
        std::fs::create_dir(broken.join("config.yaml")).unwrap();
        std::fs::write(named(root, "rest", "B=2\n").join(PARKED_MARKER), "").unwrap();
        let work = named(root, "work", "A=1\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let loose = std::fs::Permissions::from_mode(0o644);
            std::fs::set_permissions(work.join(".env"), loose).unwrap();
            let warning = loose_env_warning("work", &work).unwrap();
            assert!(warning.contains("profiles/work/.env can be read by other users (mode 644)"));
            let tight = std::fs::Permissions::from_mode(0o600);
            std::fs::set_permissions(work.join(".env"), tight).unwrap();
        }
        assert_eq!(loose_env_warning("work", &work), None);
        let missing = || Ok(PathBuf::from("/no/such/program"));
        let supervisor = profile_supervisor_for(root, &config, false, missing)
            .unwrap()
            .expect("supervising");
        let status = supervisor.status();
        let names: Vec<&str> = status.children.keys().map(String::as_str).collect();
        assert!(names.contains(&"clash"), "{names:?}");
        assert!(matches!(
            status.children.get("broken"),
            Some(ChildState::Held { reason }) if reason.contains("settings")
        ));
        assert_eq!(
            status.children["clash"],
            ChildState::Held {
                reason: "another profile holds the same bot credential; see \
                         `reformed gateway migrate --multiplex --dry-run`"
                    .into()
            }
        );
        supervisor.stop().await;
        let empty = tempfile::tempdir().unwrap();
        let alone = profile_supervisor_for(empty.path(), &hosting(true), false, missing).unwrap();
        assert!(alone
            .expect("supervising nothing")
            .status()
            .children
            .is_empty());
    }

    /// A root whose live supervisor (PID 1234) serves `work`, in `state`.
    fn supervised(state: ChildState) -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let work = named(tmp.path(), "work", "A=1\n");
        let status = ChildrenStatus {
            supervisor_pid: 1234,
            children: [("work".to_string(), state)].into(),
        };
        let json = serde_json::to_string(&status).unwrap();
        std::fs::write(
            tmp.path().join(hermes_gateway::multiplex::CHILDREN_FILE),
            json,
        )
        .unwrap();
        (tmp, work)
    }

    fn act(home: &Path, action: &str, live: bool) -> Option<String> {
        let mut out = Vec::new();
        let done =
            supervised_profile_action(home, Some(action), |_, pid| live && pid == 1234, &mut out)?;
        done.unwrap();
        Some(String::from_utf8(out).unwrap())
    }

    #[test]
    fn lifecycle_commands_on_a_supervised_profile_act_on_its_child_alone() {
        let (tmp, work) = supervised(ChildState::Running { pid: 9 });
        let host = "the default profile's gateway (PID 1234)";
        assert_eq!(act(&work, "run", true), None);
        assert_eq!(act(&work, "stop", false), None);
        assert_eq!(act(tmp.path(), "stop", true), None);
        let other = named(tmp.path(), "other", "B=2\n");
        assert_eq!(act(&other, "stop", true), None);

        assert_eq!(act(&work, "stop", true).unwrap(), format!("Gateway stop: parked 'work'; {host} stops its gateway. `reformed --profile work gateway start` serves it again.\n"));
        assert!(work.join(PARKED_MARKER).exists());
        assert_eq!(
            act(&work, "start", true).unwrap(),
            format!("Gateway start: unparked 'work'; {host} starts its gateway.\n")
        );
        assert!(!work.join(PARKED_MARKER).exists());
        assert_eq!(
            act(&work, "start", true).unwrap(),
            format!("Gateway start: 'work' is served by {host}: running (PID 9).\n")
        );
        assert_eq!(
            act(&work, "restart", true).unwrap(),
            format!("Gateway restart: {host} restarts 'work' alone.\n")
        );
        assert!(work.join(RESTART_MARKER).exists());
        assert_eq!(
            act(&work, "status", true).unwrap(),
            format!("Gateway status: 'work' is served by {host}: running (PID 9).\n")
        );

        std::fs::create_dir(work.join(PARKED_MARKER)).unwrap();
        let mut out = Vec::new();
        let failed = supervised_profile_action(&work, Some("stop"), |_, _| true, &mut out);
        assert!(failed.unwrap().is_err());
    }

    #[test]
    fn an_independent_gateway_keeps_its_own_lifecycle_commands() {
        let (_tmp, work) = supervised(ChildState::Elsewhere { pid: Some(42) });
        for action in ["status", "start", "restart"] {
            assert_eq!(act(&work, action, true), None);
            assert!(!work.join(PARKED_MARKER).exists());
            assert!(!work.join(RESTART_MARKER).exists());
        }
        assert_eq!(act(&work, "stop", true), None);
        assert!(work.join(PARKED_MARKER).is_file());
        std::fs::remove_file(work.join(PARKED_MARKER)).unwrap();
        std::fs::create_dir(work.join(PARKED_MARKER)).unwrap();
        let result = supervised_profile_action(&work, Some("stop"), |_, _| true, &mut Vec::new());
        assert!(result.unwrap().is_err());
    }

    #[test]
    fn a_held_profile_reports_the_reason_without_claiming_to_control_a_child() {
        let (_tmp, work) = supervised(ChildState::Held {
            reason: "credential clash".into(),
        });
        assert_eq!(
            act(&work, "status", true).unwrap(),
            "Gateway status: 'work' is not served: credential clash.\n"
        );
        for action in ["start", "restart", "stop"] {
            let mut out = Vec::new();
            let result = supervised_profile_action(&work, Some(action), |_, _| true, &mut out);
            let err = result.unwrap().unwrap_err();
            assert_eq!(
                err.to_string(),
                format!("Gateway {action}: 'work' is not served: credential clash.")
            );
            assert!(out.is_empty());
            assert!(!work.join(PARKED_MARKER).exists());
            assert!(!work.join(RESTART_MARKER).exists());
        }
    }

    #[test]
    fn restarting_a_parked_profile_says_to_start_it() {
        let (_tmp, work) = supervised(ChildState::Parked);
        assert_eq!(
            act(&work, "restart", true).unwrap(),
            "Gateway restart: 'work' is parked; `reformed --profile work gateway start` serves it again.\n"
        );
        assert!(!work.join(RESTART_MARKER).exists());
    }

    #[test]
    fn default_status_lists_the_children_of_a_live_supervisor_only() {
        let (tmp, _work) = supervised(ChildState::Parked);
        let report = supervised_children_report(tmp.path(), |_, pid| pid == 1234).unwrap();
        assert!(report.contains("  work: parked"), "{report}");
        assert_eq!(supervised_children_report(tmp.path(), |_, _| false), None);
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(supervised_children_report(empty.path(), |_, _| true), None);
        assert!(!supervisor_is_live(empty.path(), 2_147_483_647));
        assert_eq!(gateway_lock_holder(empty.path()), None);
    }

    #[tokio::test]
    async fn a_supervised_child_stops_when_its_input_closes_and_reports_ready() {
        let input: &'static [u8] = b"";
        or_supervisor_gone(async {}, None, input).await;
        or_supervisor_gone(std::future::pending(), Some("t".into()), input).await;
        let mut out = Vec::new();
        announce_ready_to_supervisor(None, &mut out).unwrap();
        assert!(out.is_empty());
        announce_ready_to_supervisor(Some("t"), &mut out).unwrap();
        assert_eq!(out, b"{\"ready\":true,\"token\":\"t\"}\n");
    }

    #[tokio::test]
    async fn gateway_status_on_the_default_profile_still_reports_without_a_supervisor() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cli = <Cli as clap::Parser>::try_parse_from(["reformed"]).unwrap();
        cli.config_dir = Some(tmp.path().to_str().unwrap().to_string());
        let pid_path = gateway_pid_path_for_cli(&cli);
        std::fs::create_dir_all(pid_path.parent().unwrap()).unwrap();
        std::fs::write(&pid_path, "2147483647\n").unwrap();
        let status = Some("status".to_string());
        let done = run_gateway(
            cli, status, None, false, false, false, None, false, false, false, false,
        );
        done.await.unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_parked_profile_with_a_live_owner_uses_its_own_gateway() {
        use std::os::unix::io::AsRawFd;
        let (_tmp, work) = supervised(ChildState::Parked);
        hermes_gateway::multiplex::park(&work).unwrap();
        let lock = std::fs::File::create(work.join("gateway.lock")).unwrap();
        assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
        for action in ["status", "start", "restart", "stop"] {
            assert_eq!(act(&work, action, true), None, "{action}");
            assert!(work.join(PARKED_MARKER).is_file());
            assert!(!work.join(RESTART_MARKER).exists());
        }
        drop(lock);
        assert!(act(&work, "restart", true).unwrap().contains("is parked"));
        assert!(!work.join(RESTART_MARKER).exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_held_profile_running_independently_can_still_be_stopped() {
        use std::os::unix::io::AsRawFd;
        let (_tmp, work) = supervised(ChildState::Held {
            reason: "credential clash".into(),
        });
        let lock = std::fs::File::create(work.join("gateway.lock")).unwrap();
        assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
        assert_eq!(act(&work, "status", true), None);
        assert_eq!(act(&work, "stop", true), None);
        assert!(work.join(PARKED_MARKER).is_file());
        drop(lock);
        let result = supervised_profile_action(&work, Some("start"), |_, _| true, &mut Vec::new());
        assert!(result.unwrap().is_err());
        assert!(work.join(PARKED_MARKER).is_file());
    }

    #[cfg(unix)]
    #[test]
    fn a_profile_whose_lock_is_held_is_reported_held() {
        use std::os::unix::io::AsRawFd;
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(gateway_lock_holder(tmp.path()), None);
        let lock = std::fs::File::create(tmp.path().join("gateway.lock")).unwrap();
        assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
        assert!(gateway_lock_holder(tmp.path()).is_some());
    }
}
