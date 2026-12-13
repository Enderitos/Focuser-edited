//! On-demand Websites view. The tray owns this controller, while Slint owns its windows.
use super::tray;
use crate::AppState;
use focuser_app::{Command, CommandResult, execute};
use focuser_common::types::{BlockList, EntityId, WebsiteMatchType};
use slint::{ComponentHandle, ModelRc, VecModel, winit_030::WinitWindowAccessor};
use std::{
    cell::RefCell,
    rc::Rc,
    sync::{Arc, mpsc},
};

slint::include_modules!();

thread_local! {
    static VIEW: RefCell<Option<WebsitesWindow>> = const { RefCell::new(None) };
}

#[derive(Default)]
pub(super) struct Preview {
    ready: Option<mpsc::Receiver<()>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Preview {
    pub(super) fn open(&mut self, state: &Arc<AppState>) {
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
                if slint::invoke_from_event_loop(move || present(&state)).is_err() {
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
                    show(&state)?;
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

fn present(state: &Arc<AppState>) {
    if let Err(error) = show(state) {
        tracing::warn!(%error, "Could not open Websites preview");
        tray::request_websites();
    }
}

fn show(state: &Arc<AppState>) -> anyhow::Result<()> {
    if VIEW.with_borrow(|slot| slot.as_ref().map(focus).is_some()) {
        return Ok(());
    }
    let view = WebsitesWindow::new()?;
    let model = Rc::new(RefCell::new(Page::default()));
    {
        let weak = view.as_weak();
        let model = model.clone();
        view.on_select_list(move |index| {
            if let Some(view) = weak.upgrade() {
                let mut model = model.borrow_mut();
                model.selected = usize::try_from(index)
                    .ok()
                    .and_then(|index| model.lists.get(index))
                    .map(|list| list.id);
                view.set_status("".into());
                model.publish(&view);
            }
        });
    }
    {
        let weak = view.as_weak();
        let model = model.clone();
        view.on_filter(move |query| {
            if let Some(view) = weak.upgrade() {
                let mut model = model.borrow_mut();
                model.query = query.trim().to_lowercase();
                model.publish(&view);
            }
        });
    }
    {
        let weak = view.as_weak();
        let state = state.clone();
        let model = model.clone();
        view.on_refresh(move || {
            if let Some(view) = weak.upgrade() {
                view.set_status("".into());
                model.borrow_mut().refresh(&view, &state);
            }
        });
    }
    {
        let weak = view.as_weak();
        let state = state.clone();
        let model = model.clone();
        view.on_add_domain(move |input| {
            if let Some(view) = weak.upgrade() {
                let mut model = model.borrow_mut();
                let domain = input.trim();
                if !valid_domain(domain) {
                    feedback(
                        &view,
                        "Enter a domain such as example.com. Use the classic window for patterns.",
                        true,
                    );
                } else if let Some(list_id) = model.selected
                    && model.apply(
                        &view,
                        &state,
                        Command::AddWebsiteRule {
                            list_id,
                            rule: WebsiteMatchType::Domain(domain.to_owned()),
                        },
                        "Domain added.",
                    )
                {
                    view.set_draft("".into());
                }
            }
        });
    }
    {
        let weak = view.as_weak();
        let state = state.clone();
        let model = model.clone();
        view.on_remove_rule(move |id| {
            if let Some(view) = weak.upgrade() {
                let mut model = model.borrow_mut();
                if let Some(list_id) = model.selected
                    && let Ok(rule_id) = id.parse()
                {
                    model.apply(
                        &view,
                        &state,
                        Command::RemoveWebsiteRule { list_id, rule_id },
                        "Rule removed.",
                    );
                }
            }
        });
    }
    view.window().on_close_requested(|| {
        // Let Slint finish processing the close before dropping the last strong handle.
        let _ = slint::invoke_from_event_loop(|| {
            VIEW.with_borrow_mut(|slot| {
                slot.take();
            })
        });
        slint::CloseRequestResponse::HideWindow
    });
    model.borrow_mut().refresh(&view, state);
    view.show()?;
    focus(&view);
    VIEW.with_borrow_mut(|slot| *slot = Some(view));
    Ok(())
}

#[derive(Default)]
struct Page {
    lists: Vec<BlockList>,
    selected: Option<EntityId>,
    query: String,
}

impl Page {
    fn refresh(&mut self, view: &WebsitesWindow, state: &AppState) {
        match execute(state, Command::ListBlockLists) {
            Ok(CommandResult::BlockLists(lists)) => self.lists = lists,
            Ok(_) => feedback(view, "Could not read block lists.", true),
            Err(error) => feedback(view, &error.to_string(), true),
        }
        if !self.lists.iter().any(|list| Some(list.id) == self.selected) {
            self.selected = self.lists.first().map(|list| list.id);
        }
        view.set_lists(model(
            self.lists
                .iter()
                .map(|list| list.name.as_str().into())
                .collect(),
        ));
        let warning = match execute(state, Command::GetBlockingHealth) {
            Ok(CommandResult::BlockingHealth(health))
                if health.extension_only_rules && !health.extension_connected =>
            {
                "The browser extension is disconnected. Pattern rules may not be enforced."
            }
            Ok(CommandResult::BlockingHealth(health)) if health.is_failing() => {
                "Blocking is unavailable. Check the browser extension or hosts-file access."
            }
            _ => "",
        };
        view.set_warning(warning.into());
        self.publish(view);
    }

    fn apply(
        &mut self,
        view: &WebsitesWindow,
        state: &AppState,
        command: Command,
        success: &str,
    ) -> bool {
        let result = execute(state, command);
        self.refresh(view, state);
        match result {
            Ok(_) => {
                feedback(view, success, false);
                true
            }
            Err(error) => {
                feedback(view, &error.to_string(), true);
                false
            }
        }
    }

    fn publish(&self, view: &WebsitesWindow) {
        let selected = self
            .lists
            .iter()
            .position(|list| Some(list.id) == self.selected);
        view.set_selected(
            selected
                .and_then(|index| i32::try_from(index).ok())
                .unwrap_or(-1),
        );
        let rows: Vec<_> = selected
            .into_iter()
            .flat_map(|index| &self.lists[index].websites)
            .filter_map(|rule| {
                let (kind, title) = match &rule.match_type {
                    WebsiteMatchType::Domain(text) => ("Domain", text.as_str()),
                    WebsiteMatchType::Keyword(text) => ("Keyword", text.as_str()),
                    WebsiteMatchType::Wildcard(text) => ("Wildcard", text.as_str()),
                    WebsiteMatchType::UrlPath(text) => ("URL path", text.as_str()),
                    WebsiteMatchType::EntireInternet => ("Entire internet", "All websites"),
                };
                (title.to_lowercase().contains(&self.query)
                    || kind.to_lowercase().contains(&self.query))
                .then(|| RuleRow {
                    id: rule.id.to_string().into(),
                    title: title.into(),
                    kind: kind.into(),
                    paused: !rule.enabled,
                    mark: monogram(title).into(),
                    tint: tile_tint(title),
                })
            })
            .collect();
        view.set_rules(model(rows));
        view.set_empty_message(
            match selected {
                None => "Create a block list in Manage websites from the tray.",
                Some(_) if !self.query.is_empty() => "No rules match this search.",
                Some(_) => "This list has no blocked websites.",
            }
            .into(),
        );
    }
}

fn feedback(view: &WebsitesWindow, message: &str, failed: bool) {
    view.set_status(message.into());
    view.set_failed(failed);
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

fn monogram(title: &str) -> String {
    title
        .trim_start_matches("www.")
        .chars()
        .find(char::is_ascii_alphanumeric)
        .unwrap_or('?')
        .to_ascii_uppercase()
        .to_string()
}

fn tile_tint(title: &str) -> slint::Color {
    // Use the same case-sensitive djb2 bucket as the React target icons.
    const TINTS: [u32; 8] = [
        0x30305b, 0x194044, 0x50391f, 0x492542, 0x194533, 0x572822, 0x254052, 0x382a56,
    ];
    let hash = title
        .encode_utf16()
        .fold(5381i32, |hash, ch| hash.wrapping_mul(33) ^ i32::from(ch));
    slint::Color::from_argb_encoded(0xff000000 | TINTS[hash.unsigned_abs() as usize % TINTS.len()])
}

fn valid_domain(input: &str) -> bool {
    // The preview accepts literal ASCII hostnames. The classic editor keeps other rule types.
    input.len() <= 253
        && input.contains('.')
        && input.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

#[cfg(test)]
mod tests {
    use super::valid_domain;

    #[test]
    fn literal_domain_editor_never_passes_patterns_to_the_backend() {
        for input in [
            "*",
            "*.example.com",
            "https://example.com",
            "example.com/path",
            "-a.com",
            "a..com",
        ] {
            assert!(!valid_domain(input), "{input}");
        }
        assert!(valid_domain("example.com"));
        assert!(valid_domain("sub-domain.example.com"));
    }
}
