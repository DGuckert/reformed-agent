use super::{io, spawn_locked, Child, Command, ProcessTree};

/// Supervised gateways start local commands in their own process groups. Give
/// the gateway a private session so those groups still belong to it after exit.
pub fn spawn_supervised(cmd: &mut Command) -> io::Result<(Child, ProcessTree)> {
    // SAFETY: the child hook calls only setsid and reads errno before exec.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        cmd.pre_exec(new_session);
    }
    spawn_locked(cmd)
}

fn new_session() -> io::Result<()> {
    rustix::process::setsid()?;
    Ok(())
}

#[test]
fn a_supervised_session_has_its_own_group_and_cannot_start_twice() {
    if std::env::var_os("REFORMED_TEST_CHILD").is_none() {
        let test = "local::process_tree::supervised::a_supervised_session_has_its_own_group_and_cannot_start_twice";
        let child = crate::local::tests::child_test_command(test, &[]);
        assert!(crate::local::tests::child_passed(child));
        return;
    }
    new_session().unwrap();
    let pid = rustix::process::getpid();
    assert_eq!(rustix::process::getsid(None).unwrap(), pid);
    assert_eq!(rustix::process::getpgrp(), pid);
    assert_eq!(new_session().unwrap_err().raw_os_error(), Some(libc::EPERM));
}
