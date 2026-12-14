//! Local Windows control channel for a single desktop profile.
//! Only the same user in the same logon, elevation and integrity context can attach.
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, PathBuf, Prefix};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};
use windows_sys::Win32::Foundation::{ERROR_PIPE_BUSY, HANDLE, WAIT_TIMEOUT};
use windows_sys::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenElevation,
    TokenIntegrityLevel, TokenSessionId, TokenStatistics, TOKEN_ELEVATION, TOKEN_MANDATORY_LABEL,
    TOKEN_STATISTICS,
};
use windows_sys::Win32::Storage::FileSystem::{
    FileCaseSensitiveInfo, GetDriveTypeW, GetFileInformationByHandleEx, FILE_CASE_SENSITIVE_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, SECURITY_IDENTIFICATION,
};
use windows_sys::Win32::System::Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId};
use windows_sys::Win32::System::SystemServices::{
    FILE_CS_FLAG_CASE_SENSITIVE_DIR, FILE_SUPPORTS_HARD_LINKS,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
};
use windows_sys::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE};

use super::windows::{current_user, process_token, user_from_token, Current, Descriptor};

fn refused() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "cannot verify local gateway owner",
    )
}

fn require_verified(verified: bool) -> io::Result<()> {
    if verified {
        Ok(())
    } else {
        Err(refused())
    }
}

fn check_drive(path: &Path) -> io::Result<()> {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return Err(refused());
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return Err(refused());
    };
    let drive = [letter as u16, b':' as u16, b'\\' as u16, 0];
    // SAFETY: drive is a NUL-terminated absolute drive root.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let kind = unsafe { GetDriveTypeW(drive.as_ptr()) };
    require_verified(matches!(
        kind,
        DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK
    ))
}

/// Resolve aliases once and reject shares and mapped network drives.
pub fn canonical_home(home: &Path) -> io::Result<PathBuf> {
    let absolute = std::path::absolute(home)?;
    check_drive(&absolute)?;
    let home = std::fs::canonicalize(absolute)?;
    check_drive(&home)?;
    if !home.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    // The desktop must publish its private recovery record before sending.
    // Check the resolved directory, which can be on a mounted volume.
    check_profile_volume(super::windows::volume_flags(&open_directory(&home)?)?)?;
    Ok(home)
}

fn check_profile_volume(flags: u32) -> io::Result<()> {
    super::windows::keeps_acls(flags)?;
    if flags & FILE_SUPPORTS_HARD_LINKS == 0 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the shared gateway profile needs a local volume with file permissions and hard links, such as NTFS",
        ));
    }
    Ok(())
}

fn open_directory(dir: &Path) -> io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)
}

fn case_sensitive(dir: &Path) -> bool {
    let Ok(file) = open_directory(dir) else {
        return false;
    };
    let mut info = FILE_CASE_SENSITIVE_INFO::default();
    // SAFETY: file is live. The buffer and its size match FileCaseSensitiveInfo.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileCaseSensitiveInfo,
            (&raw mut info).cast(),
            size_of_val(&info) as u32,
        )
    };
    ok != 0 && info.Flags & FILE_CS_FLAG_CASE_SENSITIVE_DIR != 0
}

// Match gateway/control_socket.py's windows_pipe_name on normal Windows drives.
// Keep the canonical spelling when the filesystem distinguishes case.
fn pipe_name(home: &Path) -> io::Result<String> {
    let path = home.to_str().ok_or_else(refused)?;
    let mut normalized = path
        .strip_prefix("\\\\?\\")
        .unwrap_or(path)
        .replace('/', "\\");
    if !home.ancestors().skip(1).any(case_sensitive) {
        normalized = normalized.to_lowercase();
    }
    let hash = hermes_core::audit_ledger::sha256_hex(normalized.as_bytes());
    Ok(format!(r"\\.\pipe\hermes-gateway-{}", &hash[..16]))
}

fn descriptor() -> io::Result<Descriptor> {
    let sid = current_user()?;
    Descriptor::parse(&format!("O:{sid}D:P(A;;FA;;;{sid})"))
}

/// Keep the name claimed continuously. A fresh handle for each connection
/// prevents a previous client's buffered bytes or EOF reaching its successor.
pub struct Listener {
    name: String,
    next: NamedPipeServer,
}

impl Listener {
    /// A client that left before this call still yields its stream, which
    /// reads as closed.
    pub async fn accept(&mut self) -> io::Result<NamedPipeServer> {
        self.next.connect().await?;
        let next = create(&self.name, false)?;
        Ok(std::mem::replace(&mut self.next, next))
    }
}

/// Only the initial listener may claim a new profile.
pub fn bind(home: &Path) -> io::Result<Listener> {
    let name = pipe_name(&canonical_home(home)?)?;
    let next = create(&name, true)?;
    Ok(Listener { name, next })
}

fn create(name: &str, first: bool) -> io::Result<NamedPipeServer> {
    let security = descriptor()?;
    let mut attributes = security.attributes();
    // SAFETY: the descriptor and SECURITY_ATTRIBUTES live through CreateNamedPipeW.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(name, (&raw mut attributes).cast())
    }
}

#[derive(Debug, PartialEq)]
struct Identity {
    sid: String,
    logon: (i32, u32),
    session: u32,
    elevated: bool,
    /// The mandatory label's RID, so a lower-integrity process of the same
    /// user, such as a sandboxed one, cannot pose as either peer.
    integrity: u32,
}

fn identity(token: &OwnedHandle) -> io::Result<Identity> {
    let mut stats = TOKEN_STATISTICS::default();
    let mut session = 0u32;
    let mut elevation = TOKEN_ELEVATION::default();
    for (class, data, size) in [
        (
            TokenStatistics,
            (&raw mut stats).cast(),
            size_of_val(&stats),
        ),
        (
            TokenSessionId,
            (&raw mut session).cast(),
            size_of_val(&session),
        ),
        (
            TokenElevation,
            (&raw mut elevation).cast(),
            size_of_val(&elevation),
        ),
    ] {
        let mut written = 0;
        // SAFETY: each class is paired with a live, aligned buffer of its exact
        // Win32 type and size. The token is open for TOKEN_QUERY throughout.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        if unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                class,
                data,
                size as u32,
                &mut written,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        require_verified(written as usize == size)?;
    }
    // TOKEN_MANDATORY_LABEL (16 bytes) and its SID (at most 68 bytes), 8-byte
    // aligned for the pointer it holds.
    let mut label = [0u64; 16];
    let mut written = 0;
    // SAFETY: label is a live, aligned buffer of the size passed. The token is
    // open for TOKEN_QUERY throughout.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let read = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenIntegrityLevel,
            label.as_mut_ptr().cast(),
            size_of_val(&label) as u32,
            &mut written,
        )
    } != 0;
    let header = size_of::<TOKEN_MANDATORY_LABEL>() as u32;
    require_verified(read && written >= header)?;
    // SAFETY: on success label starts with a TOKEN_MANDATORY_LABEL whose SID
    // lies in label. The RID is the SID's last sub-authority.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let integrity = unsafe {
        let sid = (*label.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
        let last = u32::from(*GetSidSubAuthorityCount(sid)).checked_sub(1);
        *GetSidSubAuthority(sid, last.ok_or_else(refused)?)
    };
    Ok(Identity {
        sid: user_from_token(token, &mut [0u64; 16])?,
        logon: (
            stats.AuthenticationId.HighPart,
            stats.AuthenticationId.LowPart,
        ),
        session,
        elevated: elevation.TokenIsElevated != 0,
        integrity,
    })
}

/// Keep the verified peer's process and token alive until this exchange ends.
pub struct Peer {
    pub pid: u32,
    process: OwnedHandle,
    _token: OwnedHandle,
}

impl Peer {
    /// A process whose handle has been signalled has already exited.
    pub fn is_alive(&self) -> bool {
        // SAFETY: process is live as a handle with SYNCHRONIZE access.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe { WaitForSingleObject(self.process.as_raw_handle(), 0) == WAIT_TIMEOUT }
    }
}

fn peer(pipe: &impl AsRawHandle, server: bool) -> io::Result<Peer> {
    let mut pid = 0;
    let get_pid = if server {
        GetNamedPipeServerProcessId
    } else {
        GetNamedPipeClientProcessId
    };
    // SAFETY: the connected pipe and the output buffer are live throughout.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let found = unsafe { get_pid(pipe.as_raw_handle(), &mut pid) };
    require_verified(found != 0 && pid != 0)?;
    // SAFETY: OpenProcess validates the PID and returns an owned handle or null.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let raw: HANDLE = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    require_verified(!raw.is_null())?;
    // SAFETY: the non-null result above has a single owner.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let process = unsafe { OwnedHandle::from_raw_handle(raw) };
    let token = process_token(Some(process.as_raw_handle()))?;
    let current = process_token(None)?;
    require_verified(identity(&token)? == identity(&current)?)?;
    let peer = Peer {
        pid,
        process,
        _token: token,
    };
    require_verified(peer.is_alive())?;
    Ok(peer)
}

/// Check the client before dispatching even a discovery request.
pub fn verify_client(pipe: &NamedPipeServer) -> io::Result<Peer> {
    peer(pipe, false)
}

/// A bounded reply and the verified server that sent it.
pub struct Reply {
    pub line: Vec<u8>,
    pub server: Peer,
}

/// Maximum size of a control request or reply, including the newline.
pub const MAX_LINE: usize = 64 << 10;

async fn exchange_inner(name: &str, request: &[u8]) -> io::Result<Reply> {
    let mut pipe = loop {
        match ClientOptions::new()
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(name)
        {
            Ok(pipe) => break pipe,
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(e) => return Err(e),
        }
    };
    let server = peer(&pipe, true)?;
    let current = Current::read(&pipe).map_err(|_| refused())?;
    let expected = descriptor()?;
    require_verified(current.matches(&expected)? && server.is_alive())?;
    pipe.write_all(request).await?;
    let mut reply = Vec::new();
    let mut reader = BufReader::new(pipe.take(MAX_LINE as u64 + 1));
    reader.read_until(b'\n', &mut reply).await?;
    if reply.len() > MAX_LINE || !reply.ends_with(b"\n") {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Reply {
        line: reply,
        server,
    })
}

/// One newline-framed request. Both the CLI and the desktop call this from
/// synchronous code, sometimes on a thread already hosting a Tokio runtime.
pub fn exchange(home: &Path, request: &[u8], timeout: Duration) -> io::Result<Reply> {
    if request.len() > MAX_LINE
        || request
            .strip_suffix(b"\n")
            .is_none_or(|line| line.contains(&b'\n'))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let name = pipe_name(&canonical_home(home)?)?;
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .spawn_scoped(scope, || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?;
                rt.block_on(async {
                    tokio::time::timeout(timeout, exchange_inner(&name, request))
                        .await
                        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
                })
            })?
            .join()
            .map_err(|_| io::Error::other("the gateway control thread stopped"))?
    })
}

#[cfg(test)]
mod tests {
    use std::ptr::{null, null_mut};
    use std::time::Instant;

    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::Security::{
        CreateWellKnownSid, DuplicateTokenEx, SecurityImpersonation, SetTokenInformation,
        TokenPrimary, WinLowLabelSid, SID_AND_ATTRIBUTES, TOKEN_ADJUST_DEFAULT,
        TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::SystemServices::SE_GROUP_INTEGRITY;
    use windows_sys::Win32::System::Threading::{
        CreateProcessAsUserW, GetCurrentProcess, GetExitCodeProcess, OpenProcessToken,
        TerminateProcess, CREATE_NO_WINDOW, PROCESS_INFORMATION, STARTUPINFOW,
    };

    use super::*;

    /// This process's token lowered to low integrity, as a sandbox would hold.
    fn low_token() -> OwnedHandle {
        let (mut ours, mut low) = (null_mut(), null_mut());
        // A SID is at most 68 bytes.
        let mut sid = [0u32; 17];
        let mut size = size_of_val(&sid) as u32;
        // SAFETY: every pointer is to a live local of the size passed, and each
        // handle is owned once. The label's SID outlives the call reading it.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            assert_ne!(
                OpenProcessToken(GetCurrentProcess(), TOKEN_DUPLICATE, &mut ours),
                0
            );
            let ours = OwnedHandle::from_raw_handle(ours);
            assert_ne!(
                DuplicateTokenEx(
                    ours.as_raw_handle(),
                    TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT,
                    null(),
                    SecurityImpersonation,
                    TokenPrimary,
                    &mut low,
                ),
                0
            );
            let low = OwnedHandle::from_raw_handle(low);
            assert_ne!(
                CreateWellKnownSid(
                    WinLowLabelSid,
                    null_mut(),
                    sid.as_mut_ptr().cast(),
                    &mut size
                ),
                0
            );
            let label = TOKEN_MANDATORY_LABEL {
                Label: SID_AND_ATTRIBUTES {
                    Sid: sid.as_mut_ptr().cast(),
                    Attributes: SE_GROUP_INTEGRITY as u32,
                },
            };
            assert_ne!(
                SetTokenInformation(
                    low.as_raw_handle(),
                    TokenIntegrityLevel,
                    (&raw const label).cast(),
                    size_of_val(&label) as u32 + size,
                ),
                0
            );
            low
        }
    }

    /// A PowerShell process of this user, logon and session at low integrity.
    struct LowChild(OwnedHandle);

    impl LowChild {
        fn run(script: &str) -> Self {
            let mut command: Vec<u16> =
                format!("powershell.exe -NoProfile -NonInteractive -Command \"{script}\"\0")
                    .encode_utf16()
                    .collect();
            let token = low_token();
            let startup = STARTUPINFOW {
                cb: size_of::<STARTUPINFOW>() as u32,
                ..Default::default()
            };
            let mut child = PROCESS_INFORMATION::default();
            // SAFETY: the command line is a live, mutable, NUL-terminated buffer
            // and the other pointers are to live locals. Each returned handle is
            // owned once.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            unsafe {
                assert_ne!(
                    CreateProcessAsUserW(
                        token.as_raw_handle(),
                        null(),
                        command.as_mut_ptr(),
                        null(),
                        null(),
                        0,
                        CREATE_NO_WINDOW,
                        null(),
                        null(),
                        &startup,
                        &mut child,
                    ),
                    0,
                    "{}",
                    io::Error::last_os_error()
                );
                drop(OwnedHandle::from_raw_handle(child.hThread));
                Self(OwnedHandle::from_raw_handle(child.hProcess))
            }
        }

        /// The exit code, once the script ends by itself.
        fn exit_code(&self) -> u32 {
            let mut code = 0;
            // SAFETY: the process handle is live and the code is a live local.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            unsafe {
                assert_eq!(
                    WaitForSingleObject(self.0.as_raw_handle(), 20_000),
                    WAIT_OBJECT_0
                );
                assert_ne!(GetExitCodeProcess(self.0.as_raw_handle(), &mut code), 0);
            }
            code
        }
    }

    impl Drop for LowChild {
        fn drop(&mut self) {
            // SAFETY: the process handle is live. Ending an ended process fails
            // harmlessly.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            unsafe { TerminateProcess(self.0.as_raw_handle(), 1) };
        }
    }

    /// The name .NET takes: without the `\\.\pipe\` prefix.
    fn short_name(home: &Path) -> String {
        let name = pipe_name(&canonical_home(home).unwrap()).unwrap();
        name.trim_start_matches(r"\\.\pipe\").to_owned()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_low_integrity_client_of_the_same_user_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut listener = bind(dir.path()).unwrap();
        // Low integrity may not write up, so the client attaches to read.
        let _client = LowChild::run(&format!(
            "$c = New-Object IO.Pipes.NamedPipeClientStream('.', '{}', 'In'); \
             $c.Connect(30000); $c.ReadByte()",
            short_name(dir.path())
        ));
        let server = tokio::time::timeout(Duration::from_secs(30), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let error = verify_client(&server).err().expect("low integrity client");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error:?}");
    }

    #[test]
    fn a_low_integrity_listener_of_the_same_user_receives_no_request() {
        let dir = tempfile::tempdir().unwrap();
        let sid = current_user().unwrap();
        // The owner-only descriptor a real gateway uses: only identity differs.
        let listener = LowChild::run(&format!(
            "$s = New-Object IO.Pipes.PipeSecurity; \
             $s.SetSecurityDescriptorSddlForm('O:{sid}D:P(A;;FA;;;{sid})'); \
             $p = New-Object IO.Pipes.NamedPipeServerStream('{}', 'InOut', 1, 'Byte', 'None', 0, 0, $s); \
             $b = -1; try {{ $p.WaitForConnection(); $b = $p.ReadByte() }} catch {{}}; exit ($b + 1)",
            short_name(dir.path())
        ));
        let deadline = Instant::now() + Duration::from_secs(30);
        let error = loop {
            let error = exchange(dir.path(), b"identify\n", Duration::from_secs(3))
                .err()
                .expect("low integrity listener");
            if error.kind() != io::ErrorKind::NotFound {
                break error;
            }
            assert!(Instant::now() < deadline, "the listener never started");
            std::thread::sleep(Duration::from_millis(50));
        };
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error:?}");
        // The client left, or it read end of file: never the first byte of a request.
        assert_eq!(listener.exit_code(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_listener_without_the_owner_only_descriptor_receives_no_request() {
        let dir = tempfile::tempdir().unwrap();
        let name = pipe_name(&canonical_home(dir.path()).unwrap()).unwrap();
        let mut server = ServerOptions::new()
            .first_pipe_instance(true)
            .create(name)
            .unwrap();
        let home = dir.path().to_owned();
        let request = tokio::task::spawn_blocking(move || {
            exchange(&home, b"identify\n", Duration::from_secs(3))
        });
        // The client may leave before or after this end accepts it.
        let connected = server.connect().await.is_ok();
        let mut first = [0; 1];
        assert!(!connected || !matches!(server.read(&mut first).await, Ok(1)));
        let error = request.await.unwrap().err().expect("unverified listener");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error:?}");
    }

    #[test]
    fn invalid_request_frames_and_non_directories_never_open_a_pipe() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("ordinary-file");
        std::fs::write(&file, b"untouched").unwrap();
        for data in [
            vec![],
            b"missing terminator".to_vec(),
            b"one\ntwo\n".to_vec(),
            vec![b'\n'; MAX_LINE + 1],
        ] {
            let err = exchange(&file, &data, Duration::from_secs(2))
                .err()
                .unwrap();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        }
        let err = exchange(&file, b"identify\n", Duration::from_secs(2))
            .err()
            .unwrap();
        assert_eq!(err.kind(), io::ErrorKind::NotADirectory);
        assert_eq!(std::fs::read(file).unwrap(), b"untouched");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn frames_include_the_terminator_in_the_limit_and_reject_overflow() {
        let dir = tempfile::tempdir().unwrap();
        let mut listener = bind(dir.path()).unwrap();
        for size in [MAX_LINE, MAX_LINE + 1] {
            let home = dir.path().to_owned();
            let task = tokio::task::spawn_blocking(move || {
                let mut request = vec![b'a'; MAX_LINE];
                request[MAX_LINE - 1] = b'\n';
                exchange(&home, &request, Duration::from_secs(5))
            });
            let mut stream = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut request = vec![0; MAX_LINE];
            stream.read_exact(&mut request).await.unwrap();
            assert_eq!(request.last(), Some(&b'\n'));
            let mut bytes = vec![b'b'; size];
            bytes[size - 1] = b'\n';
            stream.write_all(&bytes).await.unwrap();
            let result = task.await.unwrap();
            if size == MAX_LINE {
                assert_eq!(result.unwrap().line, bytes);
            } else {
                assert_eq!(result.err().unwrap().kind(), io::ErrorKind::InvalidData);
            }
        }
    }

    #[tokio::test]
    async fn busy_listener_stops_retrying_at_the_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let _listener = bind(dir.path()).unwrap();
        let name = pipe_name(&canonical_home(dir.path()).unwrap()).unwrap();
        let _occupied = ClientOptions::new().open(name).unwrap();
        let err = exchange(dir.path(), b"identify\n", Duration::from_millis(80))
            .err()
            .unwrap();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    #[tokio::test]
    async fn a_client_that_left_unserved_does_not_stop_the_next_accept() {
        let dir = tempfile::tempdir().unwrap();
        let mut listener = bind(dir.path()).unwrap();
        let name = pipe_name(&canonical_home(dir.path()).unwrap()).unwrap();
        drop(ClientOptions::new().open(&name).unwrap());
        let wait = Duration::from_secs(5);
        let mut gone = tokio::time::timeout(wait, listener.accept())
            .await
            .unwrap()
            .unwrap();
        assert!(!matches!(gone.read(&mut [0; 1]).await, Ok(1)));
        let _client = ClientOptions::new().open(&name).unwrap();
        tokio::time::timeout(wait, listener.accept())
            .await
            .unwrap()
            .unwrap();
    }

    #[test]
    fn an_ordinary_file_proves_neither_a_peer_nor_an_identity() {
        let file = tempfile::tempfile().unwrap();
        let err = peer(&file, true).err().expect("not a named pipe");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        let handle = OwnedHandle::from(file);
        assert!(identity(&handle).is_err());
    }

    #[test]
    fn a_low_integrity_token_of_this_user_differs_only_in_integrity() {
        let ours = identity(&process_token(None).unwrap()).unwrap();
        // Medium (0x2000) or above: tests never run at low integrity.
        assert!(ours.integrity >= 0x2000, "{ours:?}");
        let low = identity(&low_token()).unwrap();
        assert_eq!(
            low,
            Identity {
                integrity: 0x1000,
                ..ours
            }
        );
    }

    #[test]
    fn discovery_requires_private_atomic_records_before_attaching() {
        use windows_sys::Win32::System::SystemServices::FILE_PERSISTENT_ACLS;
        for flags in [0, FILE_PERSISTENT_ACLS, FILE_SUPPORTS_HARD_LINKS] {
            assert_eq!(
                check_profile_volume(flags).unwrap_err().kind(),
                io::ErrorKind::Unsupported
            );
        }
        check_profile_volume(FILE_PERSISTENT_ACLS | FILE_SUPPORTS_HARD_LINKS).unwrap();
    }

    #[test]
    fn local_names_are_profile_specific_and_match_the_upstream_normalisation() {
        let plain = pipe_name(Path::new(r"C:\Users\Example\Agent")).unwrap();
        assert_eq!(
            plain,
            pipe_name(Path::new(r"\\?\C:\USERS\EXAMPLE\Agent")).unwrap()
        );
        assert_ne!(
            plain,
            pipe_name(Path::new(r"C:\Users\Other\Agent")).unwrap()
        );
        assert!(check_drive(Path::new(r"\\host\share\Agent")).is_err());
        assert!(check_drive(Path::new(r"\\?\UNC\host\share\Agent")).is_err());
        assert!(check_drive(Path::new("relative")).is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn both_ends_check_identity_and_the_listener_keeps_its_claim() {
        let dir = tempfile::tempdir().unwrap();
        let mut listener = bind(dir.path()).unwrap();
        assert!(bind(dir.path()).is_err());
        for _ in 0..12 {
            let home = dir.path().to_path_buf();
            let request = tokio::task::spawn_blocking(move || {
                exchange(&home, b"identify\n", Duration::from_secs(3))
            });
            let mut server = tokio::time::timeout(Duration::from_secs(4), listener.accept())
                .await
                .unwrap()
                .unwrap();

            let mut buf = [0; 9];
            assert!(bind(dir.path()).is_err());
            server.read_exact(&mut buf).await.unwrap();
            assert_eq!(buf, *b"identify\n");
            assert!(verify_client(&server).unwrap().is_alive());
            server.write_all(b"ready\n").await.unwrap();
            let reply = request.await.unwrap().unwrap();
            assert_eq!(reply.line, b"ready\n");
            assert_eq!(reply.server.pid, std::process::id());
            server.disconnect().unwrap();
        }
    }
}
