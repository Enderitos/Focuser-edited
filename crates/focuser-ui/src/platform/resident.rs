//! Essential workers share the resident's lifetime and recovery policy.
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
};

use anyhow::{Result, anyhow};

pub(super) fn spawn(
    name: &'static str,
    stopping: Arc<AtomicBool>,
    run: impl FnOnce() -> Result<()> + Send + 'static,
) -> std::io::Result<JoinHandle<()>> {
    thread::Builder::new().name(name.into()).spawn(move || {
        if let Err(error) = supervise(&stopping, run) {
            fail(name, error);
        }
    })
}

fn supervise(stopping: &AtomicBool, run: impl FnOnce() -> Result<()>) -> Result<()> {
    let outcome = catch_unwind(AssertUnwindSafe(run));
    if stopping.load(Ordering::Acquire) {
        return Ok(());
    }
    match outcome {
        Ok(Ok(())) => Err(anyhow!("worker returned before shutdown")),
        Ok(Err(error)) => Err(error),
        Err(_) => Err(anyhow!("worker panicked")),
    }
}

pub(super) fn fail(component: &str, error: anyhow::Error) -> ! {
    tracing::error!(component, error = %format_args!("{error:#}"), "Focuser resident is exiting after a failure");
    // Keep protection data and any hosts rules intact. The existing protected
    // recovery task can start an enrolled resident again.
    std::process::exit(super::startup_recovery::APPLICATION_EXIT_ERROR);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_shutdown_and_failed_workers_have_distinct_outcomes() {
        let stopping = AtomicBool::new(false);
        assert!(
            supervise(&stopping, || Ok(()))
                .unwrap_err()
                .to_string()
                .contains("before shutdown")
        );
        assert_eq!(
            supervise(&stopping, || Err(anyhow!("listener failed")))
                .unwrap_err()
                .to_string(),
            "listener failed"
        );
        assert_eq!(
            supervise(&stopping, || panic!("simulated blocker failure"))
                .unwrap_err()
                .to_string(),
            "worker panicked"
        );
        assert!(
            supervise(&stopping, || {
                stopping.store(true, Ordering::Release);
                Ok(())
            })
            .is_ok()
        );
    }
}
