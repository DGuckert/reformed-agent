//! Clean up tool groups in a supervised gateway's private macOS session.
use super::ProcessTree;
use rustix::process::Pid;
use std::io;

#[cfg(target_os = "macos")]
use super::{group_has_exited, has_exited_unreaped, kill_group};
#[cfg(target_os = "macos")]
use rustix::process::{getpgid, getsid};

// Native process operations are unavailable in the Linux test build. Use a
// fixed list of synthetic IDs and record requests without signalling anything.
#[cfg(test)]
#[cfg(target_os = "linux")]
mod tests;
#[cfg(all(test, target_os = "linux"))]
use tests::{getpgid, getsid, group_has_exited, has_exited_unreaped, kill_group};

impl ProcessTree {
    /// Finish local groups left by a supervised gateway. Call only before
    /// reaping its private session leader so that the session ID stays reserved.
    pub fn kill_session_jobs(&self) -> io::Result<()> {
        // A failed wait cannot establish that we still own this session ID.
        has_exited_unreaped(self.pgid as u32)?;
        let pids = list_pids(None, 256).ok_or_else(io::Error::last_os_error)?;
        let mut result = Ok(());
        for pid in pids {
            // Check membership on both sides of the group lookup. A PID can
            // disappear or be reused between the listing and either query.
            if pid <= 1 || pid == self.pgid {
                continue;
            }
            let pid = Pid::from_raw(pid);
            let in_session = || getsid(pid).map(Pid::as_raw_pid) == Ok(self.pgid);
            if !in_session() {
                continue;
            }
            let Ok(group) = getpgid(pid).map(Pid::as_raw_pid) else {
                continue;
            };
            if group <= 1 || group == self.pgid || !in_session() {
                continue;
            }
            if let Err(err) = kill_group(group, libc::SIGKILL) {
                if err.raw_os_error() != Some(libc::ESRCH) && !group_has_exited(group) {
                    result = Err(err);
                }
            }
        }
        result
    }
}

pub(super) fn list_pgrp_pids(pgid: libc::pid_t, initial_cap: usize) -> Option<Vec<libc::pid_t>> {
    list_pids(Some(pgid), initial_cap)
}

fn list_pids(group: Option<libc::pid_t>, initial_cap: usize) -> Option<Vec<libc::pid_t>> {
    let mut pids: Vec<libc::pid_t> = vec![0; initial_cap];
    loop {
        let bytes = std::mem::size_of_val(pids.as_slice()).try_into().ok()?;
        #[cfg(target_os = "linux")]
        let listed = tests::list(group, &mut pids, bytes);
        #[cfg(target_os = "macos")]
        // SAFETY: `pids` holds `bytes` bytes and the call writes at most
        // that many. It returns the number of pids, zombies included, and 0
        // on failure.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let listed = unsafe {
            let buffer = pids.as_mut_ptr().cast();
            match group {
                Some(pgid) => libc::proc_listpgrppids(pgid, buffer, bytes),
                None => libc::proc_listallpids(buffer, bytes),
            }
        };
        if listed <= 0 {
            return None;
        }
        let count = listed as usize;
        if count < pids.len() {
            pids.truncate(count);
            return Some(pids);
        }
        pids.resize(pids.len() * 2, 0);
    }
}
