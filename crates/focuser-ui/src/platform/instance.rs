//! Native startup uses the API bind to arbitrate, then verifies a duplicate
//! against Windows' owner of the connected socket before sending any request.
use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream},
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Context, ensure};
use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER, FILETIME, HANDLE, NO_ERROR},
        NetworkManagement::IpHelper::{
            GetExtendedTcpTable, MIB_TCP_STATE_ESTAB, MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID,
            TCP_TABLE_OWNER_PID_CONNECTIONS,
        },
        Networking::WinSock::AF_INET,
        System::{
            RemoteDesktop::ProcessIdToSessionId,
            Threading::{
                GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32,
                PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
            },
        },
    },
    core::PWSTR,
};

const TIMEOUT: Duration = Duration::from_secs(2);

pub(super) fn bind_api(login: bool, elevated: bool) -> anyhow::Result<Option<TcpListener>> {
    let endpoint = SocketAddrV4::new(Ipv4Addr::LOCALHOST, crate::api::API_PORT);
    let installed = crate::machine_install::machine_ui_path()?;
    bind_or_verify(endpoint, login, &installed, elevated)
}

fn bind_or_verify(
    endpoint: SocketAddrV4,
    login: bool,
    expected_image: &Path,
    require_elevated: bool,
) -> anyhow::Result<Option<TcpListener>> {
    match TcpListener::bind(endpoint) {
        Ok(listener) => Ok(Some(listener)),
        Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
            verify_duplicate(endpoint, login, expected_image, require_elevated).with_context(|| {
                format!("Focuser cannot start: API endpoint {endpoint} is occupied and a running Focuser instance could not be verified")
            })?;
            Ok(None)
        }
        Err(error) => {
            Err(error).with_context(|| format!("could not bind Focuser API at {endpoint}"))
        }
    }
}

fn verify_duplicate(
    endpoint: SocketAddrV4,
    login: bool,
    expected_image: &Path,
    require_elevated: bool,
) -> anyhow::Result<()> {
    let stream = TcpStream::connect_timeout(&endpoint.into(), TIMEOUT)?;
    verify_connection(
        stream,
        endpoint,
        login,
        expected_image,
        require_elevated,
        true,
    )
}

pub(crate) fn open_from_setup(allow_cold_start: bool) -> anyhow::Result<()> {
    let endpoint = SocketAddrV4::new(Ipv4Addr::LOCALHOST, crate::api::API_PORT);
    let installed = crate::machine_install::machine_ui_path()?;
    activate_for_setup(endpoint, &installed, allow_cold_start, || {
        super::slint_launch::start_installed_from_desktop(&installed)
    })
}

fn activate_for_setup(
    endpoint: SocketAddrV4,
    installed: &Path,
    allow_cold_start: bool,
    start: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let connect = || TcpStream::connect_timeout(&endpoint.into(), TIMEOUT);
    let stream = match connect() {
        Ok(stream) => stream,
        Err(error) if allow_cold_start && error.kind() == io::ErrorKind::ConnectionRefused => {
            start()?;
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                match connect() {
                    Ok(stream) => break stream,
                    Err(error)
                        if error.kind() == io::ErrorKind::ConnectionRefused
                            && Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    Err(error) => return Err(error).context("Focuser did not start"),
                }
            }
        }
        Err(error) => return Err(error).context("Could not reach the Focuser resident"),
    };
    // This is the same authenticated request sent by a Start Menu launch.
    stream.set_read_timeout(Some(Duration::from_secs(8)))?;
    verify_connection(stream, endpoint, false, installed, !allow_cold_start, true)
}

fn verify_connection(
    mut stream: TcpStream,
    endpoint: SocketAddrV4,
    login: bool,
    expected_image: &Path,
    require_elevated: bool,
    verify_account: bool,
) -> anyhow::Result<()> {
    let SocketAddr::V4(client) = stream.local_addr()? else {
        anyhow::bail!("expected an IPv4 loopback connection");
    };

    // A connection can finish its TCP handshake before the server accepts it.
    let deadline = Instant::now() + TIMEOUT;
    let pid = loop {
        if let Some(pid) = connection_owner(endpoint, client)? {
            break pid;
        }
        ensure!(
            Instant::now() < deadline,
            "Windows did not report the API connection owner"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    // SAFETY: A successful OpenProcess returns a handle owned by this caller.
    let process = Process(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }?);
    ensure!(
        session(pid)? == session(std::process::id())?,
        "API owner belongs to a different Windows session"
    );
    ensure!(
        process.image()? == expected_image,
        "API owner did not start from the protected Focuser installation"
    );
    ensure!(
        !verify_account || focuser_common::windows_shell::is_current_process_user(process.0)?,
        "API owner belongs to a different Windows account"
    );
    if require_elevated {
        ensure!(
            crate::windows_process_is_elevated(process.0)?,
            "API owner is not elevated"
        );
    }
    ensure!(
        connection_owner(endpoint, client)? == Some(pid),
        "API connection owner changed"
    );

    // Login duplicates must not pop up a window. Require an acknowledgement
    // over this same connection so an unfinished startup cannot count as success.
    stream.set_write_timeout(Some(TIMEOUT))?;
    if stream.read_timeout()?.is_none() {
        stream.set_read_timeout(Some(TIMEOUT))?;
    }
    let request: &[u8] = if login {
        b"GET /api/status HTTP/1.0\r\n\r\n"
    } else {
        super::tray::grant_foreground(pid);
        b"GET /api/show HTTP/1.0\r\n\r\n"
    };
    stream.write_all(request)?;
    let mut status = [0; 13];
    stream.read_exact(&mut status)?;
    ensure!(
        &status == b"HTTP/1.1 200 ",
        "existing Focuser API did not acknowledge startup"
    );
    Ok(())
}

pub(super) fn connection_owner(
    server: SocketAddrV4,
    client: SocketAddrV4,
) -> io::Result<Option<u32>> {
    let mut size = 0;
    let mut buffer = Vec::<u32>::new();
    for _ in 0..4 {
        let pointer = (!buffer.is_empty()).then(|| buffer.as_mut_ptr().cast());
        // SAFETY: The optional buffer has u32 alignment and at least size
        // writable bytes. A null pointer requests the required size.
        let result = unsafe {
            GetExtendedTcpTable(
                pointer,
                &mut size,
                false,
                AF_INET.0.into(),
                TCP_TABLE_OWNER_PID_CONNECTIONS,
                0,
            )
        };
        if result == ERROR_INSUFFICIENT_BUFFER.0 {
            buffer.resize((size as usize).div_ceil(size_of::<u32>()), 0);
            continue;
        }
        if result != NO_ERROR.0 {
            return Err(io::Error::from_raw_os_error(result as i32));
        }
        let offset = std::mem::offset_of!(MIB_TCPTABLE_OWNER_PID, table);
        let count = buffer.first().copied().unwrap_or(0) as usize;
        if count
            > (buffer.len() * size_of::<u32>()).saturating_sub(offset)
                / size_of::<MIB_TCPROW_OWNER_PID>()
        {
            return Err(io::Error::other("invalid Windows TCP table size"));
        }

        for index in 0..count {
            // SAFETY: Bounds were checked above. Windows returned initialized
            // rows of u32 fields in this buffer.
            let row = unsafe {
                buffer
                    .as_ptr()
                    .cast::<u8>()
                    .add(offset)
                    .cast::<MIB_TCPROW_OWNER_PID>()
                    .add(index)
                    .read_unaligned()
            };
            if row.dwState == MIB_TCP_STATE_ESTAB.0 as u32
                && row.dwLocalAddr.to_ne_bytes() == server.ip().octets()
                && row.dwRemoteAddr.to_ne_bytes() == client.ip().octets()
                && u16::from_be(row.dwLocalPort as u16) == server.port()
                && u16::from_be(row.dwRemotePort as u16) == client.port()
                && row.dwOwningPid != 0
            {
                return Ok(Some(row.dwOwningPid));
            }
        }
        return Ok(None);
    }
    Err(io::Error::other("Windows TCP table kept changing"))
}

pub(super) fn session(pid: u32) -> windows::core::Result<u32> {
    let mut id = 0;
    // SAFETY: id is a valid output pointer.
    unsafe { ProcessIdToSessionId(pid, &mut id) }?;
    Ok(id)
}

pub(super) struct Process(pub(super) HANDLE);

impl Process {
    pub(super) fn creation_time(&self) -> windows::core::Result<u64> {
        let (mut created, mut exited, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        // SAFETY: The handle is live, and each FILETIME has its own output slot.
        unsafe { GetProcessTimes(self.0, &mut created, &mut exited, &mut kernel, &mut user) }?;
        Ok((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }

    pub(super) fn image(&self) -> windows::core::Result<PathBuf> {
        let mut path = vec![0u16; 32_768];
        let mut len = path.len() as u32;
        // SAFETY: The process handle is live and path has len writable units.
        unsafe {
            QueryFullProcessImageNameW(
                self.0,
                PROCESS_NAME_WIN32,
                PWSTR(path.as_mut_ptr()),
                &mut len,
            )
        }?;
        Ok(std::ffi::OsString::from_wide(&path[..len as usize]).into())
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // SAFETY: Process exclusively owns this handle.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listen() -> (TcpListener, SocketAddrV4) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let SocketAddr::V4(endpoint) = listener.local_addr().unwrap() else {
            panic!("expected an IPv4 listener");
        };
        (listener, endpoint)
    }

    #[test]
    fn duplicate_signals_only_the_verified_instance() {
        for (login, expected) in [(false, "/api/show"), (true, "/api/status")] {
            let (listener, endpoint) = listen();
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(TIMEOUT)).unwrap();
                let request = format!("GET {expected} HTTP/1.0\r\n\r\n");
                let mut received = vec![0; request.len()];
                stream.read_exact(&mut received).unwrap();
                assert_eq!(received, request.as_bytes());
                stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
            });
            let image = std::env::current_exe().unwrap();
            assert!(
                bind_or_verify(endpoint, login, &image, false)
                    .unwrap()
                    .is_none()
            );
            server.join().unwrap();
        }
    }

    #[test]
    fn unrelated_listener_receives_no_request() {
        let (listener, endpoint) = listen();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(TIMEOUT)).unwrap();
            assert_eq!(stream.read(&mut [0]).unwrap(), 0);
        });
        let installed = crate::machine_install::machine_ui_path().unwrap();
        let error = bind_or_verify(endpoint, false, &installed, false).unwrap_err();
        assert!(format!("{error:#}").contains("owner did not start from the protected"));
        server.join().unwrap();
    }

    #[test]
    fn setup_does_not_launch_over_an_unrelated_listener() {
        let (listener, endpoint) = listen();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(TIMEOUT)).unwrap();
            assert_eq!(stream.read(&mut [0]).unwrap(), 0);
        });
        let installed = crate::machine_install::machine_ui_path().unwrap();
        let error = activate_for_setup(endpoint, &installed, true, || {
            panic!("setup must not start another process on an occupied endpoint")
        })
        .unwrap_err();
        assert!(format!("{error:#}").contains("owner did not start from the protected"));
        server.join().unwrap();
    }

    #[test]
    fn setup_activates_an_existing_resident_without_launching_a_process() {
        let (listener, endpoint) = listen();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(TIMEOUT)).unwrap();
            let mut request = [0; b"GET /api/show HTTP/1.0\r\n\r\n".len()];
            stream.read_exact(&mut request).unwrap();
            assert_eq!(&request, b"GET /api/show HTTP/1.0\r\n\r\n");
            stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
        });
        let image = std::env::current_exe().unwrap();
        activate_for_setup(endpoint, &image, true, || {
            panic!("setup must activate an existing instance without launching")
        })
        .unwrap();
        server.join().unwrap();
    }

    #[test]
    fn owner_without_a_working_api_is_a_startup_failure() {
        let (listener, endpoint) = listen();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(TIMEOUT)).unwrap();
            let mut request = [0; b"GET /api/status HTTP/1.0\r\n\r\n".len()];
            stream.read_exact(&mut request).unwrap();
            stream
                .write_all(b"HTTP/1.1 503 Service Unavailable\r\n\r\n")
                .unwrap();
        });
        let image = std::env::current_exe().unwrap();
        let error = bind_or_verify(endpoint, true, &image, false).unwrap_err();
        assert!(format!("{error:#}").contains("did not acknowledge startup"));
        server.join().unwrap();
    }

    #[test]
    fn available_port_starts_a_new_instance() {
        let image = std::env::current_exe().unwrap();
        let endpoint = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0);
        assert!(
            bind_or_verify(endpoint, false, &image, false)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn listener_ownership_survives_the_serving_worker_and_releases_on_exit() {
        let (owner, endpoint) = listen();
        let worker = owner.try_clone().unwrap();
        drop(worker);
        assert!(TcpListener::bind(endpoint).is_err());
        drop(owner);
        // Winsock may still report the endpoint in use just after the last handle closes.
        let deadline = Instant::now() + TIMEOUT;
        let replacement = loop {
            match TcpListener::bind(endpoint) {
                Ok(listener) => break listener,
                Err(error)
                    if error.kind() == io::ErrorKind::AddrInUse && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(error) => {
                    panic!("could not rebind {endpoint} after dropping the owner: {error}")
                }
            }
        };
        assert!(TcpListener::bind(endpoint).is_err());
        drop(replacement);
    }
}
