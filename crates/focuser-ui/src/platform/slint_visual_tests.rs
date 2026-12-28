use super::{Theme, VisualTestWindow};
use slint::{
    ComponentHandle, PlatformError,
    platform::{
        Platform, WindowAdapter, software_renderer::MinimalSoftwareWindow,
        update_timers_and_animations,
    },
};
use std::{cell::Cell, rc::Rc, time::Duration};

struct Clock(Rc<Cell<Duration>>);

impl Platform for Clock {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(MinimalSoftwareWindow::new(Default::default()))
    }

    fn duration_since_start(&self) -> Duration {
        self.0.get()
    }
}

#[test]
fn visuals_retarget_and_stop_without_idle_timers() {
    let now = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(Clock(now.clone()))).unwrap();
    let view = VisualTestWindow::new().unwrap();
    view.show().unwrap();
    let tick = |ms| {
        now.set(Duration::from_millis(ms));
        update_timers_and_animations();
    };
    tick(0);
    tick(0);
    assert_eq!(view.get_pill_position(), 0.0);
    assert_eq!(view.get_thumb_position(), 0.0);
    assert!(slint::platform::duration_until_next_timer_update().is_none());

    view.set_selected(2);
    view.set_checked(true);
    tick(0);
    let _ = (view.get_pill_position(), view.get_thumb_position());
    tick(100);
    assert!((0.0..2.0).contains(&view.get_pill_position()));
    assert!((0.0..1.0).contains(&view.get_thumb_position()));
    assert!(view.get_thumb_position() > 0.0);
    assert!(view.get_pill_position() > 0.0);
    view.set_selected(1);
    view.set_checked(false);
    let _ = (view.get_pill_position(), view.get_thumb_position());
    tick(350);
    assert_eq!(view.get_pill_position(), 1.0);
    assert_eq!(view.get_thumb_position(), 0.0);

    view.invoke_celebrate();
    tick(375);
    assert!(view.get_celebrating());
    tick(1000);
    view.invoke_celebrate();
    tick(1625);
    assert!(
        !view.get_celebrating(),
        "a second request cannot extend the burst"
    );
    assert!(slint::platform::duration_until_next_timer_update().is_none());

    view.invoke_celebrate();
    tick(1650);
    view.global::<Theme>().set_reduced_motion(true);
    view.set_selected(2);
    view.set_checked(true);
    tick(1651);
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
