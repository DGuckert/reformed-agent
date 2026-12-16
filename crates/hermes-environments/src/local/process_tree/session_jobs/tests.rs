use super::*;
use std::cell::{Cell, RefCell};

const LEADER: i32 = 40;
const MEMBERS: &[i32] = &[0, 1, LEADER, 10, 11, 12, 13, 14, 15, 16, 17, 18];

thread_local! {
    static MOVED: Cell<bool> = const { Cell::new(false) };
    static SIGNALS: RefCell<Vec<i32>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn list(group: Option<i32>, dst: &mut [i32], bytes: i32) -> i32 {
    assert_eq!(usize::try_from(bytes).unwrap(), std::mem::size_of_val(dst));
    // The fixture starts at 1 or 256. A full buffer doubles on each retry.
    assert!(dst.len().is_power_of_two() && dst.len() <= 256);
    let source = match group {
        None => MEMBERS,
        Some(25) => &[15, 16],
        Some(_) => return 0,
    };
    let n = source.len().min(dst.len());
    dst[..n].copy_from_slice(&source[..n]);
    n as i32
}

pub(super) fn has_exited_unreaped(pid: u32) -> io::Result<bool> {
    if pid == LEADER as u32 {
        Ok(true)
    } else {
        Err(io::Error::from_raw_os_error(libc::ECHILD))
    }
}

pub(super) fn getsid(pid: Option<Pid>) -> rustix::io::Result<Pid> {
    let id = pid.unwrap().as_raw_pid();
    assert!(id > 1 && id != LEADER);
    let foreign = id == 10 || (id == 14 && MOVED.get());
    Ok(Pid::from_raw(if foreign { 41 } else { LEADER }).unwrap())
}

pub(super) fn getpgid(pid: Option<Pid>) -> rustix::io::Result<Pid> {
    let group = match pid.unwrap().as_raw_pid() {
        10 => panic!("queried a member of another session"),
        11 => return Err(rustix::io::Errno::SRCH),
        12 => 1,
        13 => LEADER,
        14 => {
            MOVED.set(true);
            24
        }
        id => id + 10,
    };
    Ok(Pid::from_raw(group).unwrap())
}

pub(super) fn kill_group(group: i32, signal: i32) -> io::Result<()> {
    assert_eq!(signal, libc::SIGKILL);
    SIGNALS.with_borrow_mut(|sent| sent.push(group));
    let err = match group {
        25 => libc::ESRCH,
        26 => libc::EPERM,
        27 => libc::EACCES,
        28 => return Ok(()),
        _ => panic!("unexpected signal to group {group}"),
    };
    Err(io::Error::from_raw_os_error(err))
}

pub(super) fn group_has_exited(group: i32) -> bool {
    assert_ne!(group, 25, "a vanished group needs no second lookup");
    group == 26
}

#[test]
fn only_owned_groups_are_signalled_and_a_live_failure_survives() {
    let mut tree = ProcessTree {
        pgid: LEADER + 1,
        tracked: Default::default(),
        scan_failed: Default::default(),
    };
    let err = tree.kill_session_jobs().unwrap_err();
    assert_eq!(err.raw_os_error(), Some(libc::ECHILD));
    assert!(SIGNALS.take().is_empty());

    tree.pgid = LEADER;
    let err = tree.kill_session_jobs().unwrap_err();
    assert_eq!(err.raw_os_error(), Some(libc::EACCES));
    assert_eq!(SIGNALS.take(), [25, 26, 27, 28]);
    assert!(MOVED.get());
}

#[test]
fn a_full_pid_buffer_grows_and_a_failed_query_stays_distinct() {
    assert_eq!(list_pgrp_pids(25, 1).unwrap(), [15, 16]);
    assert_eq!(list_pids(None, 1).unwrap(), MEMBERS);
    assert!(list_pgrp_pids(26, 1).is_none());
}
