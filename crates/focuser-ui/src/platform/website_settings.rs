//! On-demand website management. All mutations use the shared command engine.
use focuser_app::{Command, CommandResult, execute};
use focuser_common::types::{BlockList, EntityId, WebsiteMatchType};
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
        Graphics::Gdi::{COLOR_WINDOW, HBRUSH},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::EM_SETLIMITTEXT, Input::KeyboardAndMouse::SetFocus, WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

use crate::AppState;

mod policy;
use policy::{PolicyKind, PolicyWindow};

#[cfg(feature = "native-slint")]
pub(super) enum ClassicPage {
    Schedule,
}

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
#[cfg(not(feature = "native-slint"))]
const PROTECTION: usize = 109;
fn policy_kind(action: usize) -> Option<PolicyKind> {
    match action {
        SCHEDULE => Some(PolicyKind::Schedule),
        ALLOWANCES if !cfg!(feature = "native-slint") => Some(PolicyKind::Allowances),
        #[cfg(not(feature = "native-slint"))]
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
    #[cfg(not(feature = "native-slint"))]
    question: HWND,
    #[cfg(not(feature = "native-slint"))]
    answer: HWND,
    #[cfg(not(feature = "native-slint"))]
    override_enabled: HWND,
    status: HWND,
    snapshot: Vec<BlockList>,
    policy: Option<PolicyWindow>,
    #[cfg(feature = "native-slint")]
    override_settings_request: Option<EntityId>,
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

                #[cfg(not(feature = "native-slint"))]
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
                    let answer = edit((16, 456, 435, 25), WINDOW_STYLE(ES_PASSWORD as u32))?;
                    button(w!("Save override"), (465, 456, 172, 26), SAVE_OVERRIDE)?;
                    (override_enabled, question, answer)
                };
                #[cfg(feature = "native-slint")]
                button(
                    w!("Intentional Override settings…"),
                    (16, 350, 260, 28),
                    SAVE_OVERRIDE,
                )?;
                button(w!("Schedule…"), (16, 501, 150, 26), SCHEDULE)?;
                #[cfg(not(feature = "native-slint"))]
                button(w!("Allowances…"), (176, 501, 150, 26), ALLOWANCES)?;
                #[cfg(not(feature = "native-slint"))]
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
                    #[cfg(not(feature = "native-slint"))]
                    question,
                    #[cfg(not(feature = "native-slint"))]
                    answer,
                    #[cfg(not(feature = "native-slint"))]
                    override_enabled,
                    status,
                    snapshot: Vec::new(),
                    policy: None,
                    #[cfg(feature = "native-slint")]
                    override_settings_request: None,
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

    #[cfg(feature = "native-slint")]
    pub(super) fn open_from_modern(&mut self, state: &AppState, list: EntityId, page: ClassicPage) {
        if let Some(policy) = &self.policy {
            if !policy.matches_modern_target(list, &page) {
                policy.show_switch_hint();
            }
            policy.focus();
            return;
        }
        self.reload(state, Some(list));
        self.focus();
        if self.selected().is_none_or(|selected| selected.id != list) {
            set_text(self.status, "The requested list no longer exists.");
            return;
        }
        let action = match page {
            ClassicPage::Schedule => SCHEDULE,
        };
        if let Err(error) = self.apply(state, action) {
            set_text(self.status, &error);
        }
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
        self.snapshot.clear();
        send(self.lists, CB_RESETCONTENT, 0);
        let result = execute(state, Command::ListBlockLists);
        let status = match result {
            Ok(CommandResult::BlockLists(lists)) => {
                let mut failed = false;
                for list in lists {
                    if append(self.lists, CB_ADDSTRING, &list.name).is_err() {
                        failed = true;
                        break;
                    }
                    self.snapshot.push(list);
                }
                let index =
                    preferred.and_then(|id| self.snapshot.iter().position(|list| list.id == id));
                send(self.lists, CB_SETCURSEL, index.unwrap_or(0));
                if failed {
                    String::from("Could not display every block list.")
                } else {
                    String::new()
                }
            }
            Err(error) => error.to_string(),
            _ => String::from("Unexpected block list response."),
        };
        self.render_list();
        if !status.is_empty() {
            set_text(self.status, &status);
        }
    }

    #[cfg(feature = "native-slint")]
    pub(super) fn take_override_settings_request(&mut self) -> Option<EntityId> {
        self.override_settings_request.take()
    }

    fn render_list(&self) {
        send(self.rules, LB_RESETCONTENT, 0);
        #[cfg(not(feature = "native-slint"))]
        set_text(self.answer, "");
        set_text(self.status, "");
        let list = self.selected();
        set_text(
            self.toggle,
            if list.is_some_and(|list| list.enabled) {
                "Disable list"
            } else {
                "Enable list"
            },
        );
        #[cfg(not(feature = "native-slint"))]
        {
            let config = list.and_then(|list| list.intentional_override.as_ref());
            set_text(self.question, config.map_or("", |config| &config.question));
            send(
                self.override_enabled,
                BM_SETCHECK,
                if config.is_some_and(|config| config.enabled) {
                    1
                } else {
                    0
                },
            );
        }
        if let Some(list) = list {
            for rule in &list.websites {
                let (kind, value) = match &rule.match_type {
                    WebsiteMatchType::Domain(value) => ("Domain", value.as_str()),
                    WebsiteMatchType::Keyword(value) => ("Keyword", value.as_str()),
                    WebsiteMatchType::Wildcard(value) => ("Wildcard", value.as_str()),
                    WebsiteMatchType::UrlPath(value) => ("URL path", value.as_str()),
                    WebsiteMatchType::EntireInternet => ("Entire internet", ""),
                };
                let suffix = if rule.enabled { "" } else { " (disabled)" };
                if append(
                    self.rules,
                    LB_ADDSTRING,
                    &format!("{kind}: {value}{suffix}"),
                )
                .is_err()
                {
                    set_text(self.status, "Could not display every rule.");
                    break;
                }
            }
            self.render_list_status(list);
        }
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
            LIST => self.render_list(),
            RELOAD => self.reload(state, current),
            #[cfg(feature = "native-slint")]
            SAVE_OVERRIDE => {
                self.override_settings_request =
                    Some(current.ok_or_else(|| "Choose or create a block list.".to_owned())?);
            }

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
                    #[cfg(not(feature = "native-slint"))]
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

#[cfg(not(feature = "native-slint"))]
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

#[cfg(all(test, not(feature = "native-slint")))]
mod tests {
    use super::*;
    use focuser_core::{BlockEngine, Database};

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
