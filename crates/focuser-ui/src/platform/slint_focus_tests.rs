use super::slint_visual_tests::{draw, save_frame, setup};
use super::{FocusHistoryRow, FocusRingTestWindow, FocusSessionTestWindow, Theme};
use slint::{
    ComponentHandle, LogicalPosition, ModelRc, PhysicalSize, VecModel,
    platform::{Key, PointerEventButton, WindowEvent},
};

fn pointer(window: &slint::Window, x: f32, y: f32, pressed: bool) {
    let position = LogicalPosition::new(x, y);
    let button = PointerEventButton::Left;
    window.dispatch_event(if pressed {
        WindowEvent::PointerPressed { position, button }
    } else {
        WindowEvent::PointerReleased { position, button }
    });
}

fn key(window: &slint::Window, text: impl Into<slint::SharedString>) {
    let text = text.into();
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window.dispatch_event(WindowEvent::KeyReleased { text });
}

#[test]
fn focus_ring_edit_does_not_move_dial_and_drag_uses_expanded_range() {
    let (surface, tick) = setup();
    let view = FocusRingTestWindow::new().unwrap();
    view.show().unwrap();
    surface.set_size(PhysicalSize::new(160, 200));
    tick(0);
    draw(&surface, 160, 200);
    let weak = view.as_weak();
    view.on_committed(move |text, seconds| {
        let view = weak.unwrap();
        let mut value = view.get_value();
        if seconds == -1 {
            let minutes = text.parse::<i32>().unwrap();
            value.seconds = minutes * 60;
            value.text = text;
            value.maximum = value.maximum.max(value.seconds);
            value.scale = (value.maximum / 60).to_string().into();
        } else {
            value.seconds = seconds;
            value.text = (seconds / 60).to_string().into();
        }
        view.set_value(value);
    });

    pointer(view.window(), 80.0, 56.0, true);
    pointer(view.window(), 80.0, 56.0, false);
    assert_eq!(view.get_value().seconds, 1500);
    key(view.window(), "1");
    key(view.window(), "2");
    key(view.window(), "0");
    key(view.window(), Key::Return);
    assert_eq!(view.get_value().text, "120");
    assert_eq!(view.get_value().maximum, 7200);

    pointer(view.window(), 80.0, 56.0, true);
    pointer(view.window(), 80.0, 56.0, false);
    key(view.window(), "9");
    key(view.window(), Key::Escape);
    assert_eq!(view.get_value().text, "120");

    pointer(view.window(), 80.0, 12.0, true);
    view.window().dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(134.0, 67.0),
    });
    tick(1);
    view.window().request_redraw();
    draw(&surface, 160, 200);
    assert!((view.get_displayed() - view.get_value().seconds as f32 / 7200.0).abs() < 0.001);
    pointer(view.window(), 134.0, 67.0, false);
    assert!(view.get_value().seconds > 3600);
    assert_eq!(view.get_value().maximum, 7200);

    pointer(view.window(), 80.0, 56.0, true);
    pointer(view.window(), 80.0, 56.0, false);
    key(view.window(), "7");
    key(view.window(), "5");
    pointer(view.window(), 80.0, 173.0, true);
    pointer(view.window(), 80.0, 173.0, false);
    assert_eq!(view.get_value().text, "75");
}

#[test]
fn focus_history_overflow_scrolls_without_resizing_either_panel() {
    let (surface, tick) = setup();
    let view = FocusSessionTestWindow::new().unwrap();
    view.global::<Theme>().set_reduced_motion(true);
    view.show().unwrap();

    for width in [848, 591] {
        let height = 600;
        surface.set_size(PhysicalSize::new(width as u32, height as u32));
        let mut dimensions = None;
        for (period, count) in [(0, 3), (1, 0), (2, 60)] {
            view.set_period(period);
            view.set_rows(ModelRc::new(VecModel::from(
                (0..count)
                    .map(|index| FocusHistoryRow {
                        phase: index % 3,
                        duration: match index % 3 {
                            0 => "25m",
                            1 => "5m",
                            _ => "15m",
                        }
                        .into(),
                        time: if period == 2 {
                            "Dec 31 11:20 – 11:45"
                        } else {
                            "11:20 – 11:45"
                        }
                        .into(),
                        list_name: if width == 591 {
                            "Research, reading and reference material"
                        } else {
                            "Study"
                        }
                        .into(),
                        disposition: "Completed".into(),
                    })
                    .collect::<Vec<_>>(),
            )));
            view.window().request_redraw();
            tick(50 * (period + 1) as u64);
            let pixels = draw(&surface, width, height);
            if let Some(directory) = std::env::var_os("FOCUSER_DASHBOARD_PREVIEW") {
                save_frame(
                    std::path::Path::new(&directory),
                    &format!("focus-history-{period}-{width}.ppm"),
                    width,
                    height,
                    pixels.clone(),
                );
            }
            assert!(view.get_header_alignment() <= 1.0);
            assert_eq!(view.get_controls_height(), view.get_history_height());
            let current = (view.get_controls_height(), view.get_records_height());
            assert_eq!(*dimensions.get_or_insert(current), current);
            if period == 2 {
                view.window().dispatch_event(WindowEvent::PointerScrolled {
                    position: LogicalPosition::new(width as f32 * 0.85, 295.0),
                    delta_x: 0.0,
                    delta_y: -210.0,
                });
                view.window().request_redraw();
                tick(200);
                let scrolled = draw(&surface, width, height);
                assert!(view.get_records_y() < 0.0);
                let header = 135 * width;
                assert_eq!(&pixels[..header], &scrolled[..header]);
                assert_ne!(&pixels[header..], &scrolled[header..]);
            }
        }
        for phase in [1, 2] {
            view.set_running(true);
            view.set_phase(phase);
            view.window().request_redraw();
            tick(220);
            let pixels = draw(&surface, width, height);
            assert_eq!(view.get_controls_height(), view.get_history_height());
            assert!(
                view.get_controls_height() < dimensions.unwrap().0,
                "active controls measured {} px against a {} px setup",
                view.get_controls_height(),
                dimensions.unwrap().0
            );
            assert!(view.get_records_height() > 0.0);
            if let Some(directory) = std::env::var_os("FOCUSER_DASHBOARD_PREVIEW") {
                save_frame(
                    std::path::Path::new(&directory),
                    &format!("focus-active-{phase}-{width}.ppm"),
                    width,
                    height,
                    pixels,
                );
            }
        }
        view.set_running(false);
    }
    if let Some(directory) = std::env::var_os("FOCUSER_DASHBOARD_PREVIEW") {
        view.window()
            .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.25 });
        surface.set_size(PhysicalSize::new(1060, 750));
        view.window().request_redraw();
        tick(250);
        save_frame(
            std::path::Path::new(&directory),
            "focus-history-125-percent.ppm",
            1060,
            750,
            draw(&surface, 1060, 750),
        );
        view.set_light_backdrop(true);
        view.global::<Theme>().set_desktop_acrylic(true);
        view.window().request_redraw();
        tick(260);
        save_frame(
            std::path::Path::new(&directory),
            "focus-history-light-desktop.ppm",
            1060,
            750,
            draw(&surface, 1060, 750),
        );
    }
}

#[test]
fn focus_ring_entrance_retargets_and_stops_when_hidden() {
    let (surface, tick) = setup();
    let view = FocusRingTestWindow::new().unwrap();
    view.show().unwrap();
    surface.set_size(PhysicalSize::new(160, 200));
    let weak = view.as_weak();
    let commits = std::rc::Rc::new(std::cell::Cell::new(0));
    let observed = commits.clone();
    view.on_committed(move |_, _| {
        assert!(weak.upgrade().is_some());
        observed.set(observed.get() + 1);
    });
    let frame = |time, name| {
        tick(time);
        view.window().request_redraw();
        let pixels = draw(&surface, 160, 200);
        if let Some(directory) = std::env::var_os("FOCUSER_DASHBOARD_PREVIEW") {
            save_frame(std::path::Path::new(&directory), name, 160, 200, pixels);
        }
    };

    frame(0, "focus-motion-00-zero.ppm");
    assert!(view.get_displayed().abs() < 0.001);
    frame(180, "focus-motion-01-rise.ppm");
    assert!((0.0..0.416).contains(&view.get_displayed()));
    frame(750, "focus-motion-02-settled.ppm");
    assert!((view.get_displayed() - 1500.0 / 3600.0).abs() < 0.001);
    let set = |seconds| {
        let mut value = view.get_value();
        value.seconds = seconds;
        value.text = (seconds / 60).to_string().into();
        view.set_value(value);
    };
    set(3600);
    frame(760, "focus-motion-03-retarget.ppm");
    frame(950, "focus-motion-04-rising.ppm");
    let interrupted = view.get_displayed();
    assert!(interrupted > 0.416 && interrupted < 1.0);
    set(300);
    frame(950, "focus-motion-05-interrupted.ppm");
    assert!((view.get_displayed() - interrupted).abs() < 0.001);
    set(3600);
    frame(960, "focus-motion-06-maximum-target.ppm");
    frame(1700, "focus-motion-07-maximum.ppm");
    assert!((view.get_displayed() - 1.0).abs() < 0.001);

    set(1800);
    frame(1710, "focus-motion-08-before-hide.ppm");
    view.set_show_ring(false);
    frame(1720, "focus-motion-09-hidden.ppm");
    tick(2500);
    assert!(!surface.draw_if_needed(|_| panic!("hidden ring requested a redraw")));
    assert!(slint::platform::duration_until_next_timer_update().is_none());
    view.global::<Theme>().set_reduced_motion(true);
    view.set_show_ring(true);
    frame(2510, "focus-motion-10-reduced.ppm");
    assert!(
        (view.get_displayed() - 0.5).abs() < 0.001,
        "reduced-motion fraction {}",
        view.get_displayed()
    );
    assert_eq!(commits.get(), 0, "presentation must not commit a duration");
}
