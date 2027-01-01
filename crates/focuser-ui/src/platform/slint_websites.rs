//! Slint windows owned solely by the on-demand child process.
use super::{
    lifecycle::{self, Change, Notifications, Sample},
    slint_backend::{Backend, Request},
    slint_process::ViewRequest,
    slint_startup::{Stamp, Timing},
    tray::activate_window,
};
use slint::{
    ComponentHandle,
    winit_030::{
        EventResult, WinitWindowAccessor,
        winit::{
            event::{ElementState, WindowEvent},
            raw_window_handle::{HasWindowHandle, RawWindowHandle},
            window::Window as WinitWindow,
        },
    },
};
use std::{
    cell::{Cell, OnceCell, RefCell},
    rc::Rc,
    sync::Arc,
    time::Duration,
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    UI::{
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{GetForegroundWindow, IsIconic, WM_NCDESTROY},
    },
};

#[path = "slint_acrylic.rs"]
mod acrylic;
#[path = "slint_appearance.rs"]
pub(super) mod appearance;
#[path = "slint_first_frame.rs"]
mod first_frame;
#[path = "slint_navigation.rs"]
mod navigation;
#[path = "slint_pages.rs"]
pub(super) mod pages;
#[cfg(test)]
#[path = "slint_focus_tests.rs"]
mod slint_focus_tests;
#[cfg(test)]
#[path = "slint_visual_tests.rs"]
mod slint_visual_tests;
#[path = "slint_override.rs"]
mod website_override;

#[cfg(test)]
#[path = "slint_offscreen_loop.rs"]
mod offscreen_loop;

slint::include_modules!();

thread_local! {
    static VIEW: RefCell<Option<WebsitesWindow>> = const { RefCell::new(None) };
    static OVERRIDE: RefCell<Option<OverrideDialog>> = const { RefCell::new(None) };
    static MINDFUL_INTERRUPTIONS: Cell<u64> = const { Cell::new(0) };
}

pub(super) fn open(state: Arc<Backend>, request: ViewRequest) {
    if let Err(error) = show(state.clone(), request, navigation::path()) {
        open_failed(&state, error);
    }
}

fn open_failed(state: &Backend, error: anyhow::Error) {
    tracing::warn!(%error, "Could not open the Focuser window");
    let _ = state.call::<()>(Request::WindowOpenFailed);
    quit_if_no_windows();
}

fn win32_hwnd(window: &WinitWindow) -> Option<HWND> {
    let handle = window.window_handle().ok()?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return None;
    };
    Some(HWND(handle.hwnd.get() as *mut _))
}

fn focus(window: &slint::Window) {
    if let Some(hwnd) = window.with_winit_window(win32_hwnd).flatten() {
        activate_window(hwnd);
    } else {
        window.set_minimized(false);
    }
}

fn fit_initial_window(window: &slint::Window) {
    use windows::Win32::{
        Graphics::Gdi::{
            GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
        },
        UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos},
    };

    window.with_winit_window(|window| {
        let Some(hwnd) = win32_hwnd(window) else {
            return;
        };
        let Ok(position) = window.outer_position() else {
            return;
        };
        let size = window.outer_size();
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: The Winit window owns the live HWND and monitor is writable.
        let have_work_area = unsafe {
            let nearest = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            GetMonitorInfoW(nearest, &mut monitor).as_bool()
        };
        if !have_work_area {
            return;
        }
        let work = monitor.rcWork;
        let width = (size.width as i32).min(work.right - work.left);
        let height = (size.height as i32).min(work.bottom - work.top);
        let x = position.x.clamp(work.left, work.right - width);
        let y = position.y.clamp(work.top, work.bottom - height);
        if (x, y, width, height)
            != (
                position.x,
                position.y,
                size.width as i32,
                size.height as i32,
            )
        {
            // SAFETY: Adjust the live window in physical pixels without taking focus.
            let _ = unsafe {
                SetWindowPos(
                    hwnd,
                    None,
                    x,
                    y,
                    width,
                    height,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                )
            };
        }
    });
}

fn show(
    state: Arc<Backend>,
    request: ViewRequest,
    page_path: Option<std::path::PathBuf>,
) -> anyhow::Result<()> {
    match request {
        ViewRequest::Websites => show_websites(state, page_path),
        ViewRequest::Override { from_extension } => {
            let sites: Vec<String> = state
                .call(Request::OverrideSites { from_extension })
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, "Could not load recent blocked sites");
                    Vec::new()
                });
            if from_extension && sites.is_empty() {
                show_websites(state, page_path)
            } else {
                show_override(state, sites, from_extension)
            }
        }
    }
}

fn is_foreground(window: &slint::Window) -> bool {
    window
        .with_winit_window(win32_hwnd)
        .flatten()
        .is_some_and(|hwnd| {
            // SAFETY: This query takes no arguments and does not change activation.
            unsafe { GetForegroundWindow() == hwnd }
        })
}

fn show_websites(state: Arc<Backend>, page_path: Option<std::path::PathBuf>) -> anyhow::Result<()> {
    if let Some(view) = VIEW.with_borrow(|slot| slot.as_ref().map(ComponentHandle::clone_strong)) {
        // A plain activation preserves the current page and any unlock in progress.
        if view.get_startup_pending() {
            return Ok(());
        }
        if !view.window().is_visible() {
            let theme = view.global::<Theme>();
            theme.set_visuals_visible(true);
            if first_frame::native(&state) {
                theme.set_desktop_acrylic(false);
                view.set_startup_pending(true);
                return first_frame::show(
                    &view,
                    theme.get_canvas(),
                    true,
                    |view| {
                        view.show()?;
                        view.window().request_redraw();
                        Ok(())
                    },
                    move |error| {
                        VIEW.with_borrow_mut(|slot| {
                            slot.take();
                        });
                        open_failed(&state, error);
                    },
                )
                .inspect_err(|_| {
                    view.set_startup_pending(false);
                });
            }
            view.show()?;
        }
        focus(view.window());
        return Ok(());
    }
    let timing = Timing::enabled();
    timing.mark("websites_component_create_started");
    let view = WebsitesWindow::new()?;
    appearance::refresh(&view.global::<Theme>());
    timing.mark("websites_component_created");
    let preference = page_path
        .as_deref()
        .map(navigation::Navigation::load)
        .unwrap_or_default();
    view.set_remembered_dashboard_page(preference.dashboard);
    view.set_remembered_rules_page(preference.rules);
    view.set_page(preference.page);
    let list_path = page_path
        .as_ref()
        .map(|path| path.with_file_name("last-list"));
    pages::bind_startup(&view, state.clone(), timing, list_path)?;
    let save_navigation = Rc::new({
        let weak = view.as_weak();
        let last = Cell::new(preference);
        move || {
            if let (Some(path), Some(view)) = (page_path.as_deref(), weak.upgrade()) {
                let current = navigation::Navigation {
                    page: view.get_page(),
                    dashboard: view.get_remembered_dashboard_page(),
                    rules: view.get_remembered_rules_page(),
                };
                if last.get() != current {
                    match current.save(path) {
                        Ok(()) => last.set(current),
                        Err(error) => tracing::warn!(%error, "Could not save navigation"),
                    }
                }
            }
        }
    });
    let save = save_navigation.clone();
    view.on_page_changed(move |_| save());
    let override_state = state.clone();
    view.on_open_intentional_override(move || {
        open(
            override_state.clone(),
            ViewRequest::Override {
                from_extension: false,
            },
        );
    });
    let weak = view.as_weak();
    view.window().on_close_requested(move || {
        save_navigation();
        if let Some(view) = weak.upgrade() {
            let startup_pending = view.get_startup_pending();
            view.set_startup_pending(false);
            view.set_dashboard_ready(false);
            tracing::info!(
                startup_pending,
                "Websites window received a normal close request"
            );
            view.global::<Theme>().set_visuals_visible(false);
            view.invoke_stop_celebration();
            view.invoke_close_protection();
        }
        // Destroy the window and models after Slint has processed the hide.
        let _ = slint::invoke_from_event_loop(|| {
            VIEW.with_borrow_mut(|slot| {
                // Another open may already have presented the window again.
                if slot
                    .as_ref()
                    .is_some_and(|view| !view.get_startup_pending() && !view.window().is_visible())
                {
                    slot.take();
                    tracing::info!("Closed Websites window released");
                }
            });
            quit_if_no_windows();
        });
        slint::CloseRequestResponse::HideWindow
    });
    let weak = view.as_weak();
    let backdrop_request = Rc::new(OnceCell::new());
    let event_backdrop_request = backdrop_request.clone();
    let refreshed_focus = Rc::new(Cell::new(None));
    let event_focus = refreshed_focus.clone();
    let published = timing
        .is_enabled()
        .then(|| Rc::new(Cell::new(None::<Stamp>)));
    let mut first_redraw = published.clone();
    let mut first_key = timing;
    let dashboard_frame_queued = Rc::new(Cell::new(false));
    view.window().on_winit_window_event(move |_, event| {
        if matches!(event, WindowEvent::RedrawRequested)
            && let Some(view) = weak.upgrade()
            && view.get_startup_pending()
            && view.window().is_visible()
        {
            view.set_startup_pending(false);
            let published = first_redraw.take().and_then(|published| published.get());
            let redraw = timing.stamp();
            let backdrop = event_backdrop_request.clone();
            let refreshed = event_focus.clone();
            // Slint presents after the filter returns. Reveal and enable Acrylic
            // on the next event-loop turn, after one opaque mapped frame.
            let weak = view.as_weak();
            let _ = slint::spawn_local(async move {
                let after_redraw = timing.stamp();
                if let Some(view) = weak.upgrade()
                    && view.window().is_visible()
                    && !view.get_startup_pending()
                {
                    first_frame::reveal(view.window());
                    tracing::info!("Websites first mapped redraw completed");
                    acrylic::refresh(&view, &backdrop);
                    focus(view.window());
                    let foreground = is_foreground(view.window());
                    set_mindful_window_focus(&view, foreground);
                    refreshed.set(Some(foreground && !view.get_failed()));
                }
                if let Some(published) = published {
                    published.mark("initial_ui_state_published");
                    redraw.mark("first_redraw_dispatched");
                    after_redraw.mark("event_loop_after_first_redraw");
                }
            });
        }
        if matches!(event, WindowEvent::RedrawRequested)
            && let Some(view) = weak.upgrade()
            && view.window().is_visible()
            && view.get_dashboard_visible()
            && !view.get_dashboard_ready()
            && !dashboard_frame_queued.replace(true)
        {
            let weak = view.as_weak();
            let queued = dashboard_frame_queued.clone();
            if slint::spawn_local(async move {
                queued.set(false);
                if let Some(view) = weak.upgrade()
                    && view.window().is_visible()
                {
                    view.invoke_dashboard_frame_presented();
                }
            })
            .is_err()
            {
                dashboard_frame_queued.set(false);
            }
        }
        if first_key.is_enabled()
            && matches!(event, WindowEvent::KeyboardInput { event, is_synthetic: false, .. }
                if event.state == ElementState::Pressed && !event.repeat)
        {
            std::mem::take(&mut first_key).mark("first_window_key_pressed");
        }
        if matches!(
            event,
            WindowEvent::Focused(true) | WindowEvent::ThemeChanged(_)
        ) && event_focus.get().is_some()
            && let Some(view) = weak.upgrade()
            && !view.get_startup_pending()
        {
            acrylic::refresh(&view, &event_backdrop_request);
        }
        if let WindowEvent::Focused(active) = event
            && let Some(view) = weak.upgrade()
            && !view.get_startup_pending()
        {
            refresh_on_focus(&view, &event_focus, *active);
        }
        EventResult::Propagate
    });
    let native = first_frame::native(&state);
    view.set_startup_pending(native);
    let canvas = view.global::<Theme>().get_canvas();
    VIEW.with_borrow_mut(|slot| *slot = Some(view.clone_strong()));
    first_frame::show(
        &view,
        canvas,
        native,
        move |view| {
            timing.mark("window_show_started");
            view.show()?;
            timing.mark("window_show_returned");
            fit_initial_window(view.window());
            if let Some(hwnd) = view.window().with_winit_window(win32_hwnd).flatten() {
                listen_for_mindful_interruptions(hwnd);
                let weak = view.as_weak();
                appearance::listen(hwnd, move || {
                    let _ = weak.upgrade_in_event_loop(|view| {
                        if view.window().is_visible() {
                            appearance::refresh(&view.global::<Theme>());
                        }
                    });
                });
            }
            if !native {
                let foreground = is_foreground(view.window());
                set_mindful_window_focus(&view, foreground);
                refreshed_focus.set(Some(foreground && !view.get_failed()));
            }
            if let Some(published) = published {
                published.set(Some(timing.stamp()));
            }
            view.window().request_redraw();
            Ok(())
        },
        move |error| {
            VIEW.with_borrow_mut(|slot| {
                slot.take();
            });
            open_failed(&state, error);
        },
    )
    .inspect_err(|_| {
        VIEW.with_borrow_mut(|slot| {
            slot.take();
        });
    })
}

fn mindful_window_focused(view: &WebsitesWindow) -> bool {
    view.get_mindful_window_active()
        && !view.window().is_minimized()
        && view
            .window()
            .with_winit_window(|window| {
                win32_hwnd(window).is_some_and(|hwnd| {
                    // SAFETY: Both calls query the state of the live window without activating it.
                    unsafe { GetForegroundWindow() == hwnd && !IsIconic(hwnd).as_bool() }
                })
            })
            .unwrap_or(true)
}

#[derive(Clone, Copy)]
struct MindfulContinuity {
    event: u64,
    sample: Sample,
}

impl MindfulContinuity {
    fn now() -> Self {
        Self {
            event: MINDFUL_INTERRUPTIONS.get(),
            sample: Sample::now(),
        }
    }

    fn interrupted_since(self, prior: Self) -> bool {
        self.event != prior.event
            || self.sample.slept_since(prior.sample)
            || self.sample.elapsed_since(prior.sample) >= Duration::from_secs(3)
    }
}

fn interrupt_mindful_countdown() {
    MINDFUL_INTERRUPTIONS.set(MINDFUL_INTERRUPTIONS.get().wrapping_add(1));
}

fn listen_for_mindful_interruptions(hwnd: HWND) {
    let data = Box::into_raw(Box::new(Notifications::register(hwnd)));
    // SAFETY: The window is owned by this thread. The subclass owns the
    // registrations until destruction if installation succeeds.
    if !unsafe { SetWindowSubclass(hwnd, Some(mindful_window_proc), 1, data as usize) }.as_bool() {
        // SAFETY: Installation failed, so no callback owns this allocation.
        drop(unsafe { Box::from_raw(data) });
        tracing::warn!("Could not subscribe Mindful Unlock to Windows transitions");
    }
}

unsafe extern "system" fn mindful_window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    if matches!(
        lifecycle::change(message, wparam),
        Some(Change::Suspend | Change::Resume | Change::Session)
    ) {
        // Record the edge synchronously, including when focus is restored
        // before Slint gets its next timer callback. No reentrant UI work.
        interrupt_mindful_countdown();
    }
    if message == WM_NCDESTROY {
        // SAFETY: This callback owns the allocation passed at installation.
        unsafe {
            let _ = RemoveWindowSubclass(window, Some(mindful_window_proc), id);
            drop(Box::from_raw(data as *mut Notifications));
        }
    }
    // SAFETY: Pass the original arguments on to Win32's subclass chain.
    unsafe { DefSubclassProc(window, message, wparam, lparam) }
}

fn set_mindful_window_focus(view: &WebsitesWindow, active: bool) {
    view.set_mindful_window_active(active);
    view.global::<Theme>().set_window_active(active);
    if view.get_protection_dialog() == 2 {
        // Deliver the native edge synchronously so a quick loss and regain cannot coalesce.
        view.invoke_mindful_action("window-focus".into(), 0);
    }
}

fn refresh_on_focus(view: &WebsitesWindow, refreshed: &Cell<Option<bool>>, active: bool) {
    set_mindful_window_focus(view, active);
    if refreshed.get().is_some() && refreshed.replace(Some(active)) == Some(false) && active {
        // Defer backend reads until Slint has processed the focus event.
        let _ = view.as_weak().upgrade_in_event_loop(|view| {
            if view.window().is_visible() {
                view.invoke_window_activated();
            }
        });
    }
}

fn show_override(state: Arc<Backend>, sites: Vec<String>, preselect: bool) -> anyhow::Result<()> {
    let existing = OVERRIDE.with_borrow(|slot| {
        slot.as_ref()
            .filter(|view| view.get_startup_pending() || view.window().is_visible())
            .map(ComponentHandle::clone_strong)
    });
    if let Some(view) = existing {
        if view.get_stage() == OverrideStage::Site {
            website_override::set_sites(&view, sites, preselect);
        }
        if !view.get_startup_pending() {
            focus(view.window());
        }
        return Ok(());
    }
    let view = OverrideDialog::new()?;
    appearance::refresh(&view.global::<Theme>());
    website_override::set_sites(&view, sites, preselect);
    website_override::bind(&view, state.clone());
    let weak = view.as_weak();
    view.on_dismiss(move || {
        if let Some(view) = weak.upgrade() {
            view.set_startup_pending(false);
            view.global::<Theme>().set_visuals_visible(false);
            let _ = view.hide();
            release_override();
        }
    });
    let weak = view.as_weak();
    view.window().on_close_requested(move || {
        if let Some(view) = weak.upgrade() {
            view.set_startup_pending(false);
            view.global::<Theme>().set_visuals_visible(false);
        }
        release_override();
        slint::CloseRequestResponse::HideWindow
    });
    let native = first_frame::native(&state);
    view.set_startup_pending(native);
    let weak = view.as_weak();
    view.window().on_winit_window_event(move |_, event| {
        if matches!(event, WindowEvent::RedrawRequested)
            && let Some(view) = weak.upgrade()
            && view.get_startup_pending()
            && view.window().is_visible()
        {
            view.set_startup_pending(false);
            let _ = weak.upgrade_in_event_loop(|view| {
                if view.window().is_visible() && !view.get_startup_pending() {
                    first_frame::reveal(view.window());
                    focus(view.window());
                }
            });
        }
        EventResult::Propagate
    });
    let canvas = view.global::<Theme>().get_canvas();
    OVERRIDE.with_borrow_mut(|slot| *slot = Some(view.clone_strong()));
    first_frame::show(
        &view,
        canvas,
        native,
        move |view| {
            view.show()?;
            fit_initial_window(view.window());
            if let Some(hwnd) = view.window().with_winit_window(win32_hwnd).flatten() {
                let weak = view.as_weak();
                appearance::listen(hwnd, move || {
                    let _ = weak.upgrade_in_event_loop(|view| {
                        if view.window().is_visible() {
                            appearance::refresh(&view.global::<Theme>());
                        }
                    });
                });
            }
            view.invoke_focus_entry();
            if native {
                view.window().request_redraw();
            } else {
                focus(view.window());
            }
            Ok(())
        },
        move |error| {
            OVERRIDE.with_borrow_mut(|slot| {
                slot.take();
            });
            open_failed(&state, error);
        },
    )
    .inspect_err(|_| {
        OVERRIDE.with_borrow_mut(|slot| {
            slot.take();
        });
    })
}

fn release_override() {
    let _ = slint::invoke_from_event_loop(|| {
        OVERRIDE.with_borrow_mut(|slot| {
            if slot
                .as_ref()
                .is_some_and(|view| !view.get_startup_pending() && !view.window().is_visible())
            {
                slot.take();
            }
        });
        quit_if_no_windows();
    });
}

fn quit_if_no_windows() {
    if VIEW.with_borrow(Option::is_none) && OVERRIDE.with_borrow(Option::is_none) {
        tracing::info!("All Slint windows released; requesting event-loop exit");
        let _ = slint::quit_event_loop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AppState;
    use focuser_common::types::{BlockList, IntentionalOverride, WebsiteRule};
    use focuser_core::{BlockEngine, Database};
    use slint::Model;
    use slint::platform::{
        EventLoopProxy, Platform, WindowAdapter, WindowEvent,
        software_renderer::MinimalSoftwareWindow,
    };
    use std::rc::Rc;
    use std::sync::mpsc;

    use super::offscreen_loop::{Event, Proxy, in_isolated_process};

    thread_local! {
        static TEST_CLIPBOARD: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    struct Offscreen(Proxy);

    impl Platform for Offscreen {
        fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
            Some(Box::new(self.0.clone()))
        }

        fn run_event_loop(&self) -> Result<(), slint::PlatformError> {
            // This fixture dispatches the queued events explicitly.
            Ok(())
        }

        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(MinimalSoftwareWindow::new(Default::default()))
        }
    }

    struct AnswerPlatform;

    impl Platform for AnswerPlatform {
        fn clipboard_text(&self, _: slint::platform::Clipboard) -> Option<String> {
            TEST_CLIPBOARD.with(|text| text.borrow().clone())
        }

        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(MinimalSoftwareWindow::new(Default::default()))
        }
    }

    slint::slint! {
        #[edition = "1.19"]
        import { OverrideAnswerEdit } from "native-ui/override-settings.slint";
        export component AnswerFixture inherits Window {
            in property <length> field-width: 200px;
            in-out property <string> value <=> field.text;
            out property <length> field-height: field.height;
            out property <length> wrapped-height: field.wrapped-height;
            out property <length> row-height: field.row-height;
            public function focus-answer() { field.focus(); }

            field := OverrideAnswerEdit { width: root.field-width; }
        }
    }

    #[test]
    fn configured_answer_wraps_and_keeps_the_same_keyboard_input() {
        slint::platform::set_platform(Box::new(AnswerPlatform)).unwrap();
        let view = AnswerFixture::new().unwrap();
        view.show().unwrap();
        view.invoke_focus_answer();
        let short = view.get_field_height();
        use slint::platform::Key;
        let key = |text: slint::SharedString, pressed| {
            view.window().dispatch_event(if pressed {
                WindowEvent::KeyPressed { text }
            } else {
                WindowEvent::KeyReleased { text }
            });
        };
        let shortcut = |letter: &str| {
            key(Key::Control.into(), true);
            key(letter.into(), true);
            key(letter.into(), false);
            key(Key::Control.into(), false);
        };
        let long = "A long answer with interior spaces that can wrap at a narrow window width.";
        key("A ".into(), true);
        TEST_CLIPBOARD.with(|text| *text.borrow_mut() = Some(long[2..].into()));
        shortcut("v");
        assert_eq!(view.get_value().as_str(), long);
        assert!(view.get_wrapped_height() > 2.0 * view.get_row_height());

        let settle = || {
            // Evaluating the binding starts the transition before advancing time.
            let _ = view.get_field_height();
            std::thread::sleep(std::time::Duration::from_millis(160));
            slint::platform::update_timers_and_animations();
            view.get_field_height()
        };
        assert!(settle() > short);
        view.set_field_width(1100.0);
        assert_eq!(settle(), short);
        key(Key::Backspace.into(), true);
        assert_eq!(view.get_value().as_str(), &long[..long.len() - 1]);
        view.set_field_width(200.0);
        assert!(settle() > short);
        shortcut("a");
        key("Short".into(), true);
        assert_eq!(view.get_value(), "Short");
        assert_eq!(settle(), short);
    }

    fn grant(dialog: &OverrideDialog, site: &str) {
        for value in [site, "Work", "5"] {
            dialog.set_value(value.into());
            dialog.invoke_submit();
        }
        assert!(!dialog.window().is_visible());
    }

    #[test]
    fn open_focuser_routes_using_fresh_eligible_reports() {
        if !in_isolated_process(concat!(
            module_path!(),
            "::open_focuser_routes_using_fresh_eligible_reports"
        )) {
            return;
        }
        let (events, loop_events) = mpsc::channel();
        slint::platform::set_platform(Box::new(Offscreen(Proxy(events)))).unwrap();
        // Match the child broker: hiding the last window must not quit Slint
        // before deferred cleanup can process a queued reopen.
        slint::run_event_loop_until_quit().unwrap();
        let db = Database::open_in_memory().unwrap();
        let mut list = BlockList::new("Focus");
        list.websites.push(WebsiteRule::domain("eligible.test"));
        list.websites.push(WebsiteRule::domain("other.test"));
        list.intentional_override = Some(IntentionalOverride {
            enabled: true,
            question: "Why?".into(),
            answer_hash: IntentionalOverride::hash_answer("Work").unwrap(),
        });
        db.create_block_list(&list).unwrap();
        let state = Arc::new(AppState::new_headless(BlockEngine::new(db).unwrap()));
        let backend = Backend::local(state.clone());
        let extension = ViewRequest::Override {
            from_extension: true,
        };
        let dir = tempfile::tempdir().unwrap();
        let page_path = dir.path().join("last-page");
        std::fs::write(&page_path, "0").unwrap();
        let show = |state, request| super::show(state, request, Some(page_path.clone()));
        state.note_website_block("unrelated.test");
        state.request_website_override_offer();
        show(backend.clone(), extension).unwrap();
        let main = VIEW.with_borrow(|slot| slot.as_ref().unwrap().clone_strong());
        let initial_rules = main.get_rules();
        let focus_state = Cell::new(Some(true));
        refresh_on_focus(&main, &focus_state, true);
        assert!(
            loop_events.try_recv().is_err(),
            "startup focus needs no refresh"
        );
        assert!(initial_rules == main.get_rules());

        focuser_app::execute(
            &state,
            focuser_app::Command::AddWebsiteRule {
                list_id: list.id,
                rule: focuser_common::types::WebsiteMatchType::Domain("focus-refresh.test".into()),
            },
        )
        .unwrap();
        assert_eq!(initial_rules.row_count(), 2);
        refresh_on_focus(&main, &focus_state, false);
        refresh_on_focus(&main, &focus_state, true);
        refresh_on_focus(&main, &focus_state, true);
        let Event::Run(refresh) = loop_events.try_recv().unwrap() else {
            panic!("expected a refresh on regained focus");
        };
        refresh();
        assert!(initial_rules == main.get_rules());
        assert_eq!(initial_rules.row_count(), 3);
        assert!(
            loop_events.try_recv().is_err(),
            "one refresh per focus gain"
        );

        main.set_page(1);
        main.window().set_minimized(true);
        assert!(main.window().is_minimized());
        show(backend.clone(), ViewRequest::Websites).unwrap();
        assert!(!main.window().is_minimized());
        assert_eq!(main.get_page(), 1);
        assert!(
            VIEW.with_borrow(|slot| std::ptr::eq(slot.as_ref().unwrap().window(), main.window()))
        );
        assert!(OVERRIDE.with_borrow(Option::is_none));
        drop(main);

        state.note_website_block("eligible.test");
        state.request_website_override_offer();
        show(backend.clone(), extension).unwrap();
        let dialog = OVERRIDE.with_borrow(|slot| slot.as_ref().unwrap().clone_strong());
        assert_eq!(dialog.get_value(), "eligible.test");
        assert_eq!(dialog.get_stage(), OverrideStage::Site);
        dialog.window().dispatch_event(WindowEvent::CloseRequested);
        let dialog_weak = dialog.as_weak();
        drop(dialog);
        let Event::Run(release) = loop_events.try_recv().unwrap() else {
            panic!("expected to release the suggested override window");
        };
        release();
        assert!(dialog_weak.upgrade().is_none());

        show(backend.clone(), extension).unwrap();
        assert!(OVERRIDE.with_borrow(Option::is_none));
        show(
            backend.clone(),
            ViewRequest::Override {
                from_extension: false,
            },
        )
        .unwrap();
        let manual = OVERRIDE.with_borrow(|slot| slot.as_ref().unwrap().clone_strong());
        assert!(manual.get_value().is_empty());
        manual.window().set_minimized(true);
        assert!(manual.window().is_minimized());
        show(
            backend.clone(),
            ViewRequest::Override {
                from_extension: false,
            },
        )
        .unwrap();
        assert!(!manual.window().is_minimized());
        assert!(
            OVERRIDE
                .with_borrow(|slot| std::ptr::eq(slot.as_ref().unwrap().window(), manual.window()))
        );
        grant(&manual, "eligible.test");
        let manual_weak = manual.as_weak();
        drop(manual);
        let Event::Run(release) = loop_events.try_recv().unwrap() else {
            panic!("expected to release the override window");
        };
        release();
        assert!(OVERRIDE.with_borrow(Option::is_none));
        assert!(manual_weak.upgrade().is_none());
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
        show(backend.clone(), ViewRequest::Websites).unwrap();
        release();
        assert!(websites.window().is_visible());
        assert!(
            loop_events.try_recv().is_err(),
            "reopening must keep the child alive"
        );
        assert!(
            VIEW.with_borrow(|slot| std::ptr::eq(
                slot.as_ref().unwrap().window(),
                websites.window()
            ))
        );
        state.note_website_block("other.test");
        state.request_website_override_offer();
        show(backend, extension).unwrap();
        let last = OVERRIDE.with_borrow(|slot| slot.as_ref().unwrap().clone_strong());
        assert_eq!(last.get_value(), "other.test");
        // Simulate WM_CLOSE after mapping but before the startup redraw.
        // A hidden window cannot deliver that redraw to clear the flag.
        websites.set_startup_pending(true);
        websites
            .window()
            .dispatch_event(WindowEvent::CloseRequested);
        assert!(!websites.get_startup_pending());
        let websites_weak = websites.as_weak();
        drop(websites);
        let Event::Run(release) = loop_events.try_recv().unwrap() else {
            panic!("expected to release the Websites window");
        };
        release();
        assert!(VIEW.with_borrow(Option::is_none));
        assert!(websites_weak.upgrade().is_none());
        assert!(
            loop_events.try_recv().is_err(),
            "the override is still open"
        );

        grant(&last, "other.test");
        let last_weak = last.as_weak();
        drop(last);
        let Event::Run(release) = loop_events.try_recv().unwrap() else {
            panic!("expected to release the last window after a successful override");
        };
        release();
        assert!(last_weak.upgrade().is_none());
        assert!(matches!(loop_events.try_recv().unwrap(), Event::Quit));
        assert!(
            loop_events.try_recv().is_err(),
            "cleanup left no queued work"
        );
        drop(loop_events);
        assert!(matches!(
            slint::invoke_from_event_loop(|| panic!("a disconnected loop must not run callbacks")),
            Err(slint::EventLoopError::EventLoopTerminated)
        ));
        assert!(matches!(
            slint::quit_event_loop(),
            Err(slint::EventLoopError::EventLoopTerminated)
        ));
    }
}
