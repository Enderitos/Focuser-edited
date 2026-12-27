//! One private, on-demand Slint process and its command channel.
use super::{
    instance,
    slint_backend::{Backend, Reply, Request, dispatch},
    slint_launch,
    slint_startup::Timing,
    slint_websites,
    tray::{grant_foreground, notify_window_open_failed},
};
use crate::AppState;
use anyhow::{Context, Result, ensure};
use focuser_common::types::{EntityId, new_id};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    os::windows::io::AsRawHandle,
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::windows::named_pipe::{ClientOptions, NamedPipeServer},
    runtime::Builder,
    sync::{mpsc as queue, oneshot},
    time::timeout,
};
use windows::Win32::{
    Foundation::HANDLE,
    System::{
        Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId},
        Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    },
};

const CHILD_READY: u8 = 1;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
// Imports may contain escaped JSON. Each source byte can expand up to six bytes.
const MAX_FRAME: usize = 6 * focuser_app::MAX_CONFIGURATION_BYTES + 4096;
const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(super) enum ViewRequest {
    Websites,
    Override { from_extension: bool },
}

#[derive(Serialize, Deserialize)]
enum ToChild {
    Open(ViewRequest, Option<focuser_common::blocking_time::Anchor>),
    Reply(Reply),
}

struct Worker {
    opens: queue::Sender<ViewRequest>,
    stop: Option<oneshot::Sender<bool>>,
    thread: JoinHandle<()>,
}

pub(super) struct WindowProcess {
    worker: Option<Worker>,
    elevated: bool,
}

impl WindowProcess {
    pub(super) fn new(elevated: bool) -> Self {
        Self {
            worker: None,
            elevated,
        }
    }

    pub(super) fn close_for_upgrade(&mut self) -> Result<()> {
        let Some(worker) = &mut self.worker else {
            return Ok(());
        };
        if let Some(stop) = worker.stop.take() {
            let _ = stop.send(true);
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while !worker.thread.is_finished() {
            ensure!(
                Instant::now() < deadline,
                "The Focuser window did not close. Close it normally if it is responsive, then retry setup."
            );
            thread::sleep(Duration::from_millis(25));
        }
        self.worker = None;
        Ok(())
    }

    pub(super) fn open(&mut self, state: &Arc<AppState>, request: ViewRequest) {
        let timing = if matches!(request, ViewRequest::Websites) {
            Timing::enabled()
        } else {
            Timing::default()
        };
        timing.mark("open_request");
        if let Some(worker) = self.worker.as_ref()
            && !worker.thread.is_finished()
        {
            // A blocked child never makes the tray wait and never launches a duplicate.
            match worker.opens.try_send(request) {
                Ok(()) => {
                    timing.mark("open_queued_existing_child");
                    return;
                }
                Err(queue::error::TrySendError::Full(_)) => {
                    timing.mark("open_queue_full");
                    return;
                }
                Err(queue::error::TrySendError::Closed(_)) => {}
            }
        }

        let (opens, views) = queue::channel(8);
        let (stop, stopped) = oneshot::channel();
        let state = state.clone();
        let elevated = self.elevated;
        let thread = thread::Builder::new()
            .name("focuser-slint-parent".into())
            .spawn(move || {
                timing.mark("owner_worker_started");
                let result = Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(anyhow::Error::from)
                    .and_then(|runtime| {
                        runtime.block_on(parent(state, request, views, stopped, elevated, timing))
                    });
                if let Err(error) = result {
                    tracing::warn!(error = %format_args!("{error:#}"), "Focuser window launch failed");
                    notify_window_open_failed();
                }
            });

        match thread {
            Ok(thread) => {
                self.worker = Some(Worker {
                    opens,
                    stop: Some(stop),
                    thread,
                })
            }
            Err(error) => {
                tracing::warn!(%error, "Could not start the Focuser window launcher");
                notify_window_open_failed();
            }
        }
    }
}

async fn parent(
    state: Arc<AppState>,
    first_view: ViewRequest,
    views: queue::Receiver<ViewRequest>,
    mut stopped: oneshot::Receiver<bool>,
    elevated: bool,
    timing: Timing,
) -> Result<()> {
    let id = new_id();
    timing.mark("owner_pipe_create_started");
    let mut pipe =
        slint_launch::server(&pipe_name(id)).context("Could not create the window channel")?;
    timing.mark("child_spawn_started");
    let child = slint_launch::spawn(
        &std::env::current_exe()?,
        &format!("--slint-child {id} {}", std::process::id()),
        elevated,
    )?;
    timing.child_spawned(child.pid);
    grant_foreground(child.pid);
    let gracefully = {
        let session = async {
            wait_for_child(&mut pipe, child.pid, timing).await?;
            let result = parent_session(
                pipe,
                |request| dispatch(&state, request),
                first_view,
                views,
                timing,
                || {
                    grant_foreground(child.pid);
                },
            )
            .await;
            if let Err(error) = result {
                tracing::debug!(%error, "Focuser window channel closed");
            }
            // A normal close can appear as EOF or a broken pipe just before
            // the process signals exit. Keep the job alive for that teardown.
            child.wait_for_exit(IO_TIMEOUT);
            Ok(())
        };
        tokio::select! {
            biased;
            stopped = &mut stopped => stopped.unwrap_or(false),
            result = session => return result,
        }
    };
    if gracefully {
        // Dropping the authenticated pipe lets the child quit its own event
        // loop. Keep the job alive even if setup times out waiting for it.
        while !child.exited() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
    Ok(())
}

async fn wait_for_child(pipe: &mut NamedPipeServer, pid: u32, timing: Timing) -> Result<()> {
    timeout(CONNECT_TIMEOUT, async {
        pipe.connect()
            .await
            .context("Could not connect the window channel")?;
        timing.mark("owner_pipe_connected");
        authenticate(pipe.as_raw_handle(), pid, Peer::Client)
            .context("Could not authenticate the window client")?;
        timing.mark("owner_authenticated_child");
        // Only a child that has initialized Slint and verified the owner can
        // acknowledge the connection. Report a disconnect here as a launch failure.
        ensure!(
            pipe.read_u8()
                .await
                .context("Window exited during initialization")?
                == CHILD_READY,
            "Unexpected window initialization response"
        );
        timing.mark("owner_received_child_ready");
        Ok(())
    })
    .await
    .context("Window initialization timed out")?
}

async fn parent_session(
    pipe: NamedPipeServer,
    handle_request: impl Fn(Request) -> Reply,
    first_view: ViewRequest,
    mut views: queue::Receiver<ViewRequest>,
    timing: Timing,
    grant_for_open: impl Fn(),
) -> Result<()> {
    let (mut read, mut write) = tokio::io::split(pipe);
    let (replies, mut outgoing) = queue::channel(1);
    let requests = async {
        while let Some(request) = read_frame(&mut read).await? {
            // Dispatch is independent of the child's response reader. The engine
            // guard is released before sending any bytes back to the process.
            let reply = handle_request(request);
            if replies.send(ToChild::Reply(reply)).await.is_err() {
                break;
            }
        }
        Ok(())
    };
    let responses = async {
        // Refresh the foreground handoff after the child is ready, as well as
        // immediately before each open sent to an existing child.
        grant_for_open();
        timing.mark("owner_first_open_send_started");
        let anchor = focuser_common::blocking_time::native_anchor();
        send(&mut write, &ToChild::Open(first_view, anchor)).await?;
        timing.mark("owner_first_open_sent");
        loop {
            let message = tokio::select! {
                biased;
                reply = outgoing.recv() => reply,
                view = views.recv() => view.map(|view| {
                    grant_for_open();
                    ToChild::Open(view, None)
                }),
            };
            let Some(message) = message else {
                return Ok(());
            };
            send(&mut write, &message).await?;
        }
    };
    tokio::select! {
        result = requests => result,
        result = responses => result,
    }
}

type Pending = Arc<Mutex<Option<mpsc::SyncSender<Reply>>>>;

pub(super) struct Client {
    outgoing: queue::Sender<Request>,
    pending: Pending,
}

impl Client {
    pub(super) fn call(&self, request: Request) -> Reply {
        let (reply, result) = mpsc::sync_channel(1);
        {
            let mut pending = self
                .pending
                .lock()
                .map_err(|_| "Window connection failed")?;
            if pending.is_some() {
                return Err("The previous request is still being processed.".into());
            }
            *pending = Some(reply);
            if self.outgoing.try_send(request).is_err() {
                pending.take();
                return Err("The connection to Focuser closed.".into());
            }
        }
        result
            .recv_timeout(COMMAND_TIMEOUT)
            .map_err(|error| match error {
                mpsc::RecvTimeoutError::Timeout => "Focuser did not respond in time.",
                mpsc::RecvTimeoutError::Disconnected => "The connection to Focuser closed.",
            })?
    }
}

pub(crate) fn child(elevated: bool) -> Result<()> {
    Timing::enabled().mark("child_mode_entered");
    ensure!(!elevated, "The Focuser window process must be unelevated");
    let mut arguments = std::env::args().skip(2);
    let id: EntityId = arguments
        .next()
        .context("Missing window channel")?
        .parse()?;
    let parent_pid: u32 = arguments.next().context("Missing window owner")?.parse()?;
    ensure!(
        arguments.next().is_none() && parent_pid != 0,
        "Invalid window process arguments"
    );

    run_child(id, parent_pid)
}

fn run_child(id: EntityId, parent_pid: u32) -> Result<()> {
    let timing = Timing::enabled();
    let initialize_started = timing.stamp();
    let selection = slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .select();
    let backend_selected = timing.stamp();
    initialize_started.mark("slint_initialize_started");
    selection.context("Could not initialize the software-rendered Slint backend")?;
    backend_selected.mark("slint_backend_selected");
    let (outgoing, requests) = queue::channel(1);
    let pending = Arc::new(Mutex::new(None));
    let backend = Arc::new(Backend::Child(Client {
        outgoing,
        pending: pending.clone(),
    }));
    // Enter the Slint event loop before the broker uses the Slint event proxy.
    slint::invoke_from_event_loop(move || {
        timing.mark("slint_event_loop_entered");
        let broker = thread::Builder::new()
            .name("focuser-slint-child".into())
            .spawn(move || {
                let result = Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(anyhow::Error::from)
                    .and_then(|runtime| {
                        runtime.block_on(child_session(
                            id,
                            parent_pid,
                            backend,
                            requests,
                            pending.clone(),
                            timing,
                        ))
                    });
                if let Err(error) = result {
                    tracing::warn!(error = %format_args!("{error:#}"), "Focuser window connection closed");
                }
                if let Ok(mut pending) = pending.lock() {
                    pending.take();
                }
                let _ = slint::quit_event_loop();
            });
        if let Err(error) = broker {
            tracing::warn!(%error, "Could not start Focuser window channel");
            let _ = slint::quit_event_loop();
        }
    }).context("Could not schedule the window broker on the Slint event loop")?;
    slint::run_event_loop_until_quit().context("Could not run the Slint event loop")?;
    Ok(())
}

async fn child_session(
    id: EntityId,
    parent_pid: u32,
    backend: Arc<Backend>,
    mut outgoing: queue::Receiver<Request>,
    pending: Pending,
    timing: Timing,
) -> Result<()> {
    timing.mark("child_pipe_open_started");
    // Request identification only, so a pipe server cannot impersonate this user.
    let mut pipe = ClientOptions::new()
        .security_qos_flags(SECURITY_IDENTIFICATION)
        .open(pipe_name(id))
        .context("Could not open the resident window pipe")?;
    timing.mark("child_pipe_opened");
    authenticate(pipe.as_raw_handle(), parent_pid, Peer::Server)
        .context("Could not authenticate the window server")?;
    let image = |pid| -> windows::core::Result<_> {
        // SAFETY: this opens a query-only handle, which Process closes after reading the path.
        instance::Process(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)? })
            .image()
    };
    ensure!(
        image(parent_pid).context("Could not query the window owner's image")?
            == image(std::process::id()).context("Could not query the window child's image")?
            && instance::session(parent_pid)
                .context("Could not query the window owner's session")?
                == instance::session(std::process::id())
                    .context("Could not query the window child's session")?,
        "The window channel does not belong to this Focuser installation and session",
    );
    timing.mark("child_authenticated_owner");
    timeout(IO_TIMEOUT, pipe.write_u8(CHILD_READY))
        .await
        .context("Window readiness reply timed out")?
        .context("Could not send window readiness reply")?;
    let (mut read, mut write) = tokio::io::split(pipe);
    let requests = async {
        while let Some(request) = outgoing.recv().await {
            send(&mut write, &request).await?;
        }
        Ok(())
    };
    let responses = async {
        let mut first_open = timing;
        while let Some(message) = read_frame(&mut read).await? {
            match message {
                ToChild::Open(view, anchor) => {
                    if let Some(anchor) = anchor {
                        focuser_common::blocking_time::adopt_native_anchor(anchor);
                    }
                    let timing = std::mem::take(&mut first_open);
                    timing.mark("child_received_first_open");
                    let backend = backend.clone();
                    slint::invoke_from_event_loop(move || {
                        timing.mark("ui_received_first_open");
                        slint_websites::open(backend, view);
                    })?;
                }
                ToChild::Reply(reply) => {
                    let sender = pending
                        .lock()
                        .map_err(|_| anyhow::anyhow!("Window channel failed"))?
                        .take();
                    if let Some(sender) = sender {
                        let _ = sender.try_send(reply);
                    }
                }
            }
        }
        Ok(())
    };
    tokio::select! {
        result = requests => result,
        result = responses => result,
    }
}

enum Peer {
    Client,
    Server,
}

fn authenticate(handle: std::os::windows::io::RawHandle, expected: u32, peer: Peer) -> Result<()> {
    let mut actual = 0;
    let handle = HANDLE(handle);
    // SAFETY: the borrowed handle is from a live named pipe and the PID out parameter is valid.
    unsafe {
        match peer {
            Peer::Client => GetNamedPipeClientProcessId(handle, &mut actual)?,
            Peer::Server => GetNamedPipeServerProcessId(handle, &mut actual)?,
        }
    }
    ensure!(
        actual == expected,
        "Unexpected process on the Focuser window channel"
    );
    Ok(())
}

fn pipe_name(id: EntityId) -> String {
    format!(r"\\.\pipe\Focuser.Slint.{id}")
}

async fn read_frame<T: DeserializeOwned>(
    stream: &mut (impl AsyncRead + Unpin),
) -> Result<Option<T>> {
    let mut size = [0; 4];
    if stream.read(&mut size[..1]).await? == 0 {
        return Ok(None);
    }
    stream.read_exact(&mut size[1..]).await?;
    let size = u32::from_le_bytes(size) as usize;
    ensure!(
        (1..=MAX_FRAME).contains(&size),
        "Invalid Focuser window message size"
    );
    let mut bytes = Vec::new();
    let read = stream.take(size as u64).read_to_end(&mut bytes).await?;
    ensure!(read == size, "Incomplete Focuser window message");
    Ok(Some(serde_json::from_slice(&bytes)?))
}

async fn send(stream: &mut (impl AsyncWrite + Unpin), message: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(message)?;
    ensure!(
        bytes.len() <= MAX_FRAME,
        "Focuser window message is too large"
    );
    timeout(IO_TIMEOUT, async {
        stream
            .write_all(&(bytes.len() as u32).to_le_bytes())
            .await?;
        stream.write_all(&bytes).await
    })
    .await??;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use focuser_app::{Command, CommandResult};
    use focuser_common::{extension::ExtensionRuleSet, types::WebsiteMatchType};
    use focuser_core::{BlockEngine, Database};
    use std::{
        io::{Read, Write},
        net::{SocketAddr, TcpListener, TcpStream},
        sync::atomic::{AtomicUsize, Ordering},
    };

    const FIXTURE: &str = "platform::slint_process::tests::window_peer_fixture";

    #[test]
    #[ignore = "started explicitly as a child by the IPC continuity test"]
    fn window_peer_fixture() {
        // The test filter ignores this UUID pair, while the fixture uses it
        // to find the private pipe created by the parent test.
        let arguments = std::env::args().last().unwrap();
        let (channel, list_id) = arguments.split_once('/').unwrap();
        let id = channel.parse().unwrap();
        let list = list_id.parse().unwrap();
        Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let mut pipe = ClientOptions::new().open(pipe_name(id)).unwrap();
                assert!(matches!(
                    read_frame(&mut pipe).await.unwrap(),
                    Some(ToChild::Open(ViewRequest::Websites, _))
                ));
                assert!(matches!(
                    read_frame(&mut pipe).await.unwrap(),
                    Some(ToChild::Open(
                        ViewRequest::Override {
                            from_extension: true
                        },
                        _
                    ))
                ));
                for (command, error) in [
                    (
                        Command::ToggleBlockList {
                            id: list,
                            enabled: false,
                        },
                        "protected",
                    ),
                    (Command::RemoveBlocks, "unavailable"),
                ] {
                    send(&mut pipe, &Request::Command(Box::new(command)))
                        .await
                        .unwrap();
                    let Some(ToChild::Reply(Err(reason))) = read_frame(&mut pipe).await.unwrap()
                    else {
                        panic!("the resident process accepted an unauthorized change");
                    };
                    assert!(reason.contains(error), "{reason}");
                }
                send(
                    &mut pipe,
                    &Request::Command(Box::new(Command::ListBlockLists)),
                )
                .await
                .unwrap();
                assert!(matches!(
                    read_frame(&mut pipe).await.unwrap(),
                    Some(ToChild::Reply(Ok(_)))
                ));
                // Simulate a window that stops processing requests.
                tokio::time::sleep(Duration::from_secs(30)).await;
            });
    }

    #[test]
    fn official_http_rules_survive_an_unresponsive_and_terminated_ui() {
        let state = Arc::new(AppState::new_headless(
            BlockEngine::new(Database::open_in_memory().unwrap()).unwrap(),
        ));
        let run = |command| focuser_app::execute(&state, command).unwrap();
        let CommandResult::BlockList(list) = run(Command::CreateBlockList {
            name: "Focus".into(),
        }) else {
            panic!("expected a list");
        };
        run(Command::AddWebsiteRule {
            list_id: list.id,
            rule: WebsiteMatchType::Domain("blocked.test".into()),
        });
        run(Command::EnableProtection {
            list_id: list.id,
            duration_minutes: Some(5),
            prevent_uninstall: true,
            prevent_service_stop: true,
            prevent_modification: true,
            lock: None,
        });
        let api = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = api.local_addr().unwrap();
        let api_state = state.clone();
        thread::spawn(move || crate::api::serve(api, api_state));
        assert_official_rules(address);

        Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let id = new_id();
                let pipe = slint_launch::server(&pipe_name(id)).unwrap();
                // This peer tests the wire contract without relying on an
                // interactive desktop. The real launcher is tested separately.
                let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--ignored", "--exact", FIXTURE, "--skip", &format!("{id}/{}", list.id)])
                    .spawn().unwrap();
                timeout(CONNECT_TIMEOUT, pipe.connect())
                    .await
                    .unwrap()
                    .unwrap();
                assert!(
                    authenticate(pipe.as_raw_handle(), std::process::id(), Peer::Client).is_err()
                );
                authenticate(pipe.as_raw_handle(), child.id(), Peer::Client).unwrap();
                let verified = Arc::new(tokio::sync::Notify::new());
                let fixture = verified.clone();
                let (opens, views) = queue::channel(1);
                opens.try_send(ViewRequest::Override { from_extension: true }).unwrap();
                let grants = Arc::new(AtomicUsize::new(0));
                let granted = grants.clone();
                let session = tokio::spawn(async move {
                    parent_session(pipe, |request| {
                        if matches!(&request, Request::Command(command) if matches!(**command, Command::ListBlockLists)) {
                            fixture.notify_one();
                        }
                        dispatch(&state, request)
                    }, ViewRequest::Websites, views, Timing::default(), || {
                        granted.fetch_add(1, Ordering::Relaxed);
                    }).await
                });
                timeout(CONNECT_TIMEOUT, verified.notified()).await.unwrap();
                assert_eq!(grants.load(Ordering::Relaxed), 2);
                assert_official_rules(address);
                child.kill().unwrap();
                child.wait().unwrap();
                // A terminated peer can produce either EOF or a broken-pipe error.
                let _ = timeout(IO_TIMEOUT, session).await.unwrap().unwrap();
                assert_official_rules(address);
            });
    }

    // A scheduled Windows-subsystem executable has no CI console. Libtest's
    // --logfile records the outcome only, so keep panic and tracing output here.
    fn scheduled_diagnostics(trace: &std::path::Path, role: &str) {
        let log = std::fs::OpenOptions::new()
            .create_new(true)
            .append(true)
            .open(trace.with_extension(format!("{role}.log")))
            .expect("create the scheduled Slint diagnostic file");
        let panic_log = log.try_clone().expect("open the panic diagnostic writer");
        let previous_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = writeln!(&panic_log, "{info}");
            previous_hook(info);
        }));
        tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_max_level(tracing::Level::INFO)
            .with_writer(Mutex::new(log))
            .init();
    }

    fn visible_websites_window(
        pid: u32,
    ) -> windows::core::Result<Option<windows::Win32::Foundation::HWND>> {
        use windows::Win32::{
            Foundation::{BOOL, HWND, LPARAM},
            UI::WindowsAndMessaging::{
                EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
            },
        };

        struct WindowSearch {
            pid: u32,
            found: Option<HWND>,
        }

        unsafe extern "system" fn find_window(window: HWND, data: LPARAM) -> BOOL {
            // SAFETY: EnumWindows synchronously calls back with this live search and HWND.
            let search = unsafe { &mut *(data.0 as *mut WindowSearch) };
            let mut pid = 0;
            let visible = unsafe {
                GetWindowThreadProcessId(window, Some(&mut pid));
                pid == search.pid && IsWindowVisible(window).as_bool()
            };
            if visible {
                // The Winit event-target helper is also a visible top-level window
                // owned by this PID. Match the WebsitesWindow caption instead.
                let mut title = [0; 32];
                let len = unsafe { GetWindowTextW(window, &mut title) } as usize;
                if title[..len].iter().copied().eq("Focuser".encode_utf16()) {
                    search.found = Some(window);
                }
            }
            true.into()
        }

        let mut search = WindowSearch { pid, found: None };
        // SAFETY: the callback uses the search only during this synchronous call.
        unsafe {
            EnumWindows(
                Some(find_window),
                LPARAM((&mut search as *mut WindowSearch) as isize),
            )
        }?;
        Ok(search.found)
    }

    #[test]
    fn websites_window_search_ignores_visible_winit_helper() {
        use windows::{
            Win32::{
                Foundation::HWND,
                UI::WindowsAndMessaging::{
                    CreateWindowExW, DestroyWindow, IsWindowVisible, WINDOW_EX_STYLE,
                    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
                },
            },
            core::{PCWSTR, w},
        };

        struct TestWindow(HWND);
        impl Drop for TestWindow {
            fn drop(&mut self) {
                // SAFETY: The HWND was created and is destroyed on this test thread.
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }
        let create = |style, title| {
            // SAFETY: The class and title are static strings and no pointers are retained.
            TestWindow(
                unsafe {
                    CreateWindowExW(
                        style,
                        w!("STATIC"),
                        title,
                        WS_POPUP | WS_VISIBLE,
                        0,
                        0,
                        0,
                        0,
                        None,
                        None,
                        None,
                        None,
                    )
                }
                .expect("create a visible test HWND"),
            )
        };
        let helper = create(WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, PCWSTR::null());
        // SAFETY: The fixture owns the live window handle.
        assert!(unsafe { IsWindowVisible(helper.0) }.as_bool());
        let pid = std::process::id();
        assert_eq!(visible_websites_window(pid).unwrap(), None);

        let other = create(
            WINDOW_EX_STYLE::default(),
            w!("Focuser · Intentional Override"),
        );
        assert_eq!(visible_websites_window(pid).unwrap(), None);

        let websites = create(WINDOW_EX_STYLE::default(), w!("Focuser"));
        assert_eq!(visible_websites_window(pid).unwrap(), Some(websites.0));
        drop(websites);
        assert_eq!(visible_websites_window(pid).unwrap(), None);
        drop((other, helper));
    }

    #[test]
    #[ignore = "launched by the highest-privilege interactive test task"]
    fn scheduled_owner_opens_unelevated_slint_window() {
        use windows::Win32::{
            Foundation::{LPARAM, WPARAM},
            UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE},
        };

        let trace = std::env::args().last().expect("scheduled diagnostic path");
        scheduled_diagnostics(std::path::Path::new(&trace), "owner");
        tracing::info!("Checking scheduled owner identity");
        let elevated = crate::elevation_status().expect("query scheduled owner elevation");
        let session = instance::session(std::process::id()).expect("query scheduled owner session");
        tracing::info!(elevated, session, "Scheduled owner identity");
        assert!(elevated, "the scheduled owner must run elevated");
        assert_ne!(
            session, 0,
            "the scheduled owner needs an interactive session"
        );
        let state =
            AppState::new_headless(BlockEngine::new(Database::open_in_memory().unwrap()).unwrap());
        Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
            let id = new_id();
            let mut pipe = slint_launch::server(&pipe_name(id)).expect("create the scheduled window pipe");
            tracing::info!("Launching the unelevated Slint child");
            let child = slint_launch::spawn(
                &std::env::current_exe().unwrap(),
                &format!("--ignored --exact platform::slint_process::tests::scheduled_slint_child_fixture --skip \"{id}/{}/{trace}\"", std::process::id()),
                elevated,
            ).expect("spawn unelevated Slint child from the scheduled owner");
            tracing::info!("Waiting for authenticated Slint readiness");
            wait_for_child(&mut pipe, child.pid, Timing::default()).await.expect("wait for authenticated Slint readiness");
            tracing::info!("Slint child authenticated and ready");
            let (_opens, views) = queue::channel(1);
            let session = parent_session(pipe, |request| dispatch(&state, request), ViewRequest::Websites, views, Timing::default(), || {});
            let open_and_close = async {
                let window = loop {
                    assert!(!child.exited(), "Slint child exited before showing Websites");
                    if let Some(window) = visible_websites_window(child.pid)
                        .expect("enumerate Windows captions on the scheduled owner's desktop")
                    {
                        break window;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                };
                // SAFETY: send the normal close request to the verified child window.
                tracing::info!(hwnd = ?window, "Found the Slint Websites HWND; requesting normal close");
                unsafe { PostMessageW(window, WM_CLOSE, WPARAM(0), LPARAM(0)) }
                    .expect("post WM_CLOSE to the Slint window");
                while !child.exited() {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                tracing::info!("Slint child process exited after the normal close request");
            };
            timeout(CONNECT_TIMEOUT, async {
                // A closed child pipe may be observed as EOF or broken pipe.
                let log_session_end = async {
                    let result = session.await;
                    tracing::info!(?result, "Scheduled Slint IPC session ended");
                };
                tokio::join!(log_session_end, open_and_close);
            }).await.expect("Slint child did not show and close its Websites window");
        });
    }

    #[test]
    #[ignore = "launched only by the scheduled owner regression"]
    fn scheduled_slint_child_fixture() {
        let arguments = std::env::args().last().unwrap();
        let mut parts = arguments.splitn(3, '/');
        let (id, owner, trace) = (
            parts.next().unwrap(),
            parts.next().unwrap(),
            parts.next().unwrap(),
        );
        scheduled_diagnostics(std::path::Path::new(trace), "child");
        tracing::info!("Checking Slint child identity");
        assert!(!crate::elevation_status().expect("query Slint child elevation"));
        tracing::info!("Starting Slint child initialization");
        run_child(id.parse().unwrap(), owner.parse().unwrap()).expect("run the Slint child");
        tracing::info!("Scheduled Slint child event loop returned");
    }

    fn assert_official_rules(address: SocketAddr) {
        assert_eq!(crate::api::API_PORT, 17549);
        for origin in [
            "chrome-extension://kdkmjbjegdcjdlbciifigfkifookbppg",
            "moz-extension://12345678-1234-4321-1234-123456789abc",
        ] {
            let mut stream = TcpStream::connect_timeout(&address, IO_TIMEOUT).unwrap();
            stream.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
            write!(stream, "GET /api/rules HTTP/1.1\r\nHost: localhost\r\nOrigin: {origin}\r\nConnection: close\r\n\r\n").unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).unwrap();
            let (headers, body) = response.split_once("\r\n\r\n").unwrap();
            assert!(headers.starts_with("HTTP/1.1 200"));
            assert!(headers.contains("Access-Control-Allow-Origin: *"));
            let rules: ExtensionRuleSet = serde_json::from_str(body).unwrap();
            assert!(
                rules
                    .blocked_domains
                    .iter()
                    .any(|domain| domain == "blocked.test")
            );
            assert!(rules.locked);
        }
    }
}
