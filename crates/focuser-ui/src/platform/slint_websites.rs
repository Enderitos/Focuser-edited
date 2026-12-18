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
#[path = "slint_override.rs"]
mod website_override;

slint::include_modules!();

thread_local! {
    static VIEW: RefCell<Option<WebsitesWindow>> = const { RefCell::new(None) };
    static OVERRIDE: RefCell<Option<OverrideDialog>> = const { RefCell::new(None) };
}

type ClassicRequest = (EntityId, ClassicPage);

#[derive(Clone)]
enum ViewRequest {
    Websites,
    Override { from_extension: bool },
    OverrideSettings(EntityId),
}

#[derive(Default)]
pub(super) struct Preview {
    ready: Option<mpsc::Receiver<()>>,
    worker: Option<std::thread::JoinHandle<()>>,
    pending: Vec<ViewRequest>,
    classic: Option<(mpsc::Sender<ClassicRequest>, mpsc::Receiver<ClassicRequest>)>,
}

impl Preview {
    pub(super) fn classic_requests(&self) -> impl Iterator<Item = ClassicRequest> + '_ {
        self.classic
            .iter()
            .flat_map(|(_, receiver)| receiver.try_iter())
    }

    pub(super) fn open(&mut self, state: &Arc<AppState>) {
        self.enqueue(state, ViewRequest::Websites);
    }

    pub(super) fn open_override(&mut self, state: &Arc<AppState>, from_extension: bool) {
        self.enqueue(state, ViewRequest::Override { from_extension });
    }

    pub(super) fn open_override_settings(&mut self, state: &Arc<AppState>, list: EntityId) {
        self.enqueue(state, ViewRequest::OverrideSettings(list));
    }

    fn enqueue(&mut self, state: &Arc<AppState>, request: ViewRequest) {
        self.pending.push(request);
        if self.worker.is_none() {
            let (signal, ready) = mpsc::sync_channel(1);
            match std::thread::Builder::new()
                .name("focuser-slint".into())
                .spawn(move || {
                    let result = (|| {
                        slint::BackendSelector::new()
                            .backend_name("winit".into())
                            .renderer_name("software".into())
                            .select()?;
                        slint::invoke_from_event_loop(move || {
                            let _ = signal.send(());
                            tray::notify();
                        })?;
                        slint::run_event_loop_until_quit()?;
                        Ok::<_, anyhow::Error>(())
                    })();
                    if let Err(error) = result {
                        tracing::warn!(%error, "Could not run the modern Focuser windows");
                        tray::notify();
                    }
                }) {
                Ok(worker) => {
                    self.ready = Some(ready);
                    self.worker = Some(worker);
                }
                Err(error) => tracing::warn!(%error, "Could not start the Focuser UI thread"),
            }
        }
        self.poll(state);
    }

    pub(super) fn poll(&mut self, state: &Arc<AppState>) {
        if self.pending.is_empty() {
            return;
        }
        let connected = match self.ready.as_ref().map(mpsc::Receiver::try_recv) {
            Some(Err(mpsc::TryRecvError::Empty)) => return,
            Some(Err(mpsc::TryRecvError::Disconnected)) => false,
            _ => self
                .worker
                .as_ref()
                .is_some_and(|worker| !worker.is_finished()),
        };
        self.ready = None;

        let classic = self.classic.get_or_insert_with(mpsc::channel).0.clone();
        for request in self.pending.drain(..) {
            if connected {
                let state = state.clone();
                let classic = classic.clone();
                let queued = request.clone();
                if slint::invoke_from_event_loop(move || {
                    if let Err(error) = show(state, classic, &queued) {
                        tracing::warn!(%error, "Could not open a modern Focuser window");
                        fallback(&queued);
                    }
                })
                .is_ok()
                {
                    continue;
                }
            }
            fallback(&request);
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

fn fallback(request: &ViewRequest) {
    if matches!(request, ViewRequest::Websites) {
        tray::request_websites();
    }
}

fn focus(window: &slint::Window) {
    window.with_winit_window(|window| {
        window.set_minimized(false);
        window.focus_window();
    });
}

fn show(
    state: Arc<AppState>,
    classic: mpsc::Sender<ClassicRequest>,
    request: &ViewRequest,
) -> anyhow::Result<()> {
    match request {
        ViewRequest::Websites => show_websites(state, classic, None),
        ViewRequest::OverrideSettings(list) => show_websites(state, classic, Some(*list)),
        ViewRequest::Override { from_extension } => {
            let sites = if *from_extension {
                state.take_website_override_offer()
            } else {
                state.recent_website_override_sites()
            }
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "Could not load recent blocked sites");
                None
            })
            .unwrap_or_default();
            if *from_extension && sites.is_empty() {
                show_websites(state, classic, None)
            } else {
                show_override(state, sites, *from_extension)
            }
        }
    }
}

fn show_websites(
    state: Arc<AppState>,
    classic: mpsc::Sender<ClassicRequest>,
    override_list: Option<EntityId>,
) -> anyhow::Result<()> {
    let select = |view: &WebsitesWindow| {
        if let Some(list) = override_list {
            view.invoke_refresh();
            view.invoke_open_override_settings(list.to_string().into());
        } else {
            view.invoke_show_websites();
        }
    };
    if VIEW.with_borrow(|slot| {
        slot.as_ref()
            .map(|view| {
                select(view);
                focus(view.window());
            })
            .is_some()
    }) {
        return Ok(());
    }
    let view = WebsitesWindow::new()?;
    pages::bind(&view, state, classic)?;
    select(&view);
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
    focus(view.window());
    VIEW.with_borrow_mut(|slot| *slot = Some(view));
    Ok(())
}

fn show_override(state: Arc<AppState>, sites: Vec<String>, preselect: bool) -> anyhow::Result<()> {
    if OVERRIDE.with_borrow(|slot| {
        slot.as_ref().is_some_and(|view| {
            if view.get_stage() == OverrideStage::Site {
                website_override::set_sites(view, sites.clone(), preselect);
            }
            focus(view.window());
            true
        })
    }) {
        return Ok(());
    }
    let view = OverrideDialog::new()?;
    website_override::set_sites(&view, sites, preselect);
    website_override::bind(&view, state);
    let weak = view.as_weak();
    view.on_dismiss(move || {
        if let Some(view) = weak.upgrade() {
            let _ = view.hide();
            release_override();
        }
    });
    view.window().on_close_requested(|| {
        release_override();
        slint::CloseRequestResponse::HideWindow
    });
    view.show()?;
    view.invoke_focus_entry();
    focus(view.window());
    OVERRIDE.with_borrow_mut(|slot| *slot = Some(view));
    Ok(())
}

fn release_override() {
    let _ = slint::invoke_from_event_loop(|| {
        OVERRIDE.with_borrow_mut(|slot| {
            slot.take();
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use focuser_common::types::{BlockList, IntentionalOverride, WebsiteRule};
    use focuser_core::{BlockEngine, Database};
    use slint::platform::{Platform, WindowAdapter, software_renderer::MinimalSoftwareWindow};
    use std::rc::Rc;

    struct Offscreen;

    impl Platform for Offscreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(MinimalSoftwareWindow::new(Default::default()))
        }
    }

    #[test]
    fn open_focuser_routes_using_fresh_eligible_reports() {
        slint::platform::set_platform(Box::new(Offscreen)).unwrap();
        let db = Database::open_in_memory().unwrap();
        let mut list = BlockList::new("Focus");
        list.websites.push(WebsiteRule::domain("eligible.test"));
        list.intentional_override = Some(IntentionalOverride {
            enabled: true,
            question: "Why?".into(),
            answer_hash: IntentionalOverride::hash_answer("Work").unwrap(),
        });
        db.create_block_list(&list).unwrap();
        let state = Arc::new(AppState::new_headless(BlockEngine::new(db).unwrap()));
        let (classic, _) = mpsc::channel();
        let extension = ViewRequest::Override {
            from_extension: true,
        };
        state.note_website_block("unrelated.test");
        state.request_website_override_offer();
        show(state.clone(), classic.clone(), &extension).unwrap();
        assert!(VIEW.with_borrow(Option::is_some));
        assert!(OVERRIDE.with_borrow(Option::is_none));

        state.note_website_block("eligible.test");
        state.request_website_override_offer();
        show(state.clone(), classic.clone(), &extension).unwrap();
        let dialog = OVERRIDE.with_borrow_mut(Option::take).unwrap();
        assert_eq!(dialog.get_value(), "eligible.test");
        assert_eq!(dialog.get_stage(), OverrideStage::Site);
        dialog.hide().unwrap();

        show(state.clone(), classic.clone(), &extension).unwrap();
        assert!(OVERRIDE.with_borrow(Option::is_none));
        show(
            state,
            classic,
            &ViewRequest::Override {
                from_extension: false,
            },
        )
        .unwrap();
        let manual = OVERRIDE.with_borrow_mut(Option::take).unwrap();
        assert!(manual.get_value().is_empty());
        manual.hide().unwrap();
        VIEW.with_borrow_mut(Option::take).unwrap().hide().unwrap();
    }
}
