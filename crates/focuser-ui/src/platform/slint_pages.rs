//! Slint models and command callbacks for Websites and Block Lists.
use super::{ClassicRequest, ListRow, RuleRow, WebsitesWindow};
use crate::AppState;
use crate::platform::{
    slint_commands::{self, EXCEPTION_KINDS, Starter, WEBSITE_KINDS},
    tray,
    website_settings::ClassicPage,
};
use focuser_app::{Command, CommandResult, command::ProtectionInfo, execute};
use focuser_common::types::{
    BlockList, EntityId, ExceptionType, ScheduledLockState, WebsiteMatchType,
};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{
    cell::RefCell,
    rc::Rc,
    sync::{Arc, mpsc},
};

pub(super) fn bind(
    view: &WebsitesWindow,
    state: Arc<AppState>,
    classic: mpsc::Sender<ClassicRequest>,
) -> anyhow::Result<()> {
    let page = Rc::new(RefCell::new(Page {
        state,
        classic,
        lists: Vec::new(),
        protection: Vec::new(),
        focus_lock: None,
        selected: None,
        query: String::new(),
        tab: 0,
        filter: 0,
        pending: None,
        starters: slint_commands::starter_lists()?,
    }));

    // Callbacks hold a weak view so closing drops the page and all its models.
    macro_rules! on {
        ($event:ident, |$page:ident, $view:ident $(, $arg:ident)*| $body:block) => {{
            let weak = view.as_weak();
            let page = Rc::clone(&page);
            view.$event(move |$($arg),*| {
                if let Some($view) = weak.upgrade() {
                    let mut $page = page.borrow_mut();
                    $body
                }
            });
        }};
    }
    view.set_website_kinds(labels(WEBSITE_KINDS));
    view.set_exception_kinds(labels(EXCEPTION_KINDS));
    view.set_import_kinds(labels(WEBSITE_KINDS[..4].iter().copied()));
    view.set_starters(model(
        page.borrow()
            .starters
            .iter()
            .map(|starter| {
                format!(
                    "{} · {} sites",
                    starter.name,
                    starter.domains.len() + starter.wildcards.len()
                )
                .into()
            })
            .collect(),
    ));

    view.set_starter_descriptions(model(
        page.borrow()
            .starters
            .iter()
            .map(|starter| starter.description.as_str().into())
            .collect(),
    ));
    on!(on_select_list, |page, view, index| {
        let id = usize::try_from(index)
            .ok()
            .and_then(|index| page.lists.get(index))
            .map(|list| list.id);
        page.select(&view, id);
    });
    on!(on_manage_list, |page, view, id| {
        page.select(&view, id.parse().ok());
        view.set_page(0);
    });
    on!(on_change_tab, |page, view, tab| {
        page.tab = tab;
        page.filter = 0;
        view.set_kind_filter(0);
        page.cancel(&view);
        page.publish(&view);
    });
    on!(on_filter, |page, view, query| {
        page.query = query.trim().to_lowercase();
        page.publish(&view);
    });
    on!(on_filter_kind, |page, view, index| {
        page.filter = index;
        page.publish(&view);
    });
    on!(on_refresh, |page, view| {
        page.cancel(&view);
        feedback(&view, "", false);
        page.refresh(&view);
    });
    on!(on_add_rule, |page, view, kind, input| {
        if let Some(id) = page.selected {
            let prepared = if page.tab == 1 {
                slint_commands::add_exception(id, kind, &input).map(|cmd| (cmd, false))
            } else {
                slint_commands::add_website(id, kind, &input)
            };
            page.prepare(
                &view,
                prepared,
                "Add a rule that may block all websites?",
                "Rule saved.",
            );
        }
    });
    on!(on_import_rules, |page, view, kind, input| {
        if let Some(id) = page.selected {
            page.prepare(
                &view,
                slint_commands::bulk_import(id, kind, &input),
                "Import rules that may block all websites?",
                "Rules imported.",
            );
        }
    });
    on!(on_import_starter, |page, view, index| {
        if let Some(list_id) = page.selected
            && let Ok(index) = usize::try_from(index)
            && let Some(starter) = page.starters.get(index)
        {
            let mut count = 0;
            let mut failure = None;
            for command in starter.commands(list_id) {
                match execute(&page.state, command) {
                    Ok(CommandResult::Count(added)) => count += added,
                    result => {
                        failure = Some(result.err().map_or_else(
                            || "Unexpected import response.".to_owned(),
                            |error| error.to_string(),
                        ));
                        break;
                    }
                }
            }
            if let Some(error) = failure {
                feedback(
                    &view,
                    &format!("Imported {count} rules before the import stopped. {error}"),
                    true,
                );
            } else {
                feedback(&view, &format!("Imported {count} starter rules."), false);
            }
            page.refresh(&view);
        }
    });
    on!(on_remove_rule, |page, view, id, title| {
        if let Some(list_id) = page.selected
            && let Ok(rule_id) = id.parse()
        {
            let command = if page.tab == 1 {
                Command::RemoveException {
                    list_id,
                    exception_id: rule_id,
                }
            } else {
                Command::RemoveWebsiteRule { list_id, rule_id }
            };
            page.confirm(
                &view,
                command,
                &format!("Remove “{title}”?"),
                "Rule removed.",
            );
        }
    });
    on!(on_create_list, |page, view, name| {
        let name = name.trim();
        if name.is_empty() {
            feedback(&view, "Enter a block list name.", true);
        } else {
            page.apply(
                &view,
                Command::CreateBlockList { name: name.into() },
                "Block list created.",
            );
        }
    });
    on!(on_toggle_list, |page, view, id| {
        if let Ok(id) = id.parse()
            && let Some(list) = page.lists.iter().find(|list| list.id == id)
        {
            let enabled = !list.enabled;
            page.apply(
                &view,
                Command::ToggleBlockList { id, enabled },
                if enabled {
                    "List enabled."
                } else {
                    "List disabled."
                },
            );
        }
    });
    on!(on_delete_list, |page, view, id| {
        if let Ok(id) = id.parse()
            && let Some(list) = page.lists.iter().find(|list| list.id == id)
        {
            let message = format!("Delete “{}” and all its rules?", list.name);
            page.confirm(
                &view,
                Command::DeleteBlockList { id },
                &message,
                "Block list deleted.",
            );
        }
    });
    on!(on_confirm_pending, |page, view| {
        if let Some((command, message)) = page.pending.take() {
            page.cancel(&view);
            page.apply(&view, command, message);
        }
    });
    on!(on_cancel_pending, |page, view| {
        page.cancel(&view);
    });
    {
        let weak = view.as_weak();
        let page = Rc::clone(&page);
        view.on_open_classic(move |kind| {
            let Some(view) = weak.upgrade() else { return };
            let page = page.borrow();
            let classic = match kind {
                0 => ClassicPage::Schedule,
                1 => ClassicPage::Allowances,
                2 => ClassicPage::Protection,
                _ => ClassicPage::IntentionalOverride,
            };
            if let Some(id) = page.selected {
                if page.classic.send((id, classic)).is_ok() {
                    tray::notify();
                    feedback(
                        &view,
                        "Use Refresh here after saving in the classic editor.",
                        false,
                    );
                } else {
                    feedback(&view, "Could not open the classic editor.", true);
                }
            }
        });
    }
    page.borrow_mut().refresh(view);
    Ok(())
}

struct Page {
    state: Arc<AppState>,
    classic: mpsc::Sender<ClassicRequest>,
    lists: Vec<BlockList>,
    protection: Vec<ProtectionInfo>,
    focus_lock: Option<EntityId>,
    selected: Option<EntityId>,
    query: String,
    tab: i32,
    filter: i32,
    pending: Option<(Command, &'static str)>,
    starters: Vec<Starter>,
}

impl Page {
    fn refresh(&mut self, view: &WebsitesWindow) {
        match execute(&self.state, Command::ListBlockLists) {
            Ok(CommandResult::BlockLists(lists)) => self.lists = lists,
            Err(error) => {
                feedback(view, &error.to_string(), true);
                return;
            }
            _ => {
                feedback(view, "Unexpected list response.", true);
                return;
            }
        }
        if !self.lists.iter().any(|list| Some(list.id) == self.selected) {
            self.selected = self.lists.first().map(|list| list.id);
        }
        if let Ok(CommandResult::ProtectionStatus(status)) =
            execute(&self.state, Command::GetProtectionStatus)
        {
            self.protection = status;
        }
        self.focus_lock = match execute(&self.state, Command::PomodoroStatus) {
            Ok(CommandResult::PomodoroStatus(Some(status))) if status.locked_rounds_left > 0 => {
                Some(status.block_list_id)
            }
            _ => None,
        };
        view.set_lists(model(
            self.lists
                .iter()
                .map(|list| list.name.as_str().into())
                .collect(),
        ));
        let warning = match execute(&self.state, Command::GetBlockingHealth) {
            Ok(CommandResult::BlockingHealth(health)) if health.is_failing() => {
                "Blocking is unavailable. Check the browser extension or hosts-file access."
            }
            Ok(CommandResult::BlockingHealth(health))
                if health.extension_only_rules && !health.extension_connected =>
            {
                "The browser extension is disconnected. Pattern rules may not be enforced."
            }
            Ok(CommandResult::BlockingHealth(health)) if !health.extension_connected => {
                "Browser extension disconnected. Domain blocking may still work through the hosts file."
            }
            _ => "",
        };
        view.set_warning(warning.into());
        self.publish(view);
    }

    fn select(&mut self, view: &WebsitesWindow, selected: Option<EntityId>) {
        self.selected = selected;
        self.cancel(view);
        feedback(view, "", false);
        self.publish(view);
    }

    fn cancel(&mut self, view: &WebsitesWindow) {
        self.pending = None;
        view.set_confirmation("".into());
    }

    fn confirm(
        &mut self,
        view: &WebsitesWindow,
        command: Command,
        prompt: &str,
        message: &'static str,
    ) {
        self.pending = Some((command, message));
        view.set_confirmation(prompt.into());
    }

    fn prepare(
        &mut self,
        view: &WebsitesWindow,
        prepared: Result<(Command, bool), &'static str>,
        prompt: &str,
        message: &'static str,
    ) {
        match prepared {
            Ok((command, true)) => self.confirm(view, command, prompt, message),
            Ok((command, false)) => self.apply(view, command, message),
            Err(error) => feedback(view, error, true),
        }
    }

    fn apply(&mut self, view: &WebsitesWindow, command: Command, message: &str) {
        let result = execute(&self.state, command);
        match result {
            Ok(result) => {
                let status = match result {
                    CommandResult::BlockList(list) => {
                        self.selected = Some(list.id);
                        view.set_list_name("".into());
                        message.to_owned()
                    }
                    CommandResult::Count(count) => {
                        view.set_bulk_text("".into());
                        format!("Imported {count} rules.")
                    }
                    CommandResult::WebsiteRule(_) | CommandResult::Exception(_) => {
                        view.set_draft("".into());
                        message.to_owned()
                    }
                    _ => message.to_owned(),
                };
                feedback(view, &status, false);
            }
            Err(error) => feedback(view, &error.to_string(), true),
        }
        self.refresh(view);
    }

    fn publish(&self, view: &WebsitesWindow) {
        let selected = self
            .lists
            .iter()
            .position(|list| Some(list.id) == self.selected);
        view.set_selected(selected.map_or(-1, |index| index as i32));
        let list = selected.map(|index| &self.lists[index]);
        view.set_blocked_count(list.map_or(0, |list| list.websites.len() as i32));
        view.set_exception_count(list.map_or(0, |list| list.exceptions.len() as i32));
        let filter_kinds = if self.tab == 1 {
            &EXCEPTION_KINDS[..]
        } else {
            &WEBSITE_KINDS[..]
        };
        view.set_filter_kinds(labels(
            std::iter::once("All types").chain(filter_kinds.iter().copied()),
        ));
        let row = |id: EntityId, title: &str, kind: &str, paused| {
            let selected_kind = usize::try_from(self.filter - 1)
                .ok()
                .and_then(|index| filter_kinds.get(index).copied());
            slint_commands::matches_rule(title, kind, &self.query, selected_kind).then(|| RuleRow {
                id: id.to_string().into(),
                title: title.into(),
                kind: kind.into(),
                paused,
                mark: monogram(title).into(),
                tint: tile_tint(title),
            })
        };
        let rows = list.map_or_else(Vec::new, |list| {
            if self.tab == 1 {
                list.exceptions
                    .iter()
                    .filter_map(|exception| {
                        let (kind, title) = match &exception.exception_type {
                            ExceptionType::Domain(title) => ("Domain", title.as_str()),
                            ExceptionType::Wildcard(title) => ("Wildcard", title.as_str()),
                            ExceptionType::UrlPath(title) => ("URL path", title.as_str()),
                            ExceptionType::LocalFiles => ("Local files", "Local file URLs"),
                        };
                        row(exception.id, title, kind, false)
                    })
                    .collect()
            } else {
                list.websites
                    .iter()
                    .filter_map(|rule| {
                        let (kind, title) = match &rule.match_type {
                            WebsiteMatchType::Domain(title) => ("Domain", title.as_str()),
                            WebsiteMatchType::Keyword(title) => ("Keyword", title.as_str()),
                            WebsiteMatchType::Wildcard(title) => ("Wildcard", title.as_str()),
                            WebsiteMatchType::UrlPath(title) => ("URL path", title.as_str()),
                            WebsiteMatchType::EntireInternet => ("Entire internet", "All websites"),
                        };
                        row(rule.id, title, kind, !rule.enabled)
                    })
                    .collect()
            }
        });
        view.set_rules(model(rows));
        view.set_empty_message(
            match list {
                None => "Create a list on the Block Lists page.",
                _ if !self.query.is_empty() || self.filter > 0 => "No rules match these filters.",
                _ if self.tab == 1 => "This list has no exceptions.",
                _ => "This list has no blocked websites.",
            }
            .into(),
        );
        view.set_block_lists(model(
            self.lists
                .iter()
                .map(|list| {
                    let lock = self
                        .protection
                        .iter()
                        .find(|lock| lock.block_list_id == list.id);
                    let scheduled = list.scheduled_lock_state() == ScheduledLockState::Locked;
                    let focus = self.focus_lock == Some(list.id);
                    let protection = if let Some(lock) = lock {
                        lock.remaining_seconds.map_or_else(
                            || "Protected until unlocked".into(),
                            |seconds| format!("Protected · {} min left", seconds.div_ceil(60)),
                        )
                    } else if scheduled {
                        "Scheduled protection".into()
                    } else if focus {
                        "Focus session lock".into()
                    } else {
                        String::new()
                    };
                    ListRow {
                        id: list.id.to_string().into(),
                        title: list.name.as_str().into(),
                        enabled: list.enabled,
                        active: list.is_effectively_active(),
                        protection: protection.into(),
                        restricted: lock.is_some() || scheduled || focus,
                        counts: format!(
                            "{} sites · {} apps · {} exceptions",
                            list.websites.len(),
                            list.applications.len(),
                            list.exceptions.len()
                        )
                        .into(),
                    }
                })
                .collect(),
        ));
    }
}

fn feedback(view: &WebsitesWindow, message: &str, failed: bool) {
    view.set_status(message.into());
    view.set_failed(failed);
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

fn labels<'a>(names: impl IntoIterator<Item = &'a str>) -> ModelRc<slint::SharedString> {
    model(names.into_iter().map(Into::into).collect())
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
#[cfg(test)]
mod tests {
    use super::*;
    use focuser_core::{BlockEngine, Database};
    use slint::{
        Model, PlatformError,
        platform::{Platform, WindowAdapter, software_renderer::MinimalSoftwareWindow},
    };

    struct Offscreen;

    impl Platform for Offscreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            Ok(MinimalSoftwareWindow::new(Default::default()))
        }
    }

    #[test]
    fn page_callbacks_preserve_selection_confirmations_and_engine_restrictions() {
        slint::platform::set_platform(Box::new(Offscreen)).unwrap();
        let state = Arc::new(AppState::new_headless(
            BlockEngine::new(Database::open_in_memory().unwrap()).unwrap(),
        ));
        let view = WebsitesWindow::new().unwrap();
        let (sender, receiver) = mpsc::channel();
        bind(&view, Arc::clone(&state), sender).unwrap();

        view.invoke_create_list("First".into());
        view.invoke_create_list("Second".into());
        assert_eq!(view.get_block_lists().row_count(), 2);
        let selected = view.get_selected() as usize;
        let second = view.get_block_lists().row_data(selected).unwrap();
        assert_eq!(second.title, "Second");
        let alternate = if selected == 0 { 1 } else { 0 };
        view.invoke_select_list(alternate);
        assert_eq!(view.get_selected(), alternate);
        view.invoke_manage_list(second.id.clone());
        assert_eq!(view.get_page(), 0);
        assert_eq!(view.get_selected() as usize, selected);

        for (kind, value) in ["Example.com", "keyword", "*.test.net", "example.com/path"]
            .into_iter()
            .enumerate()
        {
            view.invoke_add_rule(kind as i32, value.into());
        }
        assert_eq!(view.get_blocked_count(), 4);
        view.invoke_filter("EXAMPLE".into());
        assert_eq!(view.get_rules().row_count(), 2);
        view.invoke_filter_kind(4);
        assert_eq!(view.get_rules().row_count(), 1);
        view.invoke_filter("".into());
        view.invoke_filter_kind(0);

        view.invoke_add_rule(4, "".into());
        assert!(!view.get_confirmation().is_empty());
        assert_eq!(view.get_blocked_count(), 4);
        view.invoke_cancel_pending();
        view.invoke_confirm_pending();
        assert_eq!(view.get_blocked_count(), 4);
        view.invoke_add_rule(4, "".into());
        view.invoke_confirm_pending();
        assert_eq!(view.get_blocked_count(), 5);

        let rule = view.get_rules().row_data(0).unwrap();
        view.invoke_remove_rule(rule.id, rule.title);
        assert_eq!(view.get_blocked_count(), 5);
        view.invoke_confirm_pending();
        assert_eq!(view.get_blocked_count(), 4);

        view.invoke_change_tab(1);
        for (kind, value) in ["example.org", "*.test.org", "example.org/path", ""]
            .into_iter()
            .enumerate()
        {
            view.invoke_add_rule(kind as i32, value.into());
        }
        assert_eq!(view.get_exception_count(), 4);
        let rule = view.get_rules().row_data(0).unwrap();
        view.invoke_remove_rule(rule.id, rule.title);
        view.invoke_confirm_pending();
        assert_eq!(view.get_exception_count(), 3);

        view.invoke_change_tab(2);
        view.invoke_import_rules(0, "## comment\nexample.net\nexample.net".into());
        assert_eq!(view.get_blocked_count(), 5);
        let starter_index = slint_commands::starter_lists()
            .unwrap()
            .iter()
            .position(|starter| !starter.wildcards.is_empty())
            .unwrap() as i32;
        view.invoke_import_starter(starter_index);
        view.invoke_change_tab(0);
        view.invoke_filter_kind(3);
        assert!(view.get_rules().iter().any(|row| row.kind == "Wildcard"));
        let count_after_starter = view.get_blocked_count();
        assert!(count_after_starter > 5);
        view.invoke_import_starter(starter_index);
        assert_eq!(view.get_blocked_count(), count_after_starter);
        view.invoke_import_rules(2, "*.*".into());
        assert!(!view.get_confirmation().is_empty());
        view.invoke_cancel_pending();

        for index in 0..4 {
            view.invoke_open_classic(index);
            let (id, page) = receiver.try_recv().unwrap();
            assert_eq!(id.to_string(), second.id.as_str());
            assert!(matches!(
                (index, page),
                (0, ClassicPage::Schedule)
                    | (1, ClassicPage::Allowances)
                    | (2, ClassicPage::Protection)
                    | (3, ClassicPage::IntentionalOverride)
            ));
        }
        view.invoke_toggle_list(second.id.clone());
        assert!(!view.get_block_lists().row_data(selected).unwrap().enabled);
        view.invoke_toggle_list(second.id.clone());
        assert!(view.get_block_lists().row_data(selected).unwrap().enabled);

        let first = (0..view.get_block_lists().row_count())
            .find_map(|index| {
                view.get_block_lists()
                    .row_data(index)
                    .filter(|row| row.title == "First")
            })
            .unwrap();
        execute(
            &state,
            Command::EnableProtection {
                list_id: first.id.parse().unwrap(),
                duration_minutes: Some(5),
                prevent_uninstall: true,
                prevent_service_stop: true,
                prevent_modification: true,
                lock: None,
            },
        )
        .unwrap();
        view.invoke_refresh();
        assert!((0..view.get_block_lists().row_count()).any(|index| {
            view.get_block_lists()
                .row_data(index)
                .is_some_and(|row| row.id == first.id && row.restricted)
        }));
        view.invoke_toggle_list(first.id.clone());
        assert!(view.get_failed());
        view.invoke_delete_list(first.id);
        view.invoke_confirm_pending();
        assert!(view.get_failed());
        assert_eq!(view.get_block_lists().row_count(), 2);

        view.invoke_delete_list(second.id.clone());
        assert_eq!(view.get_block_lists().row_count(), 2);
        view.invoke_refresh();
        view.invoke_confirm_pending();
        assert_eq!(view.get_block_lists().row_count(), 2);
        view.invoke_delete_list(second.id);
        view.invoke_confirm_pending();
        assert_eq!(view.get_block_lists().row_count(), 1);
    }
}
