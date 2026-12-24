//! The local endpoint the daemon listens on: a named pipe on Windows, a Unix socket elsewhere.
//! Every message is one JSON object on one line.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use interprocess::local_socket::{prelude::*, GenericFilePath, Listener, ListenerOptions, Stream};
use serde::{de::DeserializeOwned, Serialize};

use crate::protocol::{Reply, Request};

/// How long the command line waits for a daemon it just started (child plan C3).
pub const DAEMON_START_WAIT: Duration = Duration::from_secs(3);
/// The longest message read from the endpoint, in bytes: well over the largest settings (see
/// speech_host.rs's `CONFIG_LIMIT`).
const MAX_LINE: usize = 8 * 1024 * 1024;

pub fn listen_at(endpoint: &str) -> io::Result<Listener> {
    let name = endpoint.to_fs_name::<GenericFilePath>()?;
    #[cfg(unix)]
    {
        if let Some(dir) = std::path::Path::new(endpoint).parent() {
            std::fs::create_dir_all(dir)?;
        }
        // The caller has already made sure no daemon answers on this socket, so a file that is
        // still there is a leftover from a crash and may be replaced.
        ListenerOptions::new().name(name).try_overwrite(true).create_sync()
    }
    #[cfg(windows)]
    {
        // Only this user may open the pipe (the default lets everyone read it). The first
        // instance is created with FILE_FLAG_FIRST_PIPE_INSTANCE by interprocess, so a pipe of
        // this name made by anyone else first makes this fail instead of sharing the name.
        use interprocess::os::windows::local_socket::ListenerOptionsExt;
        ListenerOptions::new().name(name).security_descriptor(owner::only_this_user()?).create_sync()
    }
    #[cfg(not(any(unix, windows)))]
    {
        ListenerOptions::new().name(name).create_sync()
    }
}

pub fn connect_at(endpoint: &str) -> io::Result<Stream> {
    #[cfg(windows)]
    {
        connect_checked(endpoint, owner::process_is_ours)
    }
    #[cfg(not(windows))]
    {
        // The socket sits in a directory only this user can enter (XDG_RUNTIME_DIR or the data dir).
        Stream::connect(endpoint.to_fs_name::<GenericFilePath>()?)
    }
}

/// Windows pipe names are machine-wide, so another user's process can make one with the
/// daemon's name first. Connects, and talks only to a pipe whose server is a process of this
/// user: nothing is written before that is known (a server cannot act as its client before it has
/// read from the pipe).
#[cfg(windows)]
fn connect_checked(endpoint: &str, is_ours: impl Fn(u32) -> bool) -> io::Result<Stream> {
    let stream = Stream::connect(endpoint.to_fs_name::<GenericFilePath>()?)?;
    let server = stream.peer_creds()?.pid();
    if server.is_some_and(is_ours) {
        Ok(stream)
    } else {
        Err(io::Error::new(io::ErrorKind::PermissionDenied, "the pipe belongs to another user"))
    }
}

/// Who owns a process, and a security descriptor that lets only this user in.
#[cfg(windows)]
pub(crate) mod owner {
    use std::ffi::c_void;
    use std::io;
    use std::ptr;

    use interprocess::os::windows::security_descriptor::{
        AsSecurityDescriptorExt, BorrowedSecurityDescriptor, SecurityDescriptor,
    };
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{EqualSid, GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    struct Owned(HANDLE);

    impl Drop for Owned {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }

    /// The process's TOKEN_USER, in a buffer aligned for it (the SID points into the buffer).
    fn token_user(process: HANDLE) -> io::Result<Vec<u64>> {
        let mut token: HANDLE = ptr::null_mut();
        if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = Owned(token);
        let mut len = 0u32;
        unsafe { GetTokenInformation(token.0, TokenUser, ptr::null_mut(), 0, &mut len) };
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        if unsafe { GetTokenInformation(token.0, TokenUser, buf.as_mut_ptr().cast(), len, &mut len) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(buf)
    }

    fn sid(token_user: &[u64]) -> *mut c_void {
        unsafe { (*token_user.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }

    fn this_user() -> io::Result<Vec<u64>> {
        // GetCurrentProcess is a pseudo handle: nothing to close.
        token_user(unsafe { GetCurrentProcess() })
    }

    /// True when process `pid` runs as this user. False when that cannot be found out.
    pub fn process_is_ours(pid: u32) -> bool {
        let Ok(mine) = this_user() else { return false };
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            return false;
        }
        let process = Owned(process);
        let Ok(theirs) = token_user(process.0) else { return false };
        unsafe { EqualSid(sid(&mine), sid(&theirs)) != 0 }
    }

    /// Full access for this user, and for nobody else.
    pub fn only_this_user() -> io::Result<SecurityDescriptor> {
        let mine = this_user()?;
        let mut text: *mut u16 = ptr::null_mut();
        if unsafe { ConvertSidToStringSidW(sid(&mine), &mut text) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let user = {
            let len = (0..).take_while(|&i| unsafe { *text.add(i) } != 0).count();
            let s = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) });
            unsafe { LocalFree(text.cast()) };
            s
        };
        let sddl: Vec<u16> = format!("D:P(A;;GA;;;{user})").encode_utf16().chain(std::iter::once(0)).collect();
        let mut sd: *mut c_void = ptr::null_mut();
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let owned = unsafe { BorrowedSecurityDescriptor::from_ptr(sd) }.to_owned_sd();
        unsafe { LocalFree(sd) };
        owned
    }
}

/// Writes `value` as one line.
pub fn write_line<W: Write, T: Serialize>(w: &mut W, value: &T) -> io::Result<()> {
    let mut text = serde_json::to_vec(value).map_err(io::Error::other)?;
    text.push(b'\n');
    w.write_all(&text)?;
    w.flush()
}

/// Reads one line and parses it. `Ok(None)` at end of input. A line over `MAX_LINE` is an error
/// of its own (`InvalidInput`): what follows is the rest of it, so the connection is of no more use.
pub fn read_line<R: BufRead, T: DeserializeOwned>(r: &mut R) -> io::Result<Option<T>> {
    let mut line = Vec::new();
    loop {
        line.clear();
        if r.by_ref().take(MAX_LINE as u64 + 1).read_until(b'\n', &mut line)? == 0 {
            return Ok(None);
        }
        if line.len() > MAX_LINE {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "the message is too long"));
        }
        if !line.trim_ascii().is_empty() {
            break;
        }
    }
    serde_json::from_slice(&line).map(Some).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Sends one request and waits for its reply.
pub fn request_at(endpoint: &str, req: &Request) -> io::Result<Reply> {
    let stream = connect_at(endpoint)?;
    let mut reader = BufReader::new(stream);
    write_line(reader.get_mut(), req)?;
    read_line(&mut reader)?.ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "daemon closed the connection"))
}

/// True if a daemon answers `status` on the endpoint.
pub fn daemon_answers(endpoint: &str) -> bool {
    matches!(request_at(endpoint, &Request::Status), Ok(Reply::Status { .. }))
}

/// Starts `vtype daemon` detached from this process, unless one already answers, and waits up to
/// three seconds for it.
pub fn ensure_daemon(endpoint: &str) -> Result<()> {
    if daemon_answers(endpoint) {
        return Ok(());
    }
    spawn_daemon().context("could not start the vtype daemon")?;
    let deadline = Instant::now() + DAEMON_START_WAIT;
    while Instant::now() < deadline {
        if daemon_answers(endpoint) {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(100));
    }
    anyhow::bail!("the vtype daemon did not answer within {} seconds", DAEMON_START_WAIT.as_secs())
}

pub fn spawn_daemon() -> io::Result<()> {
    keep_std_handles_to_ourselves();
    let exe = std::env::current_exe()?;
    let mut cmd = Command::new(exe);
    cmd.arg("daemon").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    detach(&mut cmd);
    match cmd.spawn() {
        Ok(_) => Ok(()),
        #[cfg(windows)]
        Err(_) => {
            // The job this process runs in (Chrome's, for the host) may forbid breaking away.
            // Start it inside the job instead; it then lives as long as the job does.
            use std::os::windows::process::CommandExt;
            let mut cmd = Command::new(std::env::current_exe()?);
            cmd.arg("daemon")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
            cmd.spawn().map(|_| ())
        }
        #[cfg(not(windows))]
        Err(e) => Err(e),
    }
}

#[cfg(windows)]
const DETACHED_PROCESS: u32 = 0x0000_0008;
#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

/// Windows starts children with every inheritable handle of the parent. When the host (whose
/// stdin/stdout are Chrome's pipes) starts the daemon, the daemon would keep those pipes open for
/// its whole life, and Chrome would never see the host's end of the port close. So the std handles
/// are made non-inheritable first; the daemon gets its own (null) ones from `Stdio::null`.
#[cfg(windows)]
fn keep_std_handles_to_ourselves() {
    use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        unsafe {
            let handle = GetStdHandle(which);
            if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

/// On Unix, `Stdio::null` replaces the child's fds 0–2 and the rest are close-on-exec.
#[cfg(not(windows))]
fn keep_std_handles_to_ourselves() {}

#[cfg(windows)]
fn detach(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB);
}

#[cfg(unix)]
fn detach(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    // A new process group, so the terminal's Ctrl+C or Chrome closing the host does not reach it.
    cmd.process_group(0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::InputMode;

    pub(crate) fn test_endpoint(tag: &str) -> String {
        let unique = format!("vtype-test-{}-{}", tag, std::process::id());
        if cfg!(windows) {
            format!(r"\\.\pipe\{unique}")
        } else {
            std::env::temp_dir().join(format!("{unique}.sock")).to_string_lossy().into_owned()
        }
    }

    #[test]
    fn a_status_request_round_trips_over_the_endpoint() {
        let endpoint = test_endpoint("status");
        let listener = listen_at(&endpoint).unwrap();
        let server = thread::spawn(move || {
            let conn = listener.incoming().next().unwrap().unwrap();
            let mut reader = BufReader::new(conn);
            let req: Request = read_line(&mut reader).unwrap().unwrap();
            assert_eq!(req, Request::Status);
            write_line(
                reader.get_mut(),
                &Reply::Status { connected: false, recording: false, mode: InputMode::Normal, version: "0.1.0".into() },
            )
            .unwrap();
        });
        let reply = request_at(&endpoint, &Request::Status).unwrap();
        server.join().unwrap();
        assert_eq!(
            reply,
            Reply::Status { connected: false, recording: false, mode: InputMode::Normal, version: "0.1.0".into() }
        );
    }

    #[test]
    fn nobody_listening_is_an_error_not_a_hang() {
        let endpoint = test_endpoint("nobody");
        assert!(request_at(&endpoint, &Request::Status).is_err());
        assert!(!daemon_answers(&endpoint));
    }

    #[cfg(windows)]
    #[test]
    fn only_a_process_of_this_user_counts_as_ours() {
        assert!(owner::process_is_ours(std::process::id()));
        // The System process (pid 4) and the idle process (pid 0) are never this user's.
        assert!(!owner::process_is_ours(4));
        assert!(!owner::process_is_ours(0));
    }

    #[cfg(windows)]
    #[test]
    fn a_pipe_of_someone_else_is_left_before_anything_is_written() {
        // The server's process is what is asked about; when it is not this user's, the stream is
        // dropped without a write (connect_checked returns before handing it to anyone).
        let endpoint = test_endpoint("not-ours");
        let _listener = listen_at(&endpoint).unwrap();
        let asked = std::cell::Cell::new(None);
        let err = connect_checked(&endpoint, |pid| {
            asked.set(Some(pid));
            false
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(asked.get(), Some(std::process::id()));
    }

    #[cfg(windows)]
    #[test]
    fn the_name_cannot_be_taken_while_the_daemon_listens() {
        let endpoint = test_endpoint("first");
        let _listener = listen_at(&endpoint).unwrap();
        assert!(listen_at(&endpoint).is_err());
    }

    #[test]
    fn a_line_that_does_not_end_is_given_up() {
        // More than any request; without a line break it would be collected until memory runs out.
        let mut endless = BufReader::new(io::repeat(b'x').take(3 * MAX_LINE as u64));
        let err = read_line::<_, Request>(&mut endless).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(endless.into_inner().limit() > MAX_LINE as u64, "read on after giving up");
    }

    #[test]
    fn blank_lines_are_skipped() {
        let mut r = io::Cursor::new(b"\n\n{\"type\":\"stop\"}\n".to_vec());
        assert_eq!(read_line::<_, Request>(&mut r).unwrap(), Some(Request::Stop));
        assert_eq!(read_line::<_, Request>(&mut r).unwrap(), None);
    }
}
