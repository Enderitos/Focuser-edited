use slint::{EventLoopError, platform::EventLoopProxy};
use std::{process::Command, sync::mpsc};

pub(super) enum Event {
    Run(Box<dyn FnOnce() + Send>),
    Quit,
}

#[derive(Clone)]
pub(super) struct Proxy(pub mpsc::Sender<Event>);

impl EventLoopProxy for Proxy {
    fn invoke_from_event_loop(
        &self,
        callback: Box<dyn FnOnce() + Send>,
    ) -> Result<(), EventLoopError> {
        self.0
            .send(Event::Run(callback))
            .map_err(|_| EventLoopError::EventLoopTerminated)
    }

    fn quit_event_loop(&self) -> Result<(), EventLoopError> {
        self.0
            .send(Event::Quit)
            .map_err(|_| EventLoopError::EventLoopTerminated)
    }
}

/// Slint keeps an installed proxy for the process lifetime, even when the
/// fixture's receiver closes. Give each proxy-owning test its own process.
pub(super) fn in_isolated_process(qualified_name: &str) -> bool {
    const CHILD_TEST: &str = "FOCUSER_OFFSCREEN_CHILD_TEST";
    let (_, test_name) = qualified_name.split_once("::").unwrap();
    if std::env::var(CHILD_TEST).as_deref() == Ok(test_name) {
        return true;
    }
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test_name, "--nocapture"])
        .env(CHILD_TEST, test_name)
        .status()
        .expect("start isolated Slint test");
    assert!(
        status.success(),
        "{test_name} failed in isolation: {status}"
    );
    false
}
