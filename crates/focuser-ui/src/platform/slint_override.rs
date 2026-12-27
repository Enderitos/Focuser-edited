//! The modern challenge uses the same typed requests as the classic dialog.
use std::{cell::RefCell, sync::Arc};

use focuser_common::types::EntityId;
use slint::{ComponentHandle, ModelRc, SharedString, StyledText, VecModel};

use super::{OverrideDialog, OverrideStage};
use crate::platform::slint_backend::{Backend, Override, OverrideResult, Request};

#[derive(Default)]
struct Challenge {
    url: String,
    list_id: EntityId,
    ticket: Option<EntityId>,
}

pub(super) fn set_sites(view: &OverrideDialog, sites: Vec<String>, preselect: bool) {
    if view.get_value() == view.get_suggested_site() || view.get_value().trim().is_empty() {
        let suggestion = if preselect {
            sites.first().map_or("", String::as_str)
        } else {
            ""
        };
        if view.get_value().as_str() != suggestion {
            view.set_error(Default::default());
        }
        view.set_value(suggestion.into());
        view.set_suggested_site(suggestion.into());
    }
    let selected = sites
        .iter()
        .position(|site| site == view.get_value().as_str());
    view.set_sites(ModelRc::new(VecModel::from(
        sites
            .into_iter()
            .map(SharedString::from)
            .collect::<Vec<_>>(),
    )));
    view.set_recent_site_index(selected.map_or(-1, |index| index as i32));
}

pub(super) fn bind(view: &OverrideDialog, state: Arc<Backend>) {
    let challenge = RefCell::new(Challenge::default());
    let weak = view.as_weak();
    view.on_submit(move || {
        if let Some(view) = weak.upgrade() {
            submit(&view, &state, &mut challenge.borrow_mut());
        }
    });
    let weak = view.as_weak();
    view.on_edited(move |typed| {
        if let Some(view) = weak.upgrade()
            && view.get_stage() == OverrideStage::Answer
        {
            highlight(&view, typed.as_str());
        }
    });
}

fn submit(view: &OverrideDialog, state: &Backend, challenge: &mut Challenge) {
    let value = view.get_value().to_string();
    let request = match view.get_stage() {
        OverrideStage::Site => {
            let site = value.trim();
            if site.is_empty() {
                view.set_error("Enter a website address.".into());
                return;
            }
            challenge.url = if site.contains("://") {
                site.into()
            } else {
                format!("https://{site}")
            };
            Override::Question {
                url: challenge.url.clone(),
            }
        }
        OverrideStage::Answer => Override::Answer {
            url: challenge.url.clone(),
            list_id: challenge.list_id,
            answer: value,
        },
        OverrideStage::Duration => {
            let Some(ticket) = challenge.ticket else {
                return;
            };
            Override::Grant {
                url: challenge.url.clone(),
                list_id: challenge.list_id,
                ticket,
                minutes: value,
            }
        }
    };
    match state.call(Request::Override(request)) {
        Ok(OverrideResult::Question {
            list_id,
            list_name,
            question,
        }) => {
            challenge.list_id = list_id;
            challenge.ticket = None;
            view.set_scope(format!("{} · {}", challenge.url, list_name).into());
            view.set_prompt_label(question.into());
            highlight(view, "");
            advance(view, OverrideStage::Answer);
        }
        Ok(OverrideResult::Verified { ticket }) => {
            challenge.ticket = Some(ticket);
            advance(view, OverrideStage::Duration);
            view.set_prompt(Default::default());
            view.set_prompt_label(Default::default());
        }
        Ok(OverrideResult::Granted) => {
            challenge.ticket = None;
            view.invoke_dismiss();
        }
        Ok(OverrideResult::IncorrectAnswer) => view.set_error("That answer does not match.".into()),
        Ok(OverrideResult::InvalidDuration) => {
            view.set_error("Enter a positive whole number of minutes.".into());
        }
        Ok(OverrideResult::AlreadyActive {
            hostname,
            expires_at_ms,
            still_blocked,
        }) => {
            let seconds = expires_at_ms
                .saturating_sub(focuser_common::blocking_time::utc_now().timestamp_millis())
                .max(1) as u64;
            let seconds = seconds.div_ceil(1_000);
            let remaining = if seconds >= 3600 {
                format!("{} h {} min", seconds / 3600, seconds % 3600 / 60)
            } else if seconds >= 60 {
                format!("{} min {} s", seconds / 60, seconds % 60)
            } else {
                format!("{seconds} s")
            };
            let overlap = if still_blocked {
                " Another block list still blocks this address."
            } else {
                ""
            };
            view.set_error(format!("{hostname} already has an active override. Time remaining: {remaining}.{overlap}").into());
        }
        Ok(OverrideResult::Unavailable) => {
            advance(view, OverrideStage::Site);
            view.set_value(challenge.url.as_str().into());
            *challenge = Challenge::default();
            view.set_scope(Default::default());
            view.set_prompt(Default::default());
            view.set_prompt_label(Default::default());
            view.set_error(
                "This address has no eligible override. Confirm the website to try again.".into(),
            );
        }
        Err(error) => {
            tracing::warn!(%error, "Could not check Intentional Override");
            view.set_error("Could not check the override. Try again.".into());
        }
    }
}

fn advance(view: &OverrideDialog, stage: OverrideStage) {
    view.set_stage(stage);
    view.set_value(Default::default());
    view.set_error(Default::default());
    view.invoke_focus_entry();
}

fn highlight(view: &OverrideDialog, typed: &str) {
    let prompt = view.get_prompt_label();
    let markup = prompt_markup(prompt.as_str(), typed);
    view.set_prompt(
        StyledText::from_markdown(&markup)
            .unwrap_or_else(|_| StyledText::from_plain_text(prompt.as_str())),
    );
}

/// Reference UI behavior: compare words against the public prompt in place.
/// The saved answer is private and only the backend can validate it.
fn prompt_markup(prompt: &str, typed: &str) -> String {
    let mut typed = typed.split_whitespace();
    let mut markup = String::new();
    for part in prompt.split_inclusive(char::is_whitespace) {
        let word = part.trim_end();
        let matches = !word.is_empty()
            && typed
                .next()
                .is_some_and(|value| value.to_lowercase() == word.to_lowercase());
        if matches {
            markup.push_str("<font color=\"#4ade80\">");
        }
        for ch in word.chars() {
            if ch.is_ascii_punctuation() {
                markup.push('\\');
            }
            markup.push(ch);
        }
        if matches {
            markup.push_str("</font>");
        }
        markup.push_str(&part[word.len()..]);
    }
    markup
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AppState;
    use focuser_core::intentional_override::{OverrideReply, OverrideRequest};

    use focuser_common::types::{BlockList, IntentionalOverride, WebsiteRule};
    use focuser_core::{BlockEngine, Database};
    use slint::{
        Model, PlatformError,
        platform::{Platform, WindowAdapter, software_renderer::MinimalSoftwareWindow},
    };
    use std::rc::Rc;

    struct Offscreen(Rc<MinimalSoftwareWindow>);

    impl Platform for Offscreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            Ok(self.0.clone())
        }

        fn clipboard_text(&self, _: slint::platform::Clipboard) -> Option<String> {
            Some("pasted".into())
        }
    }

    #[test]
    fn challenge_callbacks_confirm_a_site_and_grant_only_its_eligible_list() {
        let surface = MinimalSoftwareWindow::new(Default::default());
        slint::platform::set_platform(Box::new(Offscreen(surface.clone()))).unwrap();
        let db = Database::open_in_memory().unwrap();
        let mut list = BlockList::new("Focus");
        list.websites.push(WebsiteRule::domain("example.test"));
        let correct_answer =
            "Planned research with an exact answer and interior spaces. ".repeat(6);
        let correct_answer = correct_answer.trim_end();
        list.intentional_override = Some(IntentionalOverride {
            enabled: true,
            question: "Read the prompt".into(),
            answer_hash: IntentionalOverride::hash_answer(correct_answer).unwrap(),
        });
        db.create_block_list(&list).unwrap();

        let mut independent = BlockList::new("Independent");
        independent
            .websites
            .push(WebsiteRule::domain("example.test"));
        db.create_block_list(&independent).unwrap();

        let state = Arc::new(AppState::new_headless(BlockEngine::new(db).unwrap()));
        state.note_website_block("example.test");
        state.request_website_override_offer();
        let view = OverrideDialog::new().unwrap();
        view.show().unwrap();
        let (width, height) = (570, 470);
        surface.set_size(slint::PhysicalSize::new(width, height));
        set_sites(
            &view,
            state.take_website_override_offer().unwrap().unwrap(),
            true,
        );
        assert_eq!(view.get_value(), "example.test");
        assert_eq!(view.get_stage(), OverrideStage::Site);
        assert_eq!(view.get_sites().row_data(0).unwrap(), "example.test");
        bind(&view, Backend::local(state.clone()));
        let weak = view.as_weak();
        view.on_dismiss(move || weak.upgrade().unwrap().hide().unwrap());

        view.set_value("example.test/watch".into());
        assert_eq!(view.get_stage(), OverrideStage::Site);
        view.invoke_submit();
        assert_eq!(view.get_stage(), OverrideStage::Answer);
        assert!(view.get_scope().contains("Focus"));
        use slint::platform::{Key, WindowEvent};
        let key = |text: slint::SharedString, pressed| {
            view.window().dispatch_event(if pressed {
                WindowEvent::KeyPressed { text }
            } else {
                WindowEvent::KeyReleased { text }
            });
        };
        let select_all = || {
            key(Key::Control.into(), true);
            key("a".into(), true);
            key("a".into(), false);
            key(Key::Control.into(), false);
        };
        let settle = || {
            let _ = view.get_answer_field_height();
            std::thread::sleep(std::time::Duration::from_millis(160));
            slint::platform::update_timers_and_animations();
            view.get_answer_field_height()
        };
        let one_row = settle();
        let row = view.get_answer_row_height();
        let typed = correct_answer.to_uppercase();
        key(typed.as_str().into(), true);
        assert_eq!(view.get_value(), typed.as_str());
        assert!(view.get_answer_wrapped_height() > 2.0 * row);
        assert!((settle() - one_row - row).abs() < 1.0);
        surface.set_size(slint::PhysicalSize::new(5000, height));
        assert_eq!(settle(), one_row);
        key(Key::Backspace.into(), true);
        assert_eq!(view.get_value(), &typed[..typed.len() - 1]);
        surface.set_size(slint::PhysicalSize::new(width, height));
        assert!((settle() - one_row - row).abs() < 1.0);
        select_all();
        key("a".into(), true);
        assert_eq!(view.get_value(), "a");
        assert_eq!(settle(), one_row);
        key(Key::Control.into(), true);
        key("v".into(), true);
        key("v".into(), false);
        key(Key::Control.into(), false);
        assert_eq!(view.get_value(), "a");
        key(Key::Shift.into(), true);
        key(Key::Insert.into(), true);
        key(Key::Insert.into(), false);
        key(Key::Shift.into(), false);
        assert_eq!(view.get_value(), "a");
        key(Key::Backspace.into(), true);
        assert_eq!(view.get_value(), "");

        view.set_value("Read the prompt".into());
        view.invoke_edited("Read the prompt".into());
        let mut pixels = vec![slint::Rgb8Pixel::default(); (width * height) as usize];
        assert!(surface.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, width as usize);
        }));
        assert!(pixels.iter().any(|p| p.g > 170 && p.r < 110 && p.b < 155));
        view.invoke_submit();
        assert_eq!(view.get_stage(), OverrideStage::Answer);
        assert!(view.get_error().contains("does not match"));
        assert!(view.window().is_visible());
        assert_eq!(view.get_value(), "Read the prompt");

        select_all();
        let padded = format!("  {typed}  ");
        key(padded.as_str().into(), true);
        assert_eq!(view.get_value(), padded.as_str());
        key(Key::Return.into(), true);
        assert_eq!(view.get_stage(), OverrideStage::Duration);
        assert!(matches!(
            state
                .website_override(OverrideRequest::question(
                    "https://example.test/watch".into()
                ))
                .unwrap(),
            OverrideReply::Question { .. }
        ));
        view.set_value("0".into());
        view.invoke_submit();
        assert_eq!(view.get_stage(), OverrideStage::Duration);
        assert!(view.get_error().contains("positive"));
        assert!(view.window().is_visible());

        // A new verification invalidates the dialog's previous grant ticket.
        assert!(matches!(
            state
                .website_override(OverrideRequest::answer(
                    "https://example.test/watch".into(),
                    list.id,
                    correct_answer.into(),
                ))
                .unwrap(),
            OverrideReply::Verified { .. }
        ));
        view.set_value("5".into());
        view.invoke_submit();
        assert_eq!(view.get_stage(), OverrideStage::Site);
        assert!(view.get_error().contains("no eligible override"));
        assert!(view.window().is_visible());

        for value in ["example.test/watch", correct_answer, "5"] {
            view.set_value(value.into());
            view.invoke_submit();
        }
        assert!(!view.window().is_visible());

        view.show().unwrap();
        view.set_stage(OverrideStage::Site);
        view.set_value("example.test/watch".into());
        view.invoke_submit();
        assert!(
            view.get_error()
                .contains("example.test already has an active override")
        );
        assert!(view.get_error().contains("Another block list still blocks"));
        assert_eq!(view.get_stage(), OverrideStage::Site);

        let engine = state.engine.lock().unwrap();
        let rules = engine.extension_rules_with_overrides(&[], &[]).unwrap();
        assert_eq!(rules.scopes.len(), 2);
        assert_eq!(
            rules
                .scopes
                .iter()
                .filter(|scope| scope
                    .rules
                    .allowed_wildcards
                    .iter()
                    .any(|host| host == "example.test"))
                .count(),
            1
        );
    }

    #[test]
    fn highlight_only_marks_public_words_at_the_same_position() {
        let markup = prompt_markup("First first [word]?", "FIRST wrong [word]?");
        assert_eq!(
            markup,
            r##"<font color="#4ade80">First</font> first <font color="#4ade80">\[word\]\?</font>"##
        );
        assert!(StyledText::from_markdown(&markup).is_ok());
        assert_eq!(prompt_markup("<b> first", "wrong"), r"\<b\> first");
    }
}
