//! Owns the on-demand Slint event loop and the classic-window handoff.
use super::{tray, website_settings::ClassicPage};
use crate::AppState;
use focuser_common::types::EntityId;
use slint::{ComponentHandle, winit_030::WinitWindowAccessor};
use std::{
    cell::RefCell,
    sync::{Arc, mpsc},
};

#[path = "slint_pages.rs"]
mod pages;

slint::include_modules!();

thread_local! {
    static VIEW: RefCell<Option<WebsitesWindow>> = const { RefCell::new(None) };
}

type ClassicRequest = (EntityId, ClassicPage);

#[derive(Default)]
pub(super) struct Preview {
    ready: Option<mpsc::Receiver<()>>,
    worker: Option<std::thread::JoinHandle<()>>,
    classic: Option<(mpsc::Sender<ClassicRequest>, mpsc::Receiver<ClassicRequest>)>,
}

impl Preview {
    pub(super) fn classic_requests(&self) -> impl Iterator<Item = ClassicRequest> + '_ {
        self.classic
            .iter()
            .flat_map(|(_, receiver)| receiver.try_iter())
    }

    pub(super) fn open(&mut self, state: &Arc<AppState>) {
        let classic = self.classic.get_or_insert_with(mpsc::channel).0.clone();
        if let Some(worker) = &self.worker
            && !worker.is_finished()
        {
            if self
                .ready
                .as_ref()
                .is_some_and(|ready| ready.try_recv().is_ok())
            {
                self.ready = None;
            }
            if self.ready.is_none() {
                let state = state.clone();
                if slint::invoke_from_event_loop(move || present(state, classic)).is_err() {
                    tray::request_websites();
                }
            }
            return;
        }

        let (signal, ready) = mpsc::sync_channel(1);
        let state = state.clone();
        match std::thread::Builder::new()
            .name("focuser-websites-preview".into())
            .spawn(move || {
                let result = (|| {
                    slint::BackendSelector::new()
                        .backend_name("winit".into())
                        .renderer_name("software".into())
                        .select()?;
                    show(state, classic)?;
                    // The queue is ready only once Slint starts dispatching it.
                    slint::invoke_from_event_loop(move || {
                        let _ = signal.send(());
                    })?;
                    slint::run_event_loop_until_quit()?;
                    Ok::<_, anyhow::Error>(())
                })();
                if let Err(error) = result {
                    tracing::warn!(%error, "Could not run Websites preview");
                    tray::request_websites();
                }
            }) {
            Ok(worker) => {
                self.ready = Some(ready);
                self.worker = Some(worker);
            }
            Err(error) => {
                tracing::warn!(%error, "Could not start Websites preview thread");
                tray::request_websites();
            }
        }
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        if self.worker.is_some() {
            let _ = slint::quit_event_loop();
        }
    }
}

fn focus(view: &WebsitesWindow) {
    view.window().with_winit_window(|window| {
        window.set_minimized(false);
        window.focus_window();
    });
}

fn present(state: Arc<AppState>, classic: mpsc::Sender<ClassicRequest>) {
    if let Err(error) = show(state, classic) {
        tracing::warn!(%error, "Could not open Websites preview");
        tray::request_websites();
    }
}

fn show(state: Arc<AppState>, classic: mpsc::Sender<ClassicRequest>) -> anyhow::Result<()> {
    if VIEW.with_borrow(|slot| slot.as_ref().map(focus).is_some()) {
        return Ok(());
    }
    let view = WebsitesWindow::new()?;
    pages::bind(&view, state, classic)?;
    view.window().on_close_requested(|| {
        // Destroy the window and models after Slint has processed the hide.
        let _ = slint::invoke_from_event_loop(|| {
            VIEW.with_borrow_mut(|slot| {
                slot.take();
            });
        });
        slint::CloseRequestResponse::HideWindow
    });
    view.show()?;
    focus(&view);
    VIEW.with_borrow_mut(|slot| *slot = Some(view));
    Ok(())
}
