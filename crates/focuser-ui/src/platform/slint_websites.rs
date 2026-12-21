//! Slint windows owned solely by the on-demand child process.
use super::{
    slint_backend::{Backend, Request},
    slint_process::ViewRequest,
};
use focuser_common::types::EntityId;
use slint::{
    ComponentHandle,
    winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent},
};
use std::{cell::RefCell, sync::Arc};

#[path = "slint_pages.rs"]
mod pages;
#[path = "slint_override.rs"]
mod website_override;

slint::include_modules!();

thread_local! {
    static VIEW: RefCell<Option<WebsitesWindow>> = const { RefCell::new(None) };
    static OVERRIDE: RefCell<Option<OverrideDialog>> = const { RefCell::new(None) };
}

pub(super) fn open(state: Arc<Backend>, request: ViewRequest) {
    if let Err(error) = show(state.clone(), request) {
        tracing::warn!(%error, "Could not open the Focuser window");
        if matches!(request, ViewRequest::Websites) {
            let _ = state.call::<()>(Request::ClassicWebsites);
        }
        quit_if_no_windows();
    }
}

fn focus(window: &slint::Window) {
    window.with_winit_window(|window| {
        window.set_minimized(false);
        window.focus_window();
    });
}

fn show(state: Arc<Backend>, request: ViewRequest) -> anyhow::Result<()> {
    match request {
        ViewRequest::Websites => show_websites(state, None),
        ViewRequest::OverrideSettings(list) => show_websites(state, Some(list)),
        ViewRequest::Override { from_extension } => {
            let sites: Vec<String> = state
                .call(Request::OverrideSites { from_extension })
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, "Could not load recent blocked sites");
                    Vec::new()
                });
            if from_extension && sites.is_empty() {
                show_websites(state, None)
            } else {
                show_override(state, sites, from_extension)
            }
        }
    }
}

fn show_websites(state: Arc<Backend>, override_list: Option<EntityId>) -> anyhow::Result<()> {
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
                // A shell activation can restore an existing window. Routing it
                // through Websites navigation would cancel the active unlock.
                if override_list.is_some() || view.get_protection_dialog() != 2 {
                    select(view);
                }
                focus(view.window());
            })
            .is_some()
    }) {
        return Ok(());
    }
    let view = WebsitesWindow::new()?;
    pages::bind(&view, state)?;
    select(&view);
    let weak = view.as_weak();
    view.window().on_close_requested(move || {
        if let Some(view) = weak.upgrade() {
            view.invoke_close_protection();
        }
        // Destroy the window and models after Slint has processed the hide.
        let _ = slint::invoke_from_event_loop(|| {
            VIEW.with_borrow_mut(|slot| {
                slot.take();
            });
            quit_if_no_windows();
        });
        slint::CloseRequestResponse::HideWindow
    });
    let weak = view.as_weak();
    view.window().on_winit_window_event(move |_, event| {
        if let WindowEvent::Focused(active) = event
            && let Some(view) = weak.upgrade()
        {
            view.set_mindful_window_active(*active);
        }
        EventResult::Propagate
    });
    view.show()?;
    focus(view.window());
    VIEW.with_borrow_mut(|slot| *slot = Some(view));
    Ok(())
}

fn show_override(state: Arc<Backend>, sites: Vec<String>, preselect: bool) -> anyhow::Result<()> {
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
        quit_if_no_windows();
    });
}

fn quit_if_no_windows() {
    if VIEW.with_borrow(Option::is_none) && OVERRIDE.with_borrow(Option::is_none) {
        let _ = slint::quit_event_loop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AppState;
    use focuser_common::types::{BlockList, IntentionalOverride, WebsiteRule};
    use focuser_core::{BlockEngine, Database};
    use slint::platform::{
        EventLoopProxy, Platform, WindowAdapter, WindowEvent,
        software_renderer::MinimalSoftwareWindow,
    };
    use std::rc::Rc;
    use std::sync::mpsc;

    enum Event {
        Run(Box<dyn FnOnce() + Send>),
        Quit,
    }

    #[derive(Clone)]
    struct Offscreen(mpsc::Sender<Event>);

    impl EventLoopProxy for Offscreen {
        fn invoke_from_event_loop(
            &self,
            callback: Box<dyn FnOnce() + Send>,
        ) -> Result<(), slint::EventLoopError> {
            self.0.send(Event::Run(callback)).unwrap();
            Ok(())
        }

        fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
            self.0.send(Event::Quit).unwrap();
            Ok(())
        }
    }

    impl Platform for Offscreen {
        fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
            Some(Box::new(self.clone()))
        }

        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(MinimalSoftwareWindow::new(Default::default()))
        }
    }

    #[test]
    fn open_focuser_routes_using_fresh_eligible_reports() {
        let (events, loop_events) = mpsc::channel();
        slint::platform::set_platform(Box::new(Offscreen(events))).unwrap();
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
        let (classic, _) = mpsc::sync_channel(8);
        let backend = Backend::local(state.clone(), classic);
        let extension = ViewRequest::Override {
            from_extension: true,
        };
        state.note_website_block("unrelated.test");
        state.request_website_override_offer();
        show(backend.clone(), extension).unwrap();
        assert!(VIEW.with_borrow(Option::is_some));
        assert!(OVERRIDE.with_borrow(Option::is_none));

        state.note_website_block("eligible.test");
        state.request_website_override_offer();
        show(backend.clone(), extension).unwrap();
        let dialog = OVERRIDE.with_borrow_mut(Option::take).unwrap();
        assert_eq!(dialog.get_value(), "eligible.test");
        assert_eq!(dialog.get_stage(), OverrideStage::Site);
        dialog.hide().unwrap();

        show(backend.clone(), extension).unwrap();
        assert!(OVERRIDE.with_borrow(Option::is_none));
        show(
            backend,
            ViewRequest::Override {
                from_extension: false,
            },
        )
        .unwrap();
        let manual = OVERRIDE.with_borrow(|slot| slot.as_ref().unwrap().clone_strong());
        assert!(manual.get_value().is_empty());
        manual.window().dispatch_event(WindowEvent::CloseRequested);
        let Event::Run(release) = loop_events.try_recv().unwrap() else {
            panic!("expected to release the override window");
        };
        release();
        assert!(OVERRIDE.with_borrow(Option::is_none));
        assert!(
            loop_events.try_recv().is_err(),
            "the Websites window is still open"
        );

        let websites = VIEW.with_borrow(|slot| slot.as_ref().unwrap().clone_strong());
        websites
            .window()
            .dispatch_event(WindowEvent::CloseRequested);
        let Event::Run(release) = loop_events.try_recv().unwrap() else {
            panic!("expected to release the Websites window");
        };
        release();
        assert!(VIEW.with_borrow(Option::is_none));
        assert!(matches!(loop_events.try_recv().unwrap(), Event::Quit));
    }
}
