//! Exercise the same named pipe as the installed CLI, with no configured adapters.
#![cfg(windows)]

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use hermes_desktop_gateway::local;
use serde_json::Value;

fn gateway(home: &Path, args: &[&str]) -> assert_cmd::Command {
    let mut command = Command::new(assert_cmd::cargo::cargo_bin!("reformed"));
    command
        .env_clear()
        .current_dir(home)
        .arg("gateway")
        .args(args);
    for key in [
        "SystemRoot",
        "WINDIR",
        "PATH",
        "COMSPEC",
        "LLVM_PROFILE_FILE",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    for key in [
        "HERMES_HOME",
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "TMP",
        "TEMP",
    ] {
        command.env(key, home);
    }
    command.env("HERMES_MANAGED_DIR", home.join("managed"));
    let mut command = assert_cmd::Command::from_std(command);
    command.timeout(Duration::from_secs(60));
    command
}

struct Owner<'a>(&'a Path);

impl Drop for Owner<'_> {
    fn drop(&mut self) {
        let _ = gateway(self.0, &["stop"]).output();
    }
}

fn ensure(home: &Path) -> Value {
    let result = gateway(home, &["ensure", "--json", "--timeout", "30"])
        .assert()
        .success();
    let reply: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(reply["state"], "ready");
    let endpoint = &reply["endpoint"];
    assert_eq!(
        Path::new(endpoint["profile_id"].as_str().unwrap()),
        home.canonicalize().unwrap()
    );
    assert!(endpoint["instance_id"]
        .as_str()
        .is_some_and(|id| !id.is_empty()));
    endpoint.clone()
}

#[test]
fn ensure_reuses_each_profiles_gateway_and_stop_ignores_another_profiles_pid() {
    let temp = tempfile::tempdir().unwrap();
    let a = temp.path().join("first folder").join("same display name");
    let b = temp.path().join("second folder").join("same display name");
    for home in [&a, &b] {
        std::fs::create_dir_all(home.join("managed")).unwrap();
    }
    let _owners = [Owner(&a), Owner(&b)];
    let first = ensure(&a);
    let second = ensure(&b);
    assert_ne!(first["instance_id"], second["instance_id"]);
    assert_ne!(first["api_origin"], second["api_origin"]);
    assert_eq!(ensure(&a), first);
    let pid_a = local::running_pid(&a).unwrap().unwrap();
    let pid_b = local::running_pid(&b).unwrap().unwrap();
    assert_ne!(pid_a, pid_b);
    std::fs::write(a.join("gateway.pid"), format!("{pid_b}\n")).unwrap();
    let status = gateway(&a, &["status"]).assert().success();
    assert!(String::from_utf8_lossy(&status.get_output().stdout).contains(&format!("PID {pid_a}")));
    gateway(&a, &["stop"]).assert().success();
    assert_eq!(local::running_pid(&a).unwrap(), None);
    assert_eq!(local::running_pid(&b).unwrap(), Some(pid_b));
    assert_eq!(ensure(&b), second);
    gateway(&b, &["stop"]).assert().success();
    assert_eq!(local::running_pid(&b).unwrap(), None);
}
