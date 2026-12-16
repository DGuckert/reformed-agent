//! Recovery only controls a recorded group while it can identify the
//! original leader. The live worker owns its child and waits for it instead.

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal};
use sha2::{Digest, Sha256};

use crate::{log, Level};

const STOP_GRACE: Duration = Duration::from_secs(5);
const MARKER: &str = ".worker-recovery-id";

// A new directory can reuse the old one's inode. Only the live worker
// creates the marker. Recovery never replaces a missing or damaged one.
fn directory_id(reports: &Path, record: bool) -> io::Result<[u8; 16]> {
    use rustix::fs::OFlags;

    let path = reports.join(MARKER);
    let mut id = [0; 16];
    let open = || {
        fs::File::options()
            .read(true)
            .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as _)
            .open(&path)
    };
    let mut file = match open() {
        Ok(file) => file,
        Err(e) if record && e.kind() == io::ErrorKind::NotFound => {
            // Serialise first use. A no-clobber publish can leave two
            // hard links if interrupted on systems without renameat2.
            let dir = fs::File::open(reports)?;
            let until = Instant::now() + Duration::from_secs(1);
            loop {
                match dir.try_lock() {
                    Ok(()) => break,
                    Err(fs::TryLockError::WouldBlock) if Instant::now() < until => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            match open() {
                Ok(file) => file,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    fs::File::open("/dev/urandom")?.read_exact(&mut id)?;
                    let mut temp = tempfile::NamedTempFile::new_in(reports)?;
                    temp.write_all(&id)?;
                    temp.as_file().sync_all()?;
                    temp.persist(&path).map_err(|e| e.error)?;
                    return Ok(id);
                }
                Err(e) => return Err(e),
            }
        }
        Err(e) => return Err(e),
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 || meta.len() != id.len() as u64 {
        return Err(io::Error::other("invalid worker recovery marker"));
    }
    file.read_exact(&mut id)?;
    Ok(id)
}

/// A directory in another checkout must not count as an empty report
/// history. On Linux a group can also be invisible after a reboot or in
/// another PID namespace. Store only a digest of this context in SQLite.
fn scope(reports: &Path, record: bool) -> io::Result<String> {
    let dir = fs::metadata(reports)?;
    let mut hash = Sha256::new();
    hash.update(dir.dev().to_le_bytes());
    hash.update(dir.ino().to_le_bytes());
    hash.update(directory_id(reports, record)?);
    #[cfg(target_os = "linux")]
    {
        hash.update(fs::read("/proc/sys/kernel/random/boot_id")?);
        hash.update(fs::metadata("/proc/self/ns/pid")?.ino().to_le_bytes());
    }
    Ok(format!("v1:{:x}:", hash.finalize()))
}

fn group(pgid: u32) -> Result<Vec<(u32, String)>, String> {
    let out = Command::new("ps")
        .args(["-A", "-o", "pgid=,pid=,lstart="])
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .stdin(Stdio::null())
        .output()
        .ok()
        .filter(|out| out.status.success() && !out.stdout.is_empty())
        .ok_or("the process list could not be read with ps")?;
    let mut members = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut words = line.split_whitespace();
        let mut number = || {
            words
                .next()
                .and_then(|n| n.parse::<u32>().ok())
                .ok_or("invalid process list from ps")
        };
        let group = number()?;
        let pid = number()?;
        if group == pgid {
            let start = words.collect::<Vec<_>>().join(" ");
            if start.is_empty() {
                return Err("missing process start time from ps".into());
            }
            members.push((pid, start));
        }
    }
    Ok(members)
}

fn pid(number: u32) -> Result<Pid, String> {
    i32::try_from(number)
        .ok()
        .filter(|&n| n > 1)
        .and_then(Pid::from_raw)
        .ok_or_else(|| format!("invalid process id {number}"))
}

#[cfg(target_os = "linux")]
type Targets = Vec<fs::File>;
#[cfg(not(target_os = "linux"))]
type Targets = Pid;

/// Open the members before checking the leader. A process that exits or
/// moves during the listing is skipped. Its replacement cannot receive a
/// signal through the old file descriptor.
#[cfg(target_os = "linux")]
fn targets(pgid: u32, members: &[(u32, String)]) -> Result<Option<(String, Targets)>, String> {
    use rustix::io::Errno;
    use rustix::process::{getpgid, pidfd_open, PidfdFlags};

    let group = pid(pgid)?;
    let mut files = Vec::new();
    for &(id, _) in members {
        if id == pgid {
            continue;
        }
        let member = pid(id)?;
        let opened = pidfd_open(member, PidfdFlags::empty())
            .and_then(|fd| getpgid(Some(member)).map(|g| (fd, g)));
        match opened {
            Ok((fd, current)) if current == group => files.push(fs::File::from(fd)),
            Ok(_) | Err(Errno::SRCH) => {}
            Err(e) => return Err(format!("cannot verify process {id}: {e}")),
        }
    }
    let leader = match pidfd_open(group, PidfdFlags::empty()) {
        Ok(fd) => fs::File::from(fd),
        Err(Errno::SRCH) => return Ok(None),
        Err(e) => return Err(format!("cannot verify leader {pgid}: {e}")),
    };
    if getpgid(Some(group)).map_err(|e| e.to_string())? != group {
        return Ok(None);
    }
    // pidfs gives each process a distinct inode on modern kernels. Also
    // compare start ticks for kernels where pidfds share an anonymous inode.
    let inode = leader.metadata().map_err(|e| e.to_string())?.ino();
    let stat = fs::read(format!("/proc/{pgid}/stat")).map_err(|e| e.to_string())?;
    let ticks = start_ticks(&stat).ok_or("missing process start time in procfs")?;
    files.push(leader);
    Ok(Some((format!("{inode}:{ticks}"), files)))
}

#[cfg(target_os = "linux")]
fn start_ticks(stat: &[u8]) -> Option<u64> {
    // The command in field 2 may include spaces, closing parentheses or
    // non-UTF-8 bytes. Field 22 is the twentieth field after its final ')'.
    let end = stat.iter().rposition(|b| *b == b')')?;
    std::str::from_utf8(&stat[end + 1..])
        .ok()?
        .split_ascii_whitespace()
        .nth(19)?
        .parse()
        .ok()
}

#[cfg(not(target_os = "linux"))]
fn targets(pgid: u32, members: &[(u32, String)]) -> Result<Option<(String, Targets)>, String> {
    let group = pid(pgid)?;
    Ok(members
        .iter()
        .find(|(id, _)| *id == pgid)
        .map(|(_, start)| (start.clone(), group)))
}

fn send(targets: Targets, signal: Signal) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    for file in targets {
        match rustix::process::pidfd_send_signal(file, signal) {
            Ok(()) | Err(rustix::io::Errno::SRCH) => {}
            Err(e) => return Err(format!("could not signal sync: {e}")),
        }
    }
    #[cfg(not(target_os = "linux"))]
    match rustix::process::kill_process_group(targets, signal) {
        Ok(()) | Err(rustix::io::Errno::SRCH) => {}
        Err(e) => return Err(format!("could not signal sync: {e}")),
    }
    Ok(())
}

pub(crate) fn leader_start(pgid: u32, reports: &Path) -> Result<String, String> {
    let prefix = scope(reports, true).map_err(|e| e.to_string())?;
    #[cfg(target_os = "linux")]
    let members = Vec::new();
    #[cfg(not(target_os = "linux"))]
    let members = group(pgid)?;
    let (start, _) =
        targets(pgid, &members)?.ok_or_else(|| format!("process {pgid} is not running"))?;
    Ok(prefix + &start)
}

/// Refuse to requeue a row from an unverified context even when the group
/// appears empty. Legacy rows recorded only a wall-clock start time.
pub(crate) fn stop_group(
    pgid: u32,
    started: &str,
    reports: &Path,
) -> Result<Option<String>, String> {
    if !started.starts_with("v1:") {
        return Ok(Some(format!(
            "process group {pgid} has no matching recovery context, so it was left alone"
        )));
    }
    let prefix = scope(reports, false).map_err(|e| {
        format!("cannot verify the original report directory for group {pgid}: {e}; row left processing")
    })?;
    let expected = started.strip_prefix(&prefix).filter(|s| !s.is_empty()).ok_or_else(|| {
        format!("cannot verify the original report directory or process namespace for group {pgid}; row left processing")
    })?;
    stop_verified(pgid, expected, STOP_GRACE, || group(pgid), send)
}

// A filtered process list may hide a member that can still write a report.
fn confirm_gone(pgid: u32) -> Result<Option<String>, String> {
    match super::group_gone(pid(pgid)?) {
        Ok(true) => Ok(None),
        Ok(false) => Err(format!(
            "process group {pgid} is still present but missing from ps"
        )),
        Err(e) => Err(format!(
            "cannot confirm process group {pgid} has ended: {e}"
        )),
    }
}

fn stop_verified(
    pgid: u32,
    expected: &str,
    grace: Duration,
    mut list: impl FnMut() -> Result<Vec<(u32, String)>, String>,
    mut deliver: impl FnMut(Targets, Signal) -> Result<(), String>,
) -> Result<Option<String>, String> {
    pid(pgid)?;
    for signal in [Signal::TERM, Signal::KILL] {
        let members = list()?;
        if members.is_empty() {
            return confirm_gone(pgid);
        }
        let unverifiable = || {
            Some(format!(
                "process group {pgid} has no verified leader, so it was left running"
            ))
        };
        if !members.iter().any(|&(id, _)| id == pgid) {
            return Ok(unverifiable());
        }
        let Some((start, recipients)) = targets(pgid, &members)? else {
            return Ok(unverifiable());
        };
        if start != expected {
            return Ok(unverifiable());
        }
        deliver(recipients, signal)?;
        log(
            Level::Warning,
            &format!("sent {signal:?} to the sync in process group {pgid}"),
        );
        let until = Instant::now() + grace;
        while Instant::now() < until {
            if list()?.is_empty() {
                return confirm_gone(pgid);
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
    if list()?.is_empty() {
        confirm_gone(pgid)
    } else {
        Err(format!(
            "process group {pgid}, a sync left running, did not end"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;

    #[cfg(target_os = "linux")]
    #[test]
    fn reads_start_ticks_after_the_final_parenthesis() {
        let stat = b"42 (a ) b\xff) S 1 42 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 200 21";
        assert_eq!(start_ticks(stat), Some(200));
        assert_eq!(start_ticks(b"42 (truncated) S"), None);
        assert_eq!(start_ticks(b"42"), None);
    }

    #[test]
    fn wrong_checkout_and_old_rows_never_count_as_an_empty_group() {
        let first = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let recorded = scope(first.path(), true).unwrap() + "start";
        assert!(stop_group(42, &recorded, other.path()).is_err());
        for stamp in ["Wed Dec 9 12:34:00 2026", ""] {
            assert!(stop_group(42, stamp, other.path()).unwrap().is_some());
        }
        assert!(!other.path().join(MARKER).exists());
        let marker = first.path().join(MARKER);
        fs::remove_file(&marker).unwrap();
        assert!(stop_group(42, &recorded, first.path()).is_err());
        assert!(!marker.exists());
        let fresh = scope(first.path(), true).unwrap();
        assert!(!recorded.starts_with(&fresh));
        assert!(stop_group(42, &recorded, first.path()).is_err());
        assert_eq!(scope(first.path(), false).unwrap(), fresh);
    }

    #[test]
    fn simultaneous_workers_record_the_same_complete_marker() {
        let dir = tempfile::tempdir().unwrap();
        let start = std::sync::Barrier::new(4);
        thread::scope(|s| {
            let workers = std::array::from_fn::<_, 4, _>(|_| {
                s.spawn(|| {
                    start.wait();
                    directory_id(dir.path(), true).unwrap()
                })
            });
            let ids = workers.map(|w| w.join().unwrap());
            assert_eq!(ids, [directory_id(dir.path(), false).unwrap(); 4]);
        });
    }

    #[test]
    fn a_damaged_or_linked_marker_cannot_establish_identity() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join(MARKER);
        fs::write(&marker, b"short").unwrap();
        assert!(scope(dir.path(), true).is_err());
        assert_eq!(fs::read(&marker).unwrap(), b"short");
        fs::remove_file(&marker).unwrap();
        let file = dir.path().join("other");
        fs::write(&file, [1; 16]).unwrap();
        std::os::unix::fs::symlink(&file, &marker).unwrap();
        assert!(scope(dir.path(), false).is_err());
        fs::remove_file(&marker).unwrap();
        fs::hard_link(&file, &marker).unwrap();
        assert!(scope(dir.path(), true).is_err());
    }

    #[test]
    fn an_unreadable_process_list_is_not_an_empty_group() {
        let result = stop_verified(
            42,
            "start",
            Duration::ZERO,
            || Err("ps failed".into()),
            |_, _| panic!("unexpected signal"),
        );
        assert_eq!(result.unwrap_err(), "ps failed");
        assert!(pid(0).is_err());
        assert!(pid(1).is_err());
        assert!(pid(u32::MAX).is_err());
    }

    #[test]
    fn checks_identity_again_before_escalation_and_reports_survivors() {
        let mut child = Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let id = child.id();
        let members = group(id).unwrap();
        let (stamp, _) = targets(id, &members).unwrap().unwrap();
        #[cfg(target_os = "linux")]
        let matched = {
            let mut stale = members.clone();
            stale.push((std::process::id(), String::new()));
            let (_, files) = targets(id, &stale).unwrap().unwrap();
            files.len()
        };
        let mut calls = Vec::new();
        let mut record = |_: Targets, s: Signal| {
            calls.push(s);
            Ok(())
        };
        let hidden = stop_verified(id, &stamp, Duration::ZERO, || Ok(vec![]), &mut record);
        let live = super::super::wait_for_group(pid(id).unwrap(), Duration::ZERO);
        let stale = stop_verified(
            id,
            "another",
            Duration::ZERO,
            || Ok(members.clone()),
            &mut record,
        );
        let mut before_then_after = [members.clone(), vec![(1, "orphan".into())]].into_iter();
        let orphan = stop_verified(
            id,
            &stamp,
            Duration::ZERO,
            || Ok(before_then_after.next().unwrap()),
            &mut record,
        );
        let [still_alive, hidden_after_kill] = [members.clone(), vec![]].map(|last| {
            let mut snapshots = [members.clone(), members.clone(), last].into_iter();
            stop_verified(
                id,
                &stamp,
                Duration::ZERO,
                || Ok(snapshots.next().unwrap()),
                &mut record,
            )
        });
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(hidden.unwrap_err().contains("missing from ps"));
        assert!(live.is_err());
        super::super::wait_for_group(pid(id).unwrap(), Duration::ZERO).unwrap();
        assert_eq!(confirm_gone(id).unwrap(), None);
        #[cfg(target_os = "linux")]
        {
            assert_eq!(matched, 1);
            let gone = stop_verified(
                id,
                &stamp,
                Duration::ZERO,
                || Ok(members.clone()),
                &mut record,
            );
            assert!(gone.unwrap().is_some());
        }
        assert!(stale.unwrap().is_some());
        assert!(orphan.unwrap().is_some());
        assert!(still_alive.unwrap_err().contains("did not end"));
        assert!(hidden_after_kill.unwrap_err().contains("missing from ps"));
        let (term, kill) = (Signal::TERM, Signal::KILL);
        assert_eq!(calls, [term, term, kill, term, kill]);
    }
}
