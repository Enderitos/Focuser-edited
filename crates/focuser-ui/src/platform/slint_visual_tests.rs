use super::{HoldActionTestWindow, Theme, VisualTestWindow, offscreen_loop::Proxy};
use slint::{
    ComponentHandle, LogicalPosition, PhysicalSize, PlatformError, Rgb8Pixel,
    platform::{
        EventLoopProxy, Platform, PointerEventButton, WindowAdapter, WindowEvent,
        software_renderer::MinimalSoftwareWindow, update_timers_and_animations,
    },
};
use std::{cell::Cell, rc::Rc, time::Duration};

struct Clock {
    now: Rc<Cell<Duration>>,
    surface: Rc<MinimalSoftwareWindow>,
    proxy: Option<Proxy>,
}

impl Platform for Clock {
    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        self.proxy
            .clone()
            .map(|proxy| Box::new(proxy) as Box<dyn EventLoopProxy>)
    }

    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.surface.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.now.get()
    }
}

pub(super) fn setup() -> (Rc<MinimalSoftwareWindow>, impl Fn(u64)) {
    setup_with_proxy(None)
}

pub(super) fn setup_with_proxy(proxy: Option<Proxy>) -> (Rc<MinimalSoftwareWindow>, impl Fn(u64)) {
    let now = Rc::new(Cell::new(Duration::ZERO));
    let surface = MinimalSoftwareWindow::new(Default::default());
    slint::platform::set_platform(Box::new(Clock {
        now: now.clone(),
        surface: surface.clone(),
        proxy,
    }))
    .unwrap();
    (surface, move |ms| {
        now.set(Duration::from_millis(ms));
        update_timers_and_animations();
    })
}

pub(super) fn draw(surface: &MinimalSoftwareWindow, width: usize, height: usize) -> Vec<Rgb8Pixel> {
    let mut pixels = vec![Rgb8Pixel::default(); width * height];
    assert!(surface.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, width);
    }));
    pixels
}

pub(super) fn save_frame(
    directory: &std::path::Path,
    name: &str,
    width: usize,
    height: usize,
    pixels: Vec<Rgb8Pixel>,
) {
    if std::env::var_os("FOCUSER_TARGETED_UI_PREVIEW").is_some()
        && ![
            "create-list-",
            "override-footer-",
            "dashboard",
            "focus-",
            "statistics-",
            "settings-",
            "protection-",
            "block-list",
            "allowance-card-",
            "mixed-allowances-",
            "confetti-",
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix))
    {
        return;
    }
    std::fs::create_dir_all(directory).unwrap();
    let mut ppm = format!("P6\n{width} {height}\n255\n").into_bytes();
    ppm.extend(
        pixels
            .into_iter()
            .flat_map(|pixel| [pixel.r, pixel.g, pixel.b]),
    );
    std::fs::write(directory.join(name), ppm).unwrap();
}

#[test]
fn duplicate_settings_section_renders_at_normal_and_constrained_widths() {
    use super::{DuplicateSettingsTestWindow, DuplicateSource};
    use slint::{ModelRc, VecModel, platform::Key};

    let (surface, advance) = setup();
    let view = DuplicateSettingsTestWindow::new().unwrap();
    view.set_names(ModelRc::new(VecModel::from(vec![
        "Work Focus".into(),
        "Research, reading and reference material for the afternoon".into(),
        "Evening".into(),
    ])));
    view.set_sources(ModelRc::new(VecModel::from(vec![
        DuplicateSource {
            id: "work".into(),
            rules: "14 websites · 2 apps".into(),
            schedule_allowances: "Schedule included · Allowance included".into(),
            override_status: "Enabled · Included".into(),
            protection: "Protected".into(),
            protected: true,
        },
        DuplicateSource {
            id: "research".into(),
            rules: "5 websites · 0 apps".into(),
            schedule_allowances: "No schedule · No list allowance".into(),
            override_status: "Unconfigured".into(),
            protection: "Unlocked".into(),
            protected: false,
        },
        DuplicateSource::default(),
    ])));
    let output = std::env::var_os("FOCUSER_DASHBOARD_PREVIEW");
    view.show().unwrap();
    for (index, (label, logical_width, scale)) in [("normal", 850, 1.0), ("constrained", 380, 1.25)]
        .into_iter()
        .enumerate()
    {
        let time = index as u64 * 1_000;
        let width = (logical_width as f32 * scale) as usize;
        let height = (560.0 * scale) as usize;
        view.window()
            .dispatch_event(WindowEvent::ScaleFactorChanged {
                scale_factor: scale,
            });
        surface.set_size(PhysicalSize::new(width as u32, height as u32));
        advance(time);
        let closed = draw(&surface, width, height);
        if let Some(path) = &output {
            save_frame(
                std::path::Path::new(path),
                &format!("settings-duplicate-{label}.ppm"),
                width,
                height,
                closed.clone(),
            );
        }

        view.invoke_open_source();
        advance(time + 300);
        let opened = draw(&surface, width, height);
        if let Some(path) = &output {
            save_frame(
                std::path::Path::new(path),
                &format!("settings-duplicate-{label}-open.ppm"),
                width,
                height,
                opened.clone(),
            );
        }
        assert!(view.get_source_open());
        assert_ne!(closed, opened);

        view.window().dispatch_event(WindowEvent::KeyPressed {
            text: Key::Escape.into(),
        });
        assert!(
            !view.get_source_open(),
            "Escape closes the popup immediately"
        );
    }
}

#[test]
fn protection_setup_keeps_full_footer_visible_at_scaled_sizes() {
    use super::ProtectionLayoutTestWindow;

    let (surface, advance) = setup();
    let view = ProtectionLayoutTestWindow::new().unwrap();
    let output = std::env::var_os("FOCUSER_DASHBOARD_PREVIEW");
    view.show().unwrap();
    for (index, (size, logical_width, logical_height, scale)) in
        [("normal", 950, 700, 1.0), ("constrained", 380, 320, 1.5)]
            .into_iter()
            .enumerate()
    {
        let width = (logical_width as f32 * scale) as usize;
        let height = (logical_height as f32 * scale) as usize;
        view.window()
            .dispatch_event(WindowEvent::ScaleFactorChanged {
                scale_factor: scale,
            });
        surface.set_size(PhysicalSize::new(width as u32, height as u32));
        for (variant, allowance) in [("block-list", false), ("allowance", true)] {
            let time = index as u64 * 1200 + if allowance { 600 } else { 0 };
            view.set_allowance(allowance);
            advance(time);
            view.invoke_open();
            advance(time);
            advance(time + 300);
            let pixels = draw(&surface, width, height);
            if let Some(path) = &output {
                save_frame(
                    std::path::Path::new(path),
                    &format!("protection-{variant}-{size}.ppm"),
                    width,
                    height,
                    pixels.clone(),
                );
            }
            assert!(view.get_opened());
            let pixel = |x, y| pixels[y * width + x];
            let bottom = (0..height)
                .rev()
                .find(|&y| pixel(width / 2, y) != pixel(0, y))
                .unwrap();
            assert!(bottom <= height - (15.0 * scale) as usize);
            let right = (logical_width as f32 + 478.0_f32.min(logical_width as f32 - 32.0)) / 2.0;
            let footer_y = bottom as f32 / scale - 44.0;
            // Measure the rendered ink across the disabled primary label.
            let left_x = ((right - 193.0) * scale) as usize;
            let right_x = ((right - 24.0) * scale) as usize;
            let y_start = ((footer_y - 10.0) * scale) as usize;
            let y_end = ((footer_y + 10.0) * scale) as usize;
            let ink = |x| (y_start..y_end).any(|y| pixel(x, y).r > 85);
            let first = (left_x..right_x).find(|&x| ink(x)).unwrap();
            let last = (left_x..right_x).rfind(|&x| ink(x)).unwrap();
            assert!(
                (last - first) as f32 / scale > 125.0,
                "the full lock label is visible"
            );

            let click = |x| {
                let position = LogicalPosition::new(x, footer_y);
                for event in [
                    WindowEvent::PointerPressed {
                        position,
                        button: PointerEventButton::Left,
                    },
                    WindowEvent::PointerReleased {
                        position,
                        button: PointerEventButton::Left,
                    },
                ] {
                    view.window().dispatch_event(event);
                }
            };
            if size == "constrained" {
                view.window().dispatch_event(WindowEvent::PointerScrolled {
                    position: LogicalPosition::new(logical_width as f32 / 2.0, 130.0),
                    delta_x: 0.0,
                    delta_y: -600.0,
                });
                advance(time + 320);
                let scrolled = draw(&surface, width, height);
                let footer = y_start * width..y_end * width;
                assert_eq!(
                    pixels[footer.clone()],
                    scrolled[footer],
                    "scrolling the form leaves the footer fixed"
                );
                assert_ne!(pixels, scrolled, "the constrained form scrolls");
            }
            click(right - 110.0);
            assert!(
                view.get_opened(),
                "indefinite protection needs an unlock method"
            );
            click(right - 250.0);
            assert!(!view.get_opened(), "Cancel is reachable without scrolling");
        }
    }
}

#[test]
fn page_entry_motion_restarts_only_on_navigation_and_excludes_overview() {
    use super::WebsitesWindow;

    let (_, tick) = setup();
    let view = WebsitesWindow::new().unwrap();
    view.set_page(3);
    view.show().unwrap();

    let assert_progress = |progress: f32| {
        assert!((view.get_page_entry_opacity() - progress).abs() < 0.001);
        assert!((view.get_page_entry_offset() - 9.0 * (1.0 - progress)).abs() < 0.001);
    };
    let advance = |ms| {
        tick(ms);
        tick(ms);
    };

    advance(0);
    assert_progress(1.0);
    view.invoke_navigate_page(0);
    advance(0);
    assert_progress(0.0);
    advance(50);
    let intermediate = view.get_page_entry_opacity();
    assert!((0.50..0.75).contains(&intermediate));
    assert_progress(intermediate);
    view.invoke_navigate_page(0);
    view.set_status("Updated".into());
    advance(50);
    assert_progress(intermediate);

    view.invoke_navigate_page(5);
    advance(50);
    assert_progress(0.0);
    advance(249);
    assert!((0.9..1.0).contains(&view.get_page_entry_opacity()));
    advance(300);
    assert_progress(1.0);

    for (ms, page) in [(300, 6), (350, 2), (400, 4)] {
        view.invoke_navigate_page(page);
        advance(ms);
        assert_progress(0.0);
    }
    advance(450);
    assert!((0.50..0.75).contains(&view.get_page_entry_opacity()));
    view.invoke_navigate_page(3);
    advance(450);
    assert!(view.get_dashboard_visible());
    assert_progress(1.0);
    view.invoke_navigate_page(1);
    advance(450);
    assert_progress(0.0);
    advance(500);
    let block_lists_progress = view.get_page_entry_opacity();
    assert!((0.50..0.75).contains(&block_lists_progress));
    view.invoke_toggle_list("fixture".into());
    view.invoke_refresh();
    view.set_protection_dialog(1);
    view.set_protection_dialog(0);
    advance(500);
    assert_progress(block_lists_progress);

    view.invoke_navigate_page(2);
    advance(500);
    assert_progress(0.0);
    let theme = view.global::<Theme>();
    theme.set_reduced_motion(true);
    advance(525);
    assert_progress(1.0);
    view.invoke_navigate_page(4);
    advance(525);
    assert_progress(1.0);
    theme.set_reduced_motion(false);
    advance(525);
    assert_progress(1.0);
}

#[test]
fn visuals_retarget_and_stop_without_idle_timers() {
    let (_, tick) = setup();
    let view = VisualTestWindow::new().unwrap();
    view.show().unwrap();
    tick(0);
    tick(0);
    assert_eq!(view.get_pill_position(), 0.0);
    assert_eq!(view.get_thumb_position(), 0.0);
    assert!(slint::platform::duration_until_next_timer_update().is_none());

    view.set_selected(2);
    view.set_checked(true);
    tick(0);
    let _ = (view.get_pill_position(), view.get_thumb_position());
    tick(75);
    let halfway = view.get_pill_position();
    assert!(
        (1.15..2.0).contains(&halfway),
        "ease-out advances past halfway"
    );
    tick(150);
    assert_eq!(view.get_pill_position(), 2.0);
    assert!((0.0..1.0).contains(&view.get_thumb_position()));
    assert!(view.get_thumb_position() > 0.0);

    view.set_selected(0);
    view.set_checked(false);
    let _ = (view.get_pill_position(), view.get_thumb_position());
    tick(225);
    let in_flight = view.get_pill_position();
    assert!((0.0..1.0).contains(&in_flight));
    view.set_selected(1);
    assert!((view.get_pill_position() - in_flight).abs() < 0.01);
    tick(275);
    assert!((in_flight..1.0).contains(&view.get_pill_position()));
    tick(375);
    assert_eq!(view.get_pill_position(), 1.0);
    tick(376);
    assert_eq!(view.get_thumb_position(), 0.0);

    view.invoke_celebrate();
    tick(380);
    assert!(view.get_celebrating());
    tick(1000);
    view.invoke_celebrate();
    tick(1655);
    assert!(
        !view.get_celebrating(),
        "a second request cannot extend the burst"
    );
    assert!(slint::platform::duration_until_next_timer_update().is_none());

    view.invoke_celebrate();
    tick(1655);
    view.global::<Theme>().set_reduced_motion(true);
    view.set_selected(2);
    view.set_checked(true);
    tick(1656);
    assert_eq!(view.get_pill_position(), 2.0);
    assert_eq!(view.get_thumb_position(), 1.0);
    assert!(!view.get_celebrating());
    view.invoke_celebrate();
    assert!(!view.get_celebrating());

    view.global::<Theme>().set_reduced_motion(false);
    view.invoke_celebrate();
    tick(1680);
    assert!(view.get_celebrating());
    view.global::<Theme>().set_visuals_visible(false);
    tick(1681);
    assert!(!view.get_celebrating());
    drop(view);
    tick(3000);
    assert!(slint::platform::duration_until_next_timer_update().is_none());
}

#[test]
fn hold_fill_is_full_height_clipped_and_clears_on_release() {
    let (surface, tick) = setup();
    let view = HoldActionTestWindow::new().unwrap();
    view.show().unwrap();
    surface.set_size(PhysicalSize::new(200, 100));
    let position = LogicalPosition::new(50.0, 30.0);
    tick(0);
    view.window().dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    tick(0);
    let pressed = draw(&surface, 200, 100);

    for ms in (50..=750).step_by(50) {
        tick(ms);
    }
    let holding = draw(&surface, 200, 100);
    let pixel = |x: usize, y: usize| y * 200 + x;
    let fill = Rgb8Pixel {
        r: 0x96,
        g: 0x3b,
        b: 0x50,
    };
    let bottom = 10 + view.global::<Theme>().get_control_height() as usize;
    for y in [13, (10 + bottom) / 2, bottom - 4] {
        assert_eq!(holding[pixel(25, y)], fill);
        assert_eq!(holding[pixel(150, y)], pressed[pixel(150, y)]);
    }
    assert_eq!(holding[pixel(10, 10)], pressed[pixel(10, 10)]);
    assert_eq!(view.get_completions(), 0);

    view.window().dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
    tick(750);
    let released = draw(&surface, 200, 100);
    assert_ne!(released[pixel(25, 30)], fill);
    assert!(slint::platform::duration_until_next_timer_update().is_none());
}

#[test]
fn confetti_spreads_across_the_content_then_leaves_no_redraw() {
    let (surface, tick) = setup();
    let view = VisualTestWindow::new().unwrap();
    view.show().unwrap();
    surface.set_size(PhysicalSize::new(600, 300));
    tick(0);
    let idle = draw(&surface, 600, 300);
    view.invoke_celebrate();
    tick(0);
    let preview = std::env::var_os("FOCUSER_DASHBOARD_PREVIEW");
    for ms in (16..1249).step_by(16) {
        tick(ms);
        if preview.is_some() && ms % 64 == 16 {
            save_frame(
                std::path::Path::new(preview.as_ref().unwrap()),
                &format!("confetti-{ms:04}ms.ppm"),
                600,
                300,
                draw(&surface, 600, 300),
            );
        }
        if ms == 800 {
            break;
        }
    }
    let burst = draw(&surface, 600, 300);
    let changed: Vec<_> = idle
        .iter()
        .zip(&burst)
        .enumerate()
        .filter_map(|(i, (a, b))| (a != b).then_some((i % 600, i / 600)))
        .collect();
    let (min_x, max_x) = (
        changed.iter().map(|&(x, _)| x).min().unwrap(),
        changed.iter().map(|&(x, _)| x).max().unwrap(),
    );
    let (min_y, max_y) = (
        changed.iter().map(|&(_, y)| y).min().unwrap(),
        changed.iter().map(|&(_, y)| y).max().unwrap(),
    );
    assert!(
        max_x - min_x >= 360 && max_y - min_y >= 75,
        "burst bounds x={min_x}..{max_x}, y={min_y}..{max_y}"
    );
    assert!(
        changed.len() > 1000,
        "particles must visibly cover the content"
    );

    if let Some(dir) = preview {
        for ms in (816..1249).step_by(64) {
            tick(ms);
            save_frame(
                std::path::Path::new(&dir),
                &format!("confetti-{ms:04}ms.ppm"),
                600,
                300,
                draw(&surface, 600, 300),
            );
        }
    }
    tick(1266);
    assert_eq!(draw(&surface, 600, 300), idle);
    tick(2000);
    assert!(!surface.draw_if_needed(|_| panic!("idle confetti requested a redraw")));

    let theme = view.global::<Theme>();
    theme.set_reduced_motion(true);
    view.invoke_celebrate();
    assert!(!view.get_celebrating());
    theme.set_reduced_motion(false);
    view.invoke_celebrate();
    assert!(view.get_celebrating());
    theme.set_visuals_visible(false);
    tick(2016);
    assert!(!view.get_celebrating());
    assert!(slint::platform::duration_until_next_timer_update().is_none());
}

#[test]
fn sidebar_labels_have_contrast_over_bright_acrylic() {
    use slint::{Brush, Color};

    let _ = setup();
    let view = VisualTestWindow::new().unwrap();
    let theme = view.global::<Theme>();
    // White accent and backdrop maximize each background channel.
    theme.set_accent(Color::from_rgb_u8(255, 255, 255));
    theme.set_desktop_acrylic(true);
    let Brush::LinearGradient(gradient) = theme.get_sidebar_glass() else {
        panic!("expected a sidebar gradient");
    };
    let rgb =
        |color: Color| [color.red(), color.green(), color.blue()].map(|v| f64::from(v) / 255.0);
    let luminance = |rgb: [f64; 3]| {
        let [r, g, b] = rgb.map(|v| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        });
        0.2126 * r + 0.7152 * g + 0.0722 * b
    };
    let hover = theme.get_hover();
    let hover_alpha = f64::from(hover.alpha()) / 255.0;
    let [hover_r, hover_g, hover_b] = rgb(hover);
    for stop in gradient.stops() {
        let alpha = f64::from(stop.color.alpha()) / 255.0;
        let [r, g, b] = rgb(stop.color).map(|v| v * alpha + 1.0 - alpha);
        let background = [
            r * (1.0 - hover_alpha) + hover_r * hover_alpha,
            g * (1.0 - hover_alpha) + hover_g * hover_alpha,
            b * (1.0 - hover_alpha) + hover_b * hover_alpha,
        ];
        let contrast =
            (luminance(rgb(theme.get_sidebar_ink())) + 0.05) / (luminance(background) + 0.05);
        assert!(contrast >= 4.5, "sidebar label contrast: {contrast:.2}");
    }
}

#[test]
fn dropdown_measures_long_labels_at_windows_scale_factors() {
    use super::DropdownTestWindow;
    let (surface, tick) = setup();
    let view = DropdownTestWindow::new().unwrap();
    view.global::<Theme>().set_reduced_motion(true);
    view.set_labels(slint::ModelRc::new(slint::VecModel::from(vec![
        "Executable name".into(),
        "Full executable path".into(),
        "Window title contains".into(),
        "Executable folder and subfolders".into(),
    ])));
    view.show().unwrap();
    for (step, scale_factor) in [1.0_f32, 1.25, 1.5, 2.0].into_iter().enumerate() {
        view.window()
            .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
        let width = (360.0 * scale_factor) as usize;
        let height = (280.0 * scale_factor) as usize;
        surface.set_size(PhysicalSize::new(width as u32, height as u32));
        tick((step * 50) as u64);
        let popup_width = view.get_popup_width();
        assert!((170.0..=344.0).contains(&popup_width) && popup_width > 200.0);
        view.invoke_open_picker();
        assert!(view.get_popup_open());
        let pixels = draw(&surface, width, height);
        if let Some(directory) = std::env::var_os("FOCUSER_DASHBOARD_PREVIEW") {
            save_frame(
                std::path::Path::new(&directory),
                &format!("dropdown-open-360-{}.ppm", (scale_factor * 100.0) as u32),
                width,
                height,
                pixels,
            );
        }
        view.invoke_close_picker();
        assert!(!view.get_popup_open());
    }
}

#[test]
fn dropdown_cascades_with_pointer_keys_and_window_edges() {
    use super::DropdownTestWindow;
    use slint::platform::Key;

    let (surface, tick) = setup();
    let view = DropdownTestWindow::new().unwrap();
    view.set_labels(slint::ModelRc::new(slint::VecModel::from(vec![
        "Website".into(),
        "Executable name".into(),
        "Full executable path".into(),
        "Window title contains".into(),
        "Executable folder".into(),
    ])));
    view.set_branch_index(1);
    view.set_list_index(0);
    view.global::<Theme>().set_reduced_motion(true);
    view.show().unwrap();
    surface.set_size(PhysicalSize::new(640, 320));
    tick(0);

    let click = |x, y| {
        let position = LogicalPosition::new(x, y);
        view.window().dispatch_event(WindowEvent::PointerPressed {
            position,
            button: PointerEventButton::Left,
        });
        view.window().dispatch_event(WindowEvent::PointerReleased {
            position,
            button: PointerEventButton::Left,
        });
    };
    let hover = |x, y| {
        view.window().dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(x, y),
        });
    };
    let key = |text: Key| {
        view.window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.into() });
    };

    click(30., 32.);
    assert!(view.get_popup_open());
    assert!(!view.get_submenu_open());
    hover(30., 120.);
    tick(1);
    assert!(view.get_submenu_open());
    assert!(!view.get_submenu_opens_left());
    if let Some(directory) = std::env::var_os("FOCUSER_DASHBOARD_PREVIEW") {
        save_frame(
            std::path::Path::new(&directory),
            "dropdown-cascade-640.ppm",
            640,
            320,
            draw(&surface, 640, 320),
        );
    }
    hover(204., 154.);
    click(204., 154.);
    assert_eq!(view.get_current_index(), 2);
    assert_eq!(view.get_selections(), 1);
    assert!(!view.get_popup_open());

    key(Key::Return);
    assert!(view.get_popup_open());
    key(Key::RightArrow);
    assert!(view.get_submenu_open());
    key(Key::DownArrow);
    key(Key::Return);
    assert_eq!(view.get_current_index(), 3);
    assert!(!view.get_popup_open());

    view.invoke_open_picker();
    key(Key::RightArrow);
    key(Key::Escape);
    assert!(!view.get_submenu_open());
    assert!(view.get_popup_open());
    key(Key::Escape);
    assert!(!view.get_popup_open());

    view.set_picker_x(450.);
    tick(2);
    click(480., 32.);
    click(480., 120.);
    assert!(view.get_submenu_open());
    assert!(view.get_submenu_opens_left());
    click(424., 220.);
    assert_eq!(view.get_current_index(), 4);
    assert!(!view.get_popup_open());

    view.invoke_open_picker();
    hover(480., 120.);
    assert!(view.get_submenu_open());
    click(25., 280.);
    assert!(!view.get_popup_open());
    assert!(!view.get_submenu_open());

    view.invoke_open_picker();
    click(480., 84.);
    assert_eq!(view.get_current_index(), 0);
    assert!(!view.get_popup_open());
    assert!(slint::platform::duration_until_next_timer_update().is_none());
}

#[test]
fn dropdown_safe_triangle_expires_without_leaving_a_timer() {
    use super::DropdownTestWindow;

    let (surface, tick) = setup();
    let view = DropdownTestWindow::new().unwrap();
    view.set_list_index(0);
    view.set_branch_index(1);
    view.set_labels(slint::ModelRc::new(slint::VecModel::from(vec![
        "Website".into(),
        "Executable name".into(),
        "Full executable path".into(),
        "Window title contains".into(),
        "Executable folder".into(),
    ])));
    view.global::<Theme>().set_reduced_motion(true);
    view.show().unwrap();
    surface.set_size(PhysicalSize::new(640, 320));
    tick(0);
    let hover = |x, y| {
        view.window().dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(x, y),
        });
    };
    for (start, picker_x, anchor_x, diagonal_x) in
        [(0, 12.0, 45.0, 155.0), (400, 450.0, 590.0, 475.0)]
    {
        view.set_picker_x(picker_x);
        tick(start);
        view.invoke_open_picker();
        hover(anchor_x, 112.0);
        assert!(view.get_submenu_open());
        hover(diagonal_x, 100.0);
        assert!(view.get_submenu_open());
        tick(start + 1);
        tick(start + 299);
        assert!(view.get_submenu_open());
        tick(start + 305);
        assert!(!view.get_submenu_open());
        view.invoke_close_picker();
        assert!(slint::platform::duration_until_next_timer_update().is_none());
    }
}

#[test]
fn dropdown_crosses_child_padding_in_both_directions() {
    for (picker_x, direction) in [(12.0, 1.0), (450.0, -1.0)] {
        std::thread::spawn(move || {
            let (surface, tick) = setup();
            let view = super::DropdownTestWindow::new().unwrap();
            view.set_list_index(0);
            view.set_branch_index(1);
            view.set_labels(slint::ModelRc::new(slint::VecModel::from(vec![
                "Website".into(),
                "Executable name".into(),
                "Full executable path".into(),
                "Window title contains".into(),
                "Executable folder".into(),
            ])));
            view.global::<Theme>().set_reduced_motion(true);
            view.show().unwrap();
            surface.set_size(PhysicalSize::new(640, 320));
            tick(0);
            view.set_picker_x(picker_x);
            view.invoke_open_picker();
            let seam = if direction > 0.0 {
                picker_x + view.get_popup_width()
            } else {
                picker_x
            };
            for (ms, offset, y) in [
                (1, -50.0, 112.0),
                (60, -20.0, 126.0),
                (120, -2.0, 140.0),
                (180, 2.0, 144.0),
            ] {
                tick(ms);
                view.window().dispatch_event(WindowEvent::PointerMoved {
                    position: LogicalPosition::new(seam + direction * offset, y),
                });
                assert!(
                    view.get_submenu_open(),
                    "direction {direction}, offset {offset}"
                );
            }
            tick(490);
            assert!(view.get_submenu_open(), "child padding cancels grace");
            let position = LogicalPosition::new(25.0, 280.0);
            view.window().dispatch_event(WindowEvent::PointerPressed {
                position,
                button: PointerEventButton::Left,
            });
            assert!(!view.get_popup_open());
        })
        .join()
        .unwrap();
    }
}

#[test]
fn dropdown_animates_and_accepts_keys_before_opening_finishes() {
    use super::DropdownTestWindow;
    use slint::platform::Key;

    let (surface, tick) = setup();
    let view = DropdownTestWindow::new().unwrap();
    view.show().unwrap();
    surface.set_size(PhysicalSize::new(360, 260));
    tick(0);
    let pixels = draw(&surface, 360, 260);
    assert_eq!(
        pixels[0],
        Rgb8Pixel {
            r: 11,
            g: 11,
            b: 17
        }
    );
    assert_eq!(view.get_current_index(), 1);

    view.invoke_open_picker();
    assert!(view.get_popup_open());
    assert_eq!(view.get_popup_progress(), 0.0);
    tick(80);
    if let Some(directory) = std::env::var_os("FOCUSER_DASHBOARD_PREVIEW") {
        view.window().request_redraw();
        save_frame(
            std::path::Path::new(&directory),
            "dropdown-opening-80ms.ppm",
            360,
            260,
            draw(&surface, 360, 260),
        );
    }
    let in_flight = view.get_popup_progress();
    assert!((0.0..1.0).contains(&in_flight));
    view.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::DownArrow.into(),
    });
    assert_eq!(view.get_current_index(), 2);
    assert_eq!(view.get_selections(), 1);
    view.invoke_close_picker();
    assert!(!view.get_popup_open());
    view.invoke_open_picker();
    assert!(view.get_popup_open());
    assert_eq!(view.get_popup_progress(), 0.0);
    tick(126);
    draw(&surface, 360, 260);
    tick(210);
    assert!((0.0..1.0).contains(&view.get_popup_progress()));
    tick(385);
    assert_eq!(view.get_popup_progress(), 1.0);
    assert!(slint::platform::duration_until_next_timer_update().is_none());
    assert!(view.get_popup_open(), "no delayed close survives reopening");
    view.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Escape.into(),
    });
    assert!(!view.get_popup_open());
    view.invoke_open_picker();

    // Dismiss with a click outside and make sure the shared picker can reopen
    // with an external selection without emitting another user selection.
    let outside = LogicalPosition::new(320.0, 220.0);
    view.window().dispatch_event(WindowEvent::PointerPressed {
        position: outside,
        button: PointerEventButton::Left,
    });
    view.window().dispatch_event(WindowEvent::PointerReleased {
        position: outside,
        button: PointerEventButton::Left,
    });
    tick(541);
    assert!(!view.get_popup_open());
    view.set_list_index(0);
    tick(542);
    view.global::<Theme>().set_reduced_motion(true);
    view.invoke_open_picker();
    assert_eq!(view.get_popup_progress(), 1.0);
    assert_eq!(view.get_current_index(), 0);
    assert_eq!(view.get_selections(), 1);
    view.invoke_close_picker();
    tick(543);
    assert!(!view.get_popup_open());
    assert_eq!(view.get_popup_progress(), 0.0);
    let click = |x, y| {
        let position = LogicalPosition::new(x, y);
        view.window().dispatch_event(WindowEvent::PointerPressed {
            position,
            button: PointerEventButton::Left,
        });
        view.window().dispatch_event(WindowEvent::PointerReleased {
            position,
            button: PointerEventButton::Left,
        });
    };
    click(24.0, 32.0);
    assert!(view.get_popup_open());
    click(24.0, 32.0);
    tick(544);
    assert!(
        !view.get_popup_open(),
        "clicking the selector dismisses without reopening"
    );
    click(24.0, 32.0);
    click(30.0, 150.0);
    tick(545);
    assert_eq!(view.get_current_index(), 2);
    assert_eq!(view.get_selections(), 2);
    assert!(!view.get_popup_open());

    view.global::<Theme>().set_reduced_motion(false);
    view.invoke_open_picker();
    view.global::<Theme>().set_visuals_visible(false);
    tick(546);
    assert!(!view.get_popup_open());
    assert!(slint::platform::duration_until_next_timer_update().is_none());
}

#[test]
fn dropdown_dismissal_releases_pointer_and_restores_keyboard_focus() {
    use super::DropdownTestWindow;
    use slint::platform::Key;

    let (surface, tick) = setup();
    let view = DropdownTestWindow::new().unwrap();
    view.set_labels(slint::ModelRc::new(slint::VecModel::from(vec![
        "Website".into(),
        "Executable name".into(),
        "Full executable path".into(),
        "Window title contains".into(),
        "Executable folder".into(),
    ])));
    view.set_branch_index(1);
    view.show().unwrap();
    surface.set_size(PhysicalSize::new(640, 320));
    let key = |text: Key| {
        view.window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.into() });
    };
    let click = |x, y| {
        let position = LogicalPosition::new(x, y);
        view.window().dispatch_event(WindowEvent::PointerPressed {
            position,
            button: PointerEventButton::Left,
        });
        view.window().dispatch_event(WindowEvent::PointerReleased {
            position,
            button: PointerEventButton::Left,
        });
    };

    for (i, picker_x, click_x, reduced) in [
        (0, 12.0, 204.0, false),
        (1, 450.0, 424.0, false),
        (2, 450.0, 424.0, true),
    ] {
        let start = i * 1_000;
        view.set_picker_x(picker_x);
        view.global::<Theme>().set_reduced_motion(reduced);
        tick(start);
        view.invoke_open_picker();
        key(Key::RightArrow);
        tick(start + 300);
        assert!(view.get_submenu_open());
        key(Key::Escape);
        assert!(!view.get_submenu_open());
        assert!(view.get_popup_open());
        key(Key::Escape);
        assert!(!view.get_popup_open());
        key(Key::Return);
        assert!(
            view.get_popup_open(),
            "the selector regained keyboard focus"
        );
        key(Key::Escape);

        // No clock advance: this lands within the old popup's submenu bounds.
        click(click_x, 154.0);
        assert_eq!(view.get_other_activations(), i as i32 * 2 + 1);
        key(Key::Space);
        assert_eq!(view.get_other_activations(), i as i32 * 2 + 2);
        assert!(!view.get_popup_open());
        assert_eq!(view.get_selections(), 0);
    }
}

#[test]
fn dropdown_window_shutdown_cancels_pending_submenu_grace() {
    use super::DropdownTestWindow;

    let (surface, tick) = setup();
    let view = DropdownTestWindow::new().unwrap();
    view.set_labels(slint::ModelRc::new(slint::VecModel::from(vec![
        "Website".into(),
        "Executable name".into(),
        "Full executable path".into(),
        "Window title contains".into(),
        "Executable folder".into(),
    ])));
    view.set_branch_index(1);
    view.show().unwrap();
    surface.set_size(PhysicalSize::new(640, 320));
    let weak = view.as_weak();
    view.window().on_close_requested(move || {
        if let Some(view) = weak.upgrade() {
            view.global::<Theme>().set_visuals_visible(false);
        }
        slint::CloseRequestResponse::HideWindow
    });
    tick(0);
    view.invoke_open_picker();
    tick(251);
    let hover = |x, y| {
        view.window().dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(x, y),
        });
    };
    hover(45., 112.);
    hover(155., 100.);
    tick(252);
    assert!(view.get_submenu_open());
    assert!(slint::platform::duration_until_next_timer_update().is_some());
    view.window().dispatch_event(WindowEvent::CloseRequested);
    tick(253);
    assert!(!view.window().is_visible());
    assert!(!view.get_popup_open());
    assert!(!view.get_submenu_open());
    assert!(slint::platform::duration_until_next_timer_update().is_none());
    view.invoke_open_picker();
    assert!(
        !view.get_popup_open(),
        "hidden window cannot recreate a popup"
    );
    drop(view);
    tick(600);
    assert!(slint::platform::duration_until_next_timer_update().is_none());
}

#[test]
fn block_list_shortcuts_and_override_share_the_row_when_space_allows() {
    let (surface, tick) = setup();
    let view = super::ListCardLayoutTestWindow::new().unwrap();
    view.show().unwrap();

    let directory = std::env::var_os("FOCUSER_DASHBOARD_PREVIEW");
    for (index, (width, scale_factor)) in [(1220, 1.0), (1920, 1.0), (760, 1.5), (430, 1.0)]
        .into_iter()
        .enumerate()
    {
        view.window()
            .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
        let physical_width = (width as f32 * scale_factor) as u32;
        let logical_height = if width >= 1200 { 148.0 } else { 320.0 };
        let physical_height = (logical_height * scale_factor) as u32;
        surface.set_size(PhysicalSize::new(physical_width, physical_height));
        tick(index as u64);
        view.window().request_redraw();
        if let Some(directory) = &directory {
            save_frame(
                std::path::Path::new(directory),
                &format!(
                    "block-list-long-name-{width}-{}.ppm",
                    (scale_factor * 100.0) as u32
                ),
                physical_width as usize,
                physical_height as usize,
                draw(&surface, physical_width as usize, physical_height as usize),
            );
        }
        assert_eq!(view.get_card_width(), width.min(1440) as f32);
        assert_eq!(view.get_count_gap(), 8.0);
        assert_eq!(view.get_count_left_offset(), 0.0);
        assert!(view.get_count_row_bottom() > 0.0);
        if width >= 760 {
            assert_eq!(view.get_override_row_offset(), 0.0);
        } else {
            assert!(view.get_count_row_bottom() > 0.0);
            assert!(view.get_override_row_offset() >= view.get_count_row_bottom() + 8.0);
        }
    }
}

#[test]
fn allowance_card_wraps_controls_as_a_group() {
    let (surface, tick) = setup();
    let view = super::AllowanceCardLayoutTestWindow::new().unwrap();
    view.show().unwrap();
    let directory = std::env::var_os("FOCUSER_DASHBOARD_PREVIEW");
    for (index, (width, scale_factor)) in [(1100, 1.0), (560, 1.0), (560, 1.5)]
        .into_iter()
        .enumerate()
    {
        view.window()
            .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
        let physical_width = (width as f32 * scale_factor) as u32;
        let physical_height = (320.0 * scale_factor) as u32;
        surface.set_size(PhysicalSize::new(physical_width, physical_height));
        tick(index as u64);
        view.window().request_redraw();
        if let Some(directory) = &directory {
            save_frame(
                std::path::Path::new(directory),
                &format!(
                    "allowance-card-{width}-{}.ppm",
                    (scale_factor * 100.0) as u32
                ),
                physical_width as usize,
                physical_height as usize,
                draw(&surface, physical_width as usize, physical_height as usize),
            );
        }
        if width == 1100 {
            assert_eq!(view.get_controls_offset(), 0.0);
        } else {
            assert!(view.get_controls_offset() > 40.0);
        }
    }
}

#[test]
fn dashboard_card_previews_cover_lock_states_and_ranked_columns() {
    use super::{DashboardLayoutTestWindow, DashboardRank, DashboardStat};
    use slint::{ModelRc, VecModel};

    let (surface, tick) = setup();
    let view = DashboardLayoutTestWindow::new().unwrap();
    view.global::<Theme>().set_reduced_motion(true);
    view.global::<Theme>().set_desktop_acrylic(true);
    view.set_ranking(ModelRc::new(VecModel::from(
        [
            (
                "very-long-website-name-that-needs-to-truncate.example",
                "123456",
                "3h 21m",
                false,
                1.0,
            ),
            (
                "Long application executable name for dashboard alignment.exe",
                "45678",
                "52m 31s",
                true,
                0.37,
            ),
            ("editor.exe", "9", "9s", true, 0.000073),
            ("example.net", "0", "0s", false, 0.0),
        ]
        .into_iter()
        .enumerate()
        .map(
            |(index, (name, attempts, recorded, application, share))| DashboardRank {
                rank: (if index == 3 { 10 } else { index + 1 }).to_string().into(),
                name: name.into(),
                attempts: attempts.into(),
                recorded: recorded.into(),
                application,
                share,
            },
        )
        .collect::<Vec<_>>(),
    )));
    view.show().unwrap();
    for (index, (width, scale, locked, light)) in [
        (1200, 1.0, false, false),
        (1200, 1.0, true, true),
        (760, 1.5, false, true),
        (760, 1.5, true, false),
    ]
    .into_iter()
    .enumerate()
    {
        view.set_locked(locked);
        view.set_light_backdrop(light);
        view.set_stats(ModelRc::new(VecModel::from(
            [
                ("Blocked today", "4", ""),
                ("Active lists", "2", ""),
                ("Rules", "23", ""),
                (
                    "Protected lists",
                    if locked { "1" } else { "0" },
                    if locked {
                        "Next unlock in 32s"
                    } else {
                        "No lists locked"
                    },
                ),
            ]
            .map(|(label, value, hint)| DashboardStat {
                label: label.into(),
                value: value.into(),
                hint: hint.into(),
            })
            .to_vec(),
        )));
        view.window()
            .dispatch_event(WindowEvent::ScaleFactorChanged {
                scale_factor: scale,
            });
        let physical_width = (width as f32 * scale) as u32;
        let physical_height = (1000.0 * scale) as u32;
        surface.set_size(PhysicalSize::new(physical_width, physical_height));
        tick(index as u64);
        view.window().request_redraw();
        if let Some(directory) = std::env::var_os("FOCUSER_DASHBOARD_PREVIEW") {
            save_frame(
                std::path::Path::new(&directory),
                &format!("dashboard-cards-{index}.ppm"),
                physical_width as usize,
                physical_height as usize,
                draw(&surface, physical_width as usize, physical_height as usize),
            );
        }
        assert_eq!(view.get_ranking_offset() > 0.0, width == 760);
    }
}

#[test]
fn statistics_panel_stacks_ranking_at_narrow_widths() {
    let (surface, tick) = setup();
    let view = super::DashboardLayoutTestWindow::new().unwrap();
    view.show().unwrap();
    surface.set_size(PhysicalSize::new(1100, 800));
    tick(0);
    assert_eq!(view.get_ranking_offset(), 0.0);
    surface.set_size(PhysicalSize::new(640, 800));
    tick(1);
    assert!(view.get_ranking_offset() > 200.0);
}

#[test]
fn chart_line_trace_completes_and_replays_only_on_request() {
    let (_, tick) = setup();
    let view = super::LineTraceTestWindow::new().unwrap();
    view.show().unwrap();
    tick(0);
    let _ = view.get_progress();
    tick(450);
    assert!(view.get_progress() > 0.0 && view.get_progress() < 1.0);
    tick(901);
    assert_eq!(view.get_progress(), 1.0);
    tick(1500);
    assert_eq!(view.get_progress(), 1.0);

    view.set_replay(1);
    tick(1501);
    assert!(view.get_progress() < 1.0);
    view.global::<super::Theme>().set_reduced_motion(true);
    assert_eq!(view.get_progress(), 1.0);
}

// Both fixtures have an empty canvas behind their full-window scrim.
fn modal_vertical_bounds(frame: &[Rgb8Pixel], width: usize, scale: f32) -> (f32, f32) {
    let mut panel_rows = frame
        .chunks_exact(width)
        .enumerate()
        .filter(|(_, row)| row[width / 2] != frame[0]);
    let top = panel_rows.next().expect("visible modal").0;
    let bottom = panel_rows.next_back().expect("visible modal bottom").0 + 1;
    (top as f32 / scale, bottom as f32 / scale)
}

#[test]
fn dashboard_preview_override_footer_stays_visible_at_scaled_sizes() {
    use slint::platform::Key;
    let (surface, tick) = setup();
    let view = super::OverrideFooterTestWindow::new().unwrap();
    view.global::<Theme>().set_reduced_motion(true);
    view.show().unwrap();
    for (index, (w, h, scale_factor)) in [
        (800, 540, 1.0_f32),
        (1600, 900, 1.0),
        (420, 270, 1.0),
        (420, 270, 1.25),
        (420, 270, 1.5),
        (420, 270, 2.0),
    ]
    .into_iter()
    .enumerate()
    {
        view.window()
            .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
        let width = (w as f32 * scale_factor) as usize;
        let height = (h as f32 * scale_factor) as usize;
        surface.set_size(PhysicalSize::new(width as u32, height as u32));
        view.set_long_content(h == 270);
        view.invoke_open();
        tick(index as u64 * 100);
        let before = draw(&surface, width, height);
        let save_preview = |suffix, pixels| {
            if let Some(directory) = std::env::var_os("FOCUSER_DASHBOARD_PREVIEW") {
                save_frame(
                    std::path::Path::new(&directory),
                    &format!(
                        "override-footer-{w}-{}-{suffix}.ppm",
                        (scale_factor * 100.0) as u32
                    ),
                    width,
                    height,
                    pixels,
                );
            }
        };
        save_preview("initial", before.clone());
        assert!(view.get_opened());

        view.window().dispatch_event(WindowEvent::PointerScrolled {
            position: LogicalPosition::new((w / 2) as f32, (h / 2) as f32),
            delta_x: 0.0,
            delta_y: -600.0,
        });
        tick(index as u64 * 100 + 2);
        view.window().request_redraw();
        let after = draw(&surface, width, height);
        save_preview("scrolled", after.clone());
        let theme = view.global::<Theme>();
        let padding = theme.get_page_inset();
        let footer_height = theme.get_control_height();
        // Compare the entire fixed footer, including both button edges.
        let (top_edge, bottom_edge) = modal_vertical_bounds(&before, width, scale_factor);
        let panel_height = bottom_edge - top_edge;
        assert!(panel_height <= h as f32 - 31.0);
        if h > 270 {
            assert!(panel_height < 420.0);
        }
        let bottom_y = bottom_edge - padding;
        let bottom = (bottom_y * scale_factor).round() as usize;
        let top = ((bottom_y - footer_height) * scale_factor).round() as usize;
        assert_eq!(
            &before[top * width..bottom * width],
            &after[top * width..bottom * width]
        );
        if h == 270 {
            assert_ne!(
                &before[..top * width],
                &after[..top * width],
                "the form scrolls"
            );
        }

        let right = (w + (w - 32).min(478)) as f32 / 2.0 - padding;
        let click_footer = |inset| {
            let position = LogicalPosition::new(right - inset, bottom_y - footer_height / 2.0);
            view.window().dispatch_event(WindowEvent::PointerPressed {
                position,
                button: PointerEventButton::Left,
            });
            view.window().dispatch_event(WindowEvent::PointerReleased {
                position,
                button: PointerEventButton::Left,
            });
        };
        click_footer(25.0);
        assert!(!view.get_opened(), "Save must be clickable after scrolling");
        assert_eq!(view.get_saves(), index as i32 + 1);
        view.invoke_open();
        tick(index as u64 * 100 + 3);
        click_footer(85.0);
        assert!(!view.get_opened(), "Cancel must be clickable");
        assert_eq!(view.get_saves(), index as i32 + 1);
        view.invoke_open();
        for key in [Key::Tab, Key::Tab, Key::Escape] {
            view.window()
                .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
        }
        assert!(!view.get_opened());
    }
}

#[test]
fn create_list_actions_fit_a_content_sized_modal() {
    let (surface, tick) = setup();
    let view = super::CreateListModalTestWindow::new().unwrap();
    view.global::<Theme>().set_reduced_motion(true);
    view.show().unwrap();
    for (index, (w, h)) in [(800, 540), (420, 270), (1600, 900)]
        .into_iter()
        .enumerate()
    {
        surface.set_size(PhysicalSize::new(w, h));
        view.invoke_open();
        tick(index as u64 * 100);
        let frame = draw(&surface, w as usize, h as usize);
        if let Some(dir) = std::env::var_os("FOCUSER_DASHBOARD_PREVIEW") {
            save_frame(
                std::path::Path::new(&dir),
                &format!("create-list-{w}.ppm"),
                w as usize,
                h as usize,
                frame.clone(),
            );
        }
        let (top, bottom) = modal_vertical_bounds(&frame, w as usize, 1.0);
        let panel = bottom - top;
        assert!((130.0..200.0).contains(&panel), "panel height {panel}");
        let right = (w + (w - 32).min(478)) as f32 / 2.0 - 24.0;
        let y = bottom - 44.0;
        for (inset, created) in [(105.0, false), (35.0, true)] {
            let position = LogicalPosition::new(right - inset, y);
            view.window().dispatch_event(WindowEvent::PointerPressed {
                position,
                button: PointerEventButton::Left,
            });
            view.window().dispatch_event(WindowEvent::PointerReleased {
                position,
                button: PointerEventButton::Left,
            });
            assert!(!view.get_opened());
            assert_eq!(view.get_creates(), index as i32 + i32::from(created));
            if !created {
                view.invoke_open();
            }
        }
    }
}
