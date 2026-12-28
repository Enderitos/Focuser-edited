//! On-demand website management. All mutations use the shared command engine.
use focuser_app::{Command, CommandResult, execute};
use focuser_common::types::{BlockList, EntityId, WebsiteMatchType, WebsiteRule};
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
        Graphics::Gdi::{COLOR_WINDOW, HBRUSH},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::{EM_FMTLINES, EM_SETLIMITTEXT},
            Input::KeyboardAndMouse::SetFocus,
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

use crate::AppState;

use super::override_answer as answer;
mod policy;
use policy::{PolicyKind, PolicyWindow};

const CLASS: PCWSTR = w!("FocuserNativeWebsiteSettings");
const ACTION: u32 = WM_APP + 6;
const CLOSE: u32 = WM_APP + 7;
const LIST: usize = 100;
const CREATE: usize = 101;
const TOGGLE: usize = 102;
const ADD: usize = 103;
const REMOVE: usize = 104;
const SAVE_OVERRIDE: usize = 105;
const RELOAD: usize = 106;
const SCHEDULE: usize = 107;
const ALLOWANCES: usize = 108;

const PROTECTION: usize = 109;
fn policy_kind(action: usize) -> Option<PolicyKind> {
    match action {
        SCHEDULE => Some(PolicyKind::Schedule),
        ALLOWANCES => Some(PolicyKind::Allowances),

        PROTECTION => Some(PolicyKind::Protection),
        _ => None,
    }
}

const INPUT_LIMIT: usize = 2048;
type RuleConstructor = fn(String) -> WebsiteMatchType;

const RULE_KINDS: [(&str, RuleConstructor); 4] = [
    ("Domain", WebsiteMatchType::Domain),
    ("Keyword", WebsiteMatchType::Keyword),
    ("Wildcard", WebsiteMatchType::Wildcard),
    ("URL path", WebsiteMatchType::UrlPath),
];

pub(super) struct WebsiteWindow {
    window: HWND,
    lists: HWND,
    list_name: HWND,
    toggle: HWND,
    rules: HWND,
    kind: HWND,
    rule_value: HWND,

    question: HWND,

    answer: HWND,
    answer_rows: answer::Rows,

    override_enabled: HWND,
    status: HWND,
    snapshot: Vec<BlockList>,
    rendered_list: Option<EntityId>,
    policy: Option<PolicyWindow>,
}

pub(super) fn register(instance: HINSTANCE) -> anyhow::Result<()> {
    // SAFETY: The class has a static procedure and is registered by the GUI thread.
    unsafe {
        let class = WNDCLASSW {
            hInstance: instance,
            hIcon: super::tray::window_icon(instance)?,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as _),
            lpszClassName: CLASS,
            lpfnWndProc: Some(window_proc),
            ..Default::default()
        };
        anyhow::ensure!(
            RegisterClassW(&class) != 0,
            "could not register website window"
        );
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn register_for_test(instance: HINSTANCE) {
    static REGISTERED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    REGISTERED.get_or_init(|| register(instance).unwrap());
}

impl WebsiteWindow {
    pub(super) fn open(owner: HWND, state: &AppState) -> anyhow::Result<Self> {
        // SAFETY: Window creation, controls and the message loop all use the tray thread.
        unsafe {
            let instance = HINSTANCE(GetModuleHandleW(None)?.0);
            let window = CreateWindowExW(
                WS_EX_APPWINDOW,
                CLASS,
                w!("Focuser — Websites"),
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                680,
                625,
                owner,
                None,
                instance,
                None,
            )?;
            let result = (|| -> anyhow::Result<Self> {
                let child = |class, label, style, (x, y, width, height), id: usize| {
                    CreateWindowExW(
                        WINDOW_EX_STYLE::default(),
                        class,
                        label,
                        WS_CHILD | WS_VISIBLE | style,
                        x,
                        y,
                        width,
                        height,
                        window,
                        HMENU(id as _),
                        instance,
                        None,
                    )
                };
                let label =
                    |text, rect| child(w!("STATIC"), text, WINDOW_STYLE::default(), rect, 0);
                let button = |text, rect, id| child(w!("BUTTON"), text, WS_TABSTOP, rect, id);
                let edit = |rect, style| -> windows::core::Result<HWND> {
                    let field = child(
                        w!("EDIT"),
                        w!(""),
                        WS_TABSTOP | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32) | style,
                        rect,
                        0,
                    )?;
                    SendMessageW(field, EM_SETLIMITTEXT, WPARAM(INPUT_LIMIT), LPARAM(0));
                    Ok(field)
                };
                let combo = |rect, id| {
                    child(
                        w!("COMBOBOX"),
                        w!(""),
                        WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST as u32),
                        rect,
                        id,
                    )
                };

                label(w!("Block list"), (16, 16, 110, 20))?;
                let lists = combo((16, 40, 350, 210), LIST)?;
                let toggle = button(w!("Enable list"), (375, 40, 120, 26), TOGGLE)?;
                button(w!("Refresh"), (507, 40, 130, 26), RELOAD)?;
                label(w!("New list name"), (16, 78, 130, 18))?;
                let list_name = edit((16, 99, 350, 25), WINDOW_STYLE::default())?;
                button(w!("Create list"), (375, 99, 120, 26), CREATE)?;

                label(w!("Website rules"), (16, 138, 140, 20))?;
                let rules = child(
                    w!("LISTBOX"),
                    w!(""),
                    WS_TABSTOP | WS_BORDER | WS_VSCROLL | WINDOW_STYLE(LBS_NOINTEGRALHEIGHT as u32),
                    (16, 161, 621, 133),
                    0,
                )?;
                let kind = combo((16, 305, 115, 160), 0)?;
                let rule_value = edit((140, 305, 285, 25), WINDOW_STYLE::default())?;
                button(w!("Add rule"), (435, 305, 90, 26), ADD)?;
                button(w!("Remove rule"), (534, 305, 103, 26), REMOVE)?;

                let (override_enabled, question, answer) = {
                    let override_enabled = child(
                        w!("BUTTON"),
                        w!("Enable Intentional Override"),
                        WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
                        (16, 350, 310, 24),
                        0,
                    )?;
                    label(w!("Question"), (16, 381, 160, 18))?;
                    let question = edit((16, 402, 621, 25), WINDOW_STYLE::default())?;
                    label(
                        w!("Answer (leave blank to keep the saved answer)"),
                        (16, 435, 610, 18),
                    )?;
                    let answer = child(
                        w!("EDIT"),
                        w!(""),
                        WS_TABSTOP
                            | WS_BORDER
                            | WS_VSCROLL
                            | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL) as u32),
                        (16, 456, 435, answer::HEIGHT),
                        answer::ID,
                    )?;
                    SendMessageW(answer, EM_SETLIMITTEXT, WPARAM(INPUT_LIMIT), LPARAM(0));
                    // Keep soft wraps out of the value returned by GetWindowTextW.
                    SendMessageW(answer, EM_FMTLINES, WPARAM(0), LPARAM(0));
                    button(w!("Save override"), (465, 456, 172, 26), SAVE_OVERRIDE)?;
                    (override_enabled, question, answer)
                };
                button(w!("Schedule…"), (16, 501, 150, 26), SCHEDULE)?;

                button(w!("Allowances…"), (176, 501, 150, 26), ALLOWANCES)?;

                button(w!("Protection…"), (336, 501, 150, 26), PROTECTION)?;
                let status = label(w!(""), (16, 545, 621, 38))?;

                for (name, _) in RULE_KINDS {
                    append(kind, CB_ADDSTRING, name)?;
                }
                SendMessageW(kind, CB_SETCURSEL, WPARAM(0), LPARAM(0));
                Ok(Self {
                    window,
                    lists,
                    list_name,
                    toggle,
                    rules,
                    kind,
                    rule_value,

                    question,

                    answer,
                    answer_rows: answer::Rows::new(answer, Some(43))?,

                    override_enabled,
                    status,
                    snapshot: Vec::new(),
                    rendered_list: None,
                    policy: None,
                })
            })();
            match result {
                Ok(mut settings) => {
                    settings.reload(state, None);
                    settings.focus();
                    Ok(settings)
                }
                Err(error) => {
                    let _ = DestroyWindow(window);
                    Err(error)
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn hwnd(&self) -> HWND {
        self.window
    }

    pub(super) fn is_open(&self) -> bool {
        self.window != HWND::default()
    }

    pub(super) fn focus(&self) {
        if let Some(policy) = &self.policy {
            policy.focus();
            return;
        }
        // SAFETY: The native controls belong to this GUI thread.
        super::tray::activate_window(self.window);
        unsafe {
            let _ = SetFocus(if self.snapshot.is_empty() {
                self.list_name
            } else {
                self.lists
            });
        }
    }

    pub(super) fn handle(&mut self, message: &MSG, state: &AppState) -> bool {
        if let Some(policy) = self.policy.as_mut()
            && policy.handle(message, state)
        {
            if !policy.is_open() {
                self.policy = None;
                if let Some(id) = self.selected().map(|list| list.id) {
                    match policy::read_list(state, id) {
                        Ok(list) => self.render_list_status(&list),
                        Err(error) => set_text(self.status, &error.to_string()),
                    }
                }
            }
            return true;
        }
        if message.hwnd == self.window {
            match message.message {
                CLOSE => {
                    self.policy = None;
                    // SAFETY: The window belongs to this thread and is destroyed once.
                    let _ = unsafe { DestroyWindow(self.window) };
                    self.window = HWND::default();
                    return true;
                }
                answer::LAYOUT => {
                    self.answer_rows.update(self.window, self.answer);
                    return true;
                }
                WM_TIMER if message.wParam.0 == answer::TIMER => {
                    self.answer_rows.tick(self.window, self.answer);
                    return true;
                }
                ACTION => {
                    if let Err(error) = self.apply(state, message.wParam.0) {
                        set_text(self.status, &error);
                    }
                    return true;
                }
                _ => {}
            }
        }
        // SAFETY: Restrict dialog routing to this window and its controls.
        unsafe {
            (message.hwnd == self.window || IsChild(self.window, message.hwnd).as_bool())
                && IsDialogMessageW(self.window, message).as_bool()
        }
    }

    fn selected(&self) -> Option<&BlockList> {
        self.snapshot.get(selection(self.lists, CB_GETCURSEL)?)
    }

    fn reload(&mut self, state: &AppState, preferred: Option<EntityId>) {
        let (mut lists, mut status) = match execute(state, Command::ListBlockLists) {
            Ok(CommandResult::BlockLists(lists)) => (lists, String::new()),
            Err(error) => (Vec::new(), error.to_string()),
            _ => (Vec::new(), String::from("Unexpected block list response.")),
        };
        let previous = std::mem::take(&mut self.snapshot);
        if lists.len() != previous.len()
            || lists
                .iter()
                .zip(&previous)
                .any(|(new, old)| new.name != old.name)
        {
            send(self.lists, CB_RESETCONTENT, 0);
            if let Some(index) = lists
                .iter()
                .position(|list| append(self.lists, CB_ADDSTRING, &list.name).is_err())
            {
                lists.truncate(index);
                status = String::from("Could not display every block list.");
            }
        }
        self.snapshot = lists;
        let index = preferred
            .and_then(|id| self.snapshot.iter().position(|list| list.id == id))
            .or_else(|| (!self.snapshot.is_empty()).then_some(0));
        if index != selection(self.lists, CB_GETCURSEL) {
            send(self.lists, CB_SETCURSEL, index.unwrap_or(usize::MAX));
        }
        self.render_list(
            previous
                .iter()
                .find(|list| Some(list.id) == self.rendered_list),
        );
        if !status.is_empty() {
            set_text(self.status, &status);
        }
    }

    fn render_list(&mut self, previous: Option<&BlockList>) {
        set_text(self.status, "");
        let list = self.selected();
        let selected = list.map(|list| list.id);
        let previous = previous.filter(|old| Some(old.id) == selected);
        set_text(
            self.toggle,
            if list.is_some_and(|list| list.enabled) {
                "Disable list"
            } else {
                "Enable list"
            },
        );
        let config = list.and_then(|list| list.intentional_override.as_ref());
        if previous.is_none_or(|old| old.intentional_override.as_ref() != config) {
            set_text(self.answer, "");
            set_text(self.question, config.map_or("", |config| &config.question));
            send(
                self.override_enabled,
                BM_SETCHECK,
                usize::from(config.is_some_and(|config| config.enabled)),
            );
        }
        if !self.render_rules(previous, list) {
            set_text(self.status, "Could not display every rule.");
        } else if let Some(list) = list {
            self.render_list_status(list);
        }
        self.rendered_list = selected;
    }

    fn render_rules(&self, previous: Option<&BlockList>, list: Option<&BlockList>) -> bool {
        let rules = list.map_or(&[][..], |list| list.websites.as_slice());
        let previous = previous.filter(|old| self.rule_count_matches(old));
        if let Some(added) = previous.and_then(|old| rules.strip_prefix(old.websites.as_slice())) {
            // An unchanged list sends no listbox writes. Appends leave the
            // existing selection and top index in place.
            return added
                .iter()
                .all(|rule| append_rule(self.rules, rule).is_ok());
        }

        let selected = previous.and_then(|old| {
            let index = selection(self.rules, LB_GETCURSEL)?;
            old.websites.get(index).map(|rule| rule.id)
        });
        let top = previous.and_then(|old| {
            let index = selection(self.rules, LB_GETTOPINDEX)?;
            old.websites.get(index).map(|rule| (index, rule.id))
        });
        send(self.rules, LB_RESETCONTENT, 0);
        if !rules
            .iter()
            .all(|rule| append_rule(self.rules, rule).is_ok())
        {
            return false;
        }
        if let Some(index) = rules.iter().position(|rule| Some(rule.id) == selected) {
            send(self.rules, LB_SETCURSEL, index);
        }
        if let Some((index, id)) = top {
            let new_top = rules
                .iter()
                .position(|rule| rule.id == id)
                .unwrap_or_else(|| index.min(rules.len().saturating_sub(1)));
            send(self.rules, LB_SETTOPINDEX, new_top);
        }
        true
    }

    fn render_list_status(&self, list: &BlockList) {
        let state = if list.is_effectively_active() {
            "Blocking is active."
        } else if list.enabled {
            "Enabled, outside the active schedule."
        } else {
            "List disabled."
        };
        if list.is_modification_protected() {
            set_text(self.status, &format!("{state} List is protected."));
        } else if self.rule_count_matches(list) {
            set_text(self.status, state);
        }
    }

    fn rule_count_matches(&self, list: &BlockList) -> bool {
        send(self.rules, LB_GETCOUNT, 0) == list.websites.len() as isize
    }

    fn apply(&mut self, state: &AppState, action: usize) -> Result<(), String> {
        let current = self.selected().map(|list| list.id);
        match action {
            LIST => self.reload(state, current),
            RELOAD => self.reload(state, current),
            CREATE => {
                let response = execute(
                    state,
                    Command::CreateBlockList {
                        name: read_text(self.list_name),
                    },
                )
                .map_err(|error| error.to_string())?;
                set_text(self.list_name, "");
                self.reload(state, response.as_block_list().map(|list| list.id));
            }
            action if policy_kind(action).is_some() => {
                if let Some(policy) = &self.policy {
                    policy.focus();
                } else {
                    let kind = policy_kind(action).ok_or_else(|| "Unknown policy.".to_owned())?;
                    self.policy = Some(
                        PolicyWindow::open(self.window, state, current, kind)
                            .map_err(|error| error.to_string())?,
                    );
                }
            }
            _ => {
                let list = self
                    .selected()
                    .ok_or_else(|| "Choose or create a block list.".to_owned())?;
                let list_id = list.id;
                let command = match action {
                    TOGGLE => Command::ToggleBlockList {
                        id: list_id,
                        enabled: !list.enabled,
                    },
                    ADD => {
                        let value = read_text(self.rule_value);
                        let value = value.trim();
                        if value.is_empty() {
                            return Err("Enter a website rule.".into());
                        }
                        let kind = selection(self.kind, CB_GETCURSEL)
                            .and_then(|index| RULE_KINDS.get(index))
                            .ok_or_else(|| "Choose a rule type.".to_owned())?;
                        Command::AddWebsiteRule {
                            list_id,
                            rule: kind.1(value.to_owned()),
                        }
                    }
                    REMOVE => {
                        let rule = selection(self.rules, LB_GETCURSEL)
                            .and_then(|index| list.websites.get(index))
                            .ok_or_else(|| "Select a website rule to remove.".to_owned())?;
                        Command::RemoveWebsiteRule {
                            list_id,
                            rule_id: rule.id,
                        }
                    }

                    SAVE_OVERRIDE => override_command(
                        list_id,
                        send(self.override_enabled, BM_GETCHECK, 0) == 1,
                        read_text(self.question),
                        read_text(self.answer),
                    ),
                    _ => return Ok(()),
                };
                execute(state, command).map_err(|error| error.to_string())?;
                super::tray::notify_overrides_changed();
                if action == ADD {
                    set_text(self.rule_value, "");
                } else if action == SAVE_OVERRIDE {
                    set_text(self.answer, "");
                }
                self.reload(state, Some(list_id));
            }
        }
        Ok(())
    }
}

impl Drop for WebsiteWindow {
    fn drop(&mut self) {
        self.policy = None;
        if self.is_open() {
            // SAFETY: The window is owned by the tray thread.
            let _ = unsafe { DestroyWindow(self.window) };
        }
    }
}

fn override_command(list_id: EntityId, enabled: bool, question: String, answer: String) -> Command {
    Command::SetIntentionalOverride {
        list_id,
        enabled,
        question,
        answer: (!answer.is_empty()).then_some(answer),
    }
}

fn send(window: HWND, message: u32, value: usize) -> isize {
    // SAFETY: These control messages require a scalar WPARAM and no pointer.
    unsafe { SendMessageW(window, message, WPARAM(value), LPARAM(0)) }.0
}

fn selection(window: HWND, message: u32) -> Option<usize> {
    usize::try_from(send(window, message, 0)).ok()
}

fn append(window: HWND, message: u32, text: &str) -> anyhow::Result<()> {
    let wide: Vec<_> = text.encode_utf16().chain([0]).collect();
    // SAFETY: Native list controls copy the terminated string before returning.
    let result =
        unsafe { SendMessageW(window, message, WPARAM(0), LPARAM(wide.as_ptr() as isize)) };
    anyhow::ensure!(result.0 >= 0, "could not add a control entry");
    Ok(())
}

fn append_rule(window: HWND, rule: &WebsiteRule) -> anyhow::Result<()> {
    let (kind, value) = match &rule.match_type {
        WebsiteMatchType::Domain(value) => ("Domain", value.as_str()),
        WebsiteMatchType::Keyword(value) => ("Keyword", value.as_str()),
        WebsiteMatchType::Wildcard(value) => ("Wildcard", value.as_str()),
        WebsiteMatchType::UrlPath(value) => ("URL path", value.as_str()),
        WebsiteMatchType::EntireInternet => ("Entire internet", ""),
    };
    let suffix = if rule.enabled { "" } else { " (disabled)" };
    append(window, LB_ADDSTRING, &format!("{kind}: {value}{suffix}"))
}

fn read_text(window: HWND) -> String {
    let mut wide = [0; INPUT_LIMIT + 1];
    // SAFETY: Win32 receives the size of the writable buffer.
    let count = unsafe { GetWindowTextW(window, &mut wide) } as usize;
    String::from_utf16_lossy(&wide[..count])
}

fn set_text(window: HWND, text: &str) {
    let wide: Vec<_> = text.encode_utf16().chain([0]).collect();
    // SAFETY: Win32 receives a live terminated string for this call.
    let _ = unsafe { SetWindowTextW(window, PCWSTR(wide.as_ptr())) };
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let id = wparam.0 & 0xffff;
    let notification = wparam.0 >> 16;
    let next = match message {
        WM_CLOSE => CLOSE,
        WM_COMMAND if id == answer::ID && notification == EN_CHANGE as usize => answer::LAYOUT,
        WM_COMMAND if id == IDCANCEL.0 as usize => CLOSE,
        WM_COMMAND
            if (id == LIST || policy::is_selection(id))
                && notification == CBN_SELCHANGE as usize =>
        {
            ACTION
        }
        WM_COMMAND
            if (matches!(id, CREATE | TOGGLE | ADD | REMOVE | SAVE_OVERRIDE | RELOAD)
                || policy_kind(id).is_some()
                || policy::is_button(id))
                && notification == BN_CLICKED as usize =>
        {
            ACTION
        }
        _ => {
            // SAFETY: The arguments are supplied by the Win32 window procedure.
            return unsafe { DefWindowProcW(window, message, wparam, lparam) };
        }
    };
    // SAFETY: Post scalar actions for the outer message loop.
    let _ = unsafe { PostMessageW(window, next, WPARAM(id), LPARAM(0)) };
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use focuser_core::{BlockEngine, Database};

    #[test]
    fn native_website_reload_keeps_existing_controls_and_rule_position() {
        let db = Database::open_in_memory().unwrap();
        let mut list = BlockList::new("Focus");
        list.websites
            .extend((0..40).map(|i| WebsiteRule::domain(format!("site-{i}.test"))));
        db.create_block_list(&list).unwrap();
        let state = AppState::new_headless(BlockEngine::new(db).unwrap());
        // SAFETY: This test creates and owns its controls on the current thread.
        let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }.unwrap().0);
        register_for_test(instance);
        let mut window = WebsiteWindow::open(HWND::default(), &state).unwrap();

        // Item data is cleared by a control reset. Keep sentinels on both
        // controls to verify that unchanged reloads do no repopulation.
        unsafe {
            SendMessageW(window.lists, CB_SETITEMDATA, WPARAM(0), LPARAM(31));
            SendMessageW(window.rules, LB_SETITEMDATA, WPARAM(20), LPARAM(47));
        }
        send(window.rules, LB_SETCURSEL, 20);
        send(window.rules, LB_SETTOPINDEX, 16);
        assert_eq!(selection(window.rules, LB_GETTOPINDEX), Some(16));
        set_text(window.question, "Unsaved question");
        window.reload(&state, Some(list.id));
        assert_eq!(send(window.lists, CB_GETITEMDATA, 0), 31);
        assert_eq!(send(window.rules, LB_GETITEMDATA, 20), 47);
        assert_eq!(selection(window.rules, LB_GETCURSEL), Some(20));
        assert_eq!(selection(window.rules, LB_GETTOPINDEX), Some(16));
        assert_eq!(read_text(window.question), "Unsaved question");

        execute(
            &state,
            Command::AddWebsiteRule {
                list_id: list.id,
                rule: WebsiteMatchType::Domain("appended.test".into()),
            },
        )
        .unwrap();
        window.reload(&state, Some(list.id));
        assert_eq!(send(window.rules, LB_GETCOUNT, 0), 41);
        assert_eq!(send(window.rules, LB_GETITEMDATA, 20), 47);
        assert_eq!(selection(window.rules, LB_GETTOPINDEX), Some(16));

        execute(
            &state,
            Command::RemoveWebsiteRule {
                list_id: list.id,
                rule_id: list.websites[0].id,
            },
        )
        .unwrap();
        window.reload(&state, Some(list.id));
        assert_eq!(send(window.rules, LB_GETCOUNT, 0), 40);
        assert_eq!(selection(window.rules, LB_GETCURSEL), Some(19));
        assert_eq!(selection(window.rules, LB_GETTOPINDEX), Some(15));
        assert_eq!(send(window.lists, CB_GETITEMDATA, 0), 31);
    }

    #[test]
    fn native_override_answer_reflows_without_replacing_text_or_selection() {
        use windows::Win32::UI::{
            Controls::{EM_GETLINECOUNT, EM_GETSEL, EM_SETSEL},
            Input::KeyboardAndMouse::GetFocus,
        };

        let state =
            AppState::new_headless(BlockEngine::new(Database::open_in_memory().unwrap()).unwrap());
        let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }.unwrap().0);
        register_for_test(instance);
        let mut window = WebsiteWindow::open(HWND::default(), &state).unwrap();
        let edit = window.answer;
        let settle = |window: &mut WebsiteWindow| {
            window.answer_rows.update(window.window, edit);
            std::thread::sleep(std::time::Duration::from_millis(150));
            window.answer_rows.tick(window.window, edit);
            let mut rect = windows::Win32::Foundation::RECT::default();
            unsafe { GetWindowRect(edit, &mut rect).unwrap() };
            rect.bottom - rect.top
        };
        assert_eq!(settle(&mut window), answer::HEIGHT);
        let text = "A long configured answer with spaces ".repeat(8);
        set_text(edit, &text);
        unsafe {
            let _ = SetFocus(edit);
            SendMessageW(edit, EM_SETSEL, WPARAM(1), LPARAM(6));
        }
        assert!(send(edit, EM_GETLINECOUNT, 0) > 2);
        assert!(settle(&mut window) > answer::HEIGHT);
        let selected = send(edit, EM_GETSEL, 0);
        assert_eq!(selected, (6 << 16) | 1);

        unsafe {
            SetWindowPos(
                edit,
                None,
                0,
                0,
                4000,
                43,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .unwrap()
        };
        // The native edit folds the same answer into one visual line when widened.
        assert_eq!(send(edit, EM_GETLINECOUNT, 0), 1);
        assert_eq!(settle(&mut window), answer::HEIGHT);
        assert_eq!(read_text(edit), text);
        assert_eq!(send(edit, EM_GETSEL, 0), selected);
        assert_eq!(unsafe { GetFocus() }, edit);
    }

    #[test]
    fn native_form_retains_an_existing_override_answer_when_blank() {
        let state =
            AppState::new_headless(BlockEngine::new(Database::open_in_memory().unwrap()).unwrap());
        let result = execute(
            &state,
            Command::CreateBlockList {
                name: "Test".into(),
            },
        )
        .unwrap();
        let id = result.as_block_list().unwrap().id;
        execute(
            &state,
            override_command(id, true, "Why?".into(), "Reading".into()),
        )
        .unwrap();
        execute(
            &state,
            override_command(id, true, "New question?".into(), String::new()),
        )
        .unwrap();
        let result = execute(&state, Command::ListBlockLists).unwrap();
        let config = result.as_block_lists().unwrap()[0]
            .intentional_override
            .as_ref()
            .unwrap();
        assert_eq!(config.question, "New question?");
        assert!(config.accepts("Reading"));
    }
}
