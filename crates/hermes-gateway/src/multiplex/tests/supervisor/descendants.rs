use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn stop_child_kills_descendant_process_tree() {
    #[cfg(unix)]
    let (prog, args): (&Path, Vec<OsString>) = (
        Path::new("sh"),
        vec![
            OsString::from("-c"),
            OsString::from("sleep 30 & echo $!; wait"),
        ],
    );
    #[cfg(windows)]
    let (prog, args): (&Path, Vec<OsString>) = (
        Path::new("cmd"),
        vec![
            OsString::from("/C"),
            OsString::from("ping -n 30 127.0.0.1 >nul"),
        ],
    );
    #[cfg(windows)]
    let env: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    #[cfg(not(windows))]
    let env = vec![];
    let mut cmd = crate::multiplex::child::child_command(prog, &args, env);
    let (mut child, tree) =
        hermes_environments::local::process_tree::spawn(&mut cmd).expect("spawn test child");
    let stdin = child.stdin.take();
    #[cfg(unix)]
    let grandchild: u32 = {
        use tokio::io::AsyncBufReadExt;
        let mut lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
        lines
            .next_line()
            .await
            .unwrap()
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    };
    crate::multiplex::supervisor::stop_child(child, stdin, tree, Duration::from_millis(50)).await;
    #[cfg(unix)]
    assert_pid_dead(grandchild).await;
}

fn pid_is_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // SAFETY: signal 0 probes whether the grandchild pid still exists.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe { libc::kill(pid as i32, 0) == 0 }
    }
    #[cfg(windows)]
    {
        let status = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .unwrap();
        let out = String::from_utf8_lossy(&status.stdout);
        assert!(status.status.success(), "{out}");
        out.contains(&pid.to_string())
    }
}

async fn assert_pid_dead(pid: u32) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while pid_is_alive(pid) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("pid {pid} survived gateway shutdown"));
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread")]
async fn a_separate_tool_group_ends_on_park() {
    assert_tool_group_ends("job-stop").await;
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread")]
async fn a_separate_tool_group_ends_on_crash() {
    assert_tool_group_ends("job-crash").await;
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn assert_tool_group_ends(mode: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let work = child(root, "work", mode, "A=1");
    let other = child(root, "other", "serve", "A=2");
    let home = work.1.clone();
    let mut launch = config(root, Arc::new(no_lock));
    launch.backoff_base = Duration::from_secs(30);
    launch.backoff_cap = launch.backoff_base;
    let supervisor = Supervisor::start(launch, vec![work, other], vec![]);
    until(&supervisor, "both gateways", |c| {
        running(c, "work").is_some() && running(c, "other").is_some()
    })
    .await;
    let other_pid = running(&supervisor.status().children, "other").unwrap();
    let job: u32 = fs::read_to_string(home.join("job"))
        .unwrap()
        .parse()
        .unwrap();
    assert!(pid_is_alive(job));
    if mode == "job-crash" {
        fs::write(home.join("proceed"), []).unwrap();
    } else {
        crate::multiplex::park(&home).unwrap();
    }
    until(&supervisor, "shutdown", |c| {
        matches!(
            c.get("work"),
            Some(ChildState::Parked | ChildState::Waiting { .. })
        )
    })
    .await;
    assert_pid_dead(job).await;
    let sibling_healthy = running(&supervisor.status().children, "other") == Some(other_pid)
        && pid_is_alive(other_pid);
    supervisor.stop().await;
    assert!(sibling_healthy);
    assert_eq!(starts(&home), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_child_kills_descendant_after_graceful_exit() {
    use tokio::io::AsyncBufReadExt;
    #[cfg(unix)]
    let (prog, args): (&Path, Vec<OsString>) = (
        Path::new("sh"),
        vec![
            OsString::from("-c"),
            #[cfg(target_os = "linux")]
            OsString::from("setsid sh -c 'echo $$; exec sleep 30' & cat >/dev/null"),
            #[cfg(not(target_os = "linux"))]
            OsString::from("sleep 30 >/dev/null 2>&1 & echo $!; cat >/dev/null"),
        ],
    );
    #[cfg(windows)]
    let (prog, args): (&Path, Vec<OsString>) = (
        Path::new("powershell"),
        vec![
            OsString::from("-NoProfile"),
            OsString::from("-Command"),
            OsString::from(
                "$p = Start-Process -PassThru -WindowStyle Hidden cmd -ArgumentList '/C ping -n 30 127.0.0.1 >nul'; Write-Output $p.Id; [Console]::In.ReadToEnd() | Out-Null",
            ),
        ],
    );
    #[cfg(windows)]
    let env: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    #[cfg(not(windows))]
    let env = vec![];
    let mut cmd = crate::multiplex::child::child_command(prog, &args, env);
    let (mut child, tree) =
        hermes_environments::local::process_tree::spawn(&mut cmd).expect("spawn graceful child");
    let stdin = child.stdin.take();
    let mut lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let grandchild: u32 = lines
        .next_line()
        .await
        .unwrap()
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    crate::multiplex::supervisor::stop_child(child, stdin, tree, Duration::from_secs(10)).await;
    assert_pid_dead(grandchild).await;
}
