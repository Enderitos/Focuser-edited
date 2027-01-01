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
    }
}
