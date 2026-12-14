//! On-demand schedule, allowance and protection forms. The command engine owns policy.
use super::{ACTION, AppState, CLASS, CLOSE, append, read_text, selection, send, set_text};
use chrono::{NaiveTime, Weekday};
#[cfg(not(feature = "native-slint"))]
use focuser_app::command::LockSetup;
use focuser_app::{Command, CommandResult, execute};
#[cfg(not(feature = "native-slint"))]
use focuser_common::types::{Lock, ScheduledLockState};
use focuser_common::{
    allowance::{AllowanceMatch, AllowanceStatus},
    types::{BlockList, EntityId, TimeSlot},
};
#[cfg(not(feature = "native-slint"))]
use windows::Win32::UI::{
    Controls::EM_SETPASSWORDCHAR,
    Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_INSERT, VK_SHIFT},
    Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
};
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::EM_SETLIMITTEXT, Input::KeyboardAndMouse::EnableWindow,
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

const SAVE_SCHEDULE: usize = 200;
const ALWAYS: usize = 201;
const SHARED: usize = 202;
const CREATE: usize = 203;
const UPDATE: usize = 204;
const DELETE: usize = 205;
const RESET: usize = 206;
const REFRESH: usize = 207;
#[cfg(not(feature = "native-slint"))]
const PROTECT: usize = 208;
#[cfg(not(feature = "native-slint"))]
const REMOVE_RECURRING: usize = 209;
#[cfg(not(feature = "native-slint"))]
const RELOCK: usize = 210;
#[cfg(not(feature = "native-slint"))]
const CHALLENGE: usize = 211;
#[cfg(not(feature = "native-slint"))]
const UNLOCK: usize = 212;
const DAILY_SELECT: usize = 220;
#[cfg(not(feature = "native-slint"))]
const LOCK_SCOPE: usize = 221;

pub(super) fn is_button(id: usize) -> bool {
    #[cfg(not(feature = "native-slint"))]
    if (PROTECT..=UNLOCK).contains(&id) {
        return true;
    }
    (SAVE_SCHEDULE..=REFRESH).contains(&id)
}

pub(super) fn is_selection(id: usize) -> bool {
    #[cfg(not(feature = "native-slint"))]
    if id == LOCK_SCOPE {
        return true;
    }
    id == DAILY_SELECT
}

pub(super) enum PolicyKind {
    Schedule,
    Allowances,
    #[cfg(not(feature = "native-slint"))]
    Protection,
}

pub(super) struct PolicyWindow {
    window: HWND,
    owner: Option<HWND>,
    list_id: Option<EntityId>,
    status: HWND,
    form: Form,
}

enum Form {
    Schedule(HWND),
    Allowances(AllowanceForm),
    #[cfg(not(feature = "native-slint"))]
    Protection(ProtectionForm),
}

struct AllowanceForm {
    shared: HWND,
    shared_status: HWND,
    entries: HWND,
    target: HWND,
    seconds: HWND,
    strict: HWND,
    enabled: HWND,
    snapshot: Vec<AllowanceStatus>,
}

#[cfg(not(feature = "native-slint"))]
struct ProtectionForm {
    scope: HWND,
    method: HWND,
    duration: HWND,
    password: HWND,
    length: HWND,
    challenge: HWND,
    response: HWND,
    state: HWND,
}

impl PolicyWindow {
    pub(super) fn open(
        owner: HWND,
        state: &AppState,
        list_id: Option<EntityId>,
        kind: PolicyKind,
    ) -> anyhow::Result<Self> {
        let selected = list_id.map(|id| read_list(state, id)).transpose()?;
        let title = match kind {
            PolicyKind::Schedule => "Weekly schedule",
            PolicyKind::Allowances => "Website allowances",
            #[cfg(not(feature = "native-slint"))]
            PolicyKind::Protection => "Website protection",
        };
        anyhow::ensure!(
            matches!(kind, PolicyKind::Allowances) || selected.is_some(),
            "Choose or create a block list first."
        );
        let name = selected
            .as_ref()
            .map_or("No list selected", |list| &list.name);
        let caption = wide(&format!("{title} — {name}"));
        // SAFETY: The owner, new window and its controls are on the tray thread.
        let (instance, window) = unsafe {
            let instance = HINSTANCE(GetModuleHandleW(None)?.0);
            let window = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                CLASS,
                PCWSTR(caption.as_ptr()),
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                655,
                521,
                owner,
                None,
                instance,
                None,
            )?;
            (instance, window)
        };
        let build = Controls { window, instance };
        let result = (|| -> anyhow::Result<Self> {
            let form = match kind {
                PolicyKind::Schedule => {
                    build.label(
                        "Enter one local-time slot per line, for example Mon 09:00 17:00.",
                        (16, 16, 610, 20),
                    )?;
                    build.label(
                        "An end time earlier than its start continues into the next day.",
                        (16, 40, 610, 20),
                    )?;
                    let slots = build.multiline((16, 72, 610, 291), false)?;
                    set_text(
                        slots,
                        &schedule_text(
                            selected
                                .as_ref()
                                .and_then(|list| list.schedule.as_ref())
                                .map_or(&[], |schedule| &schedule.time_slots),
                        ),
                    );
                    build.button("Save weekly schedule", (16, 373, 185, 27), SAVE_SCHEDULE)?;
                    build.button("Set always active", (211, 373, 165, 27), ALWAYS)?;
                    Form::Schedule(slots)
                }
                PolicyKind::Allowances => {
                    Form::Allowances(AllowanceForm::build(&build, selected.as_ref())?)
                }
                #[cfg(not(feature = "native-slint"))]
                PolicyKind::Protection => Form::Protection(ProtectionForm::build(&build)?),
            };
            let status = build.label("", (16, 427, 610, 52))?;
            Ok(Self {
                window,
                owner: None,
                list_id,
                status,
                form,
            })
        })();
        let mut panel = match result {
            Ok(panel) => panel,
            Err(error) => {
                // SAFETY: Creation succeeded on this thread and the window has no other owner.
                let _ = unsafe { DestroyWindow(window) };
                return Err(error);
            }
        };
        panel.refresh(state, None)?;
        // SAFETY: The window belongs to the tray thread.
        unsafe {
            if owner != HWND::default() {
                let _ = EnableWindow(owner, false);
                panel.owner = Some(owner);
            }
            let _ = ShowWindow(window, SW_SHOW);
        }
        panel.focus();
        Ok(panel)
    }

    #[cfg(feature = "native-slint")]
    pub(super) fn matches_modern_target(&self, list: EntityId, page: &super::ClassicPage) -> bool {
        use super::ClassicPage;
        self.list_id == Some(list)
            && matches!(
                (&self.form, page),
                (Form::Schedule(_), ClassicPage::Schedule)
            )
    }

    #[cfg(feature = "native-slint")]
    pub(super) fn show_switch_hint(&self) {
        set_text(
            self.status,
            "Close this dialog before opening a different list or policy.",
        );
    }

    pub(super) fn focus(&self) {
        // SAFETY: The window belongs to the tray thread.
        unsafe {
            let _ = SetForegroundWindow(self.window);
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.window != HWND::default()
    }

    fn close(&mut self) {
        if self.is_open() {
            // SAFETY: The window and controls belong to the tray thread.
            unsafe {
                if let Some(owner) = self.owner.take() {
                    let _ = EnableWindow(owner, true);
                }
                let _ = DestroyWindow(self.window);
            }
            self.window = HWND::default();
        }
    }

    pub(super) fn handle(&mut self, message: &MSG, state: &AppState) -> bool {
        if message.hwnd == self.window {
            match message.message {
                CLOSE => {
                    self.close();
                    return true;
                }
                ACTION => {
                    match self.apply(state, message.wParam.0) {
                        Ok(Some(note)) => set_text(self.status, note),
                        Err(error) => set_text(self.status, &error.to_string()),
                        Ok(None) => set_text(self.status, ""),
                    }
                    return true;
                }
                _ => {}
            }
        }
        // SAFETY: Restrict dialog navigation to the panel and its controls.
        unsafe {
            (message.hwnd == self.window || IsChild(self.window, message.hwnd).as_bool())
                && IsDialogMessageW(self.window, message).as_bool()
        }
    }

    fn refresh(&mut self, state: &AppState, preferred: Option<EntityId>) -> anyhow::Result<()> {
        match &mut self.form {
            Form::Schedule(_) => {}
            Form::Allowances(form) => form.reload(state, self.list_id, preferred)?,
            #[cfg(not(feature = "native-slint"))]
            Form::Protection(form) => {
                if let Some(id) = self.list_id {
                    form.render(&read_list(state, id)?);
                }
            }
        }
        Ok(())
    }

    fn apply(&mut self, state: &AppState, action: usize) -> anyhow::Result<Option<&'static str>> {
        let list_id = self.list_id;
        if action == REFRESH {
            let preferred = match &self.form {
                Form::Allowances(form) => form.selected().map(|a| a.allowance.id),
                _ => None,
            };
            self.refresh(state, preferred)?;
            return Ok(None);
        }
        match &mut self.form {
            Form::Schedule(input) if matches!(action, SAVE_SCHEDULE | ALWAYS) => {
                let id = required_list(list_id)?;
                let command = schedule_command(id, &long_text(*input), action == ALWAYS)?;
                execute(state, command)?;
                if action == ALWAYS {
                    set_text(*input, "");
                }
                Ok(Some("Schedule saved."))
            }
            Form::Allowances(form) => form.apply(state, list_id, action),
            #[cfg(not(feature = "native-slint"))]
            Form::Protection(form) => form.apply(state, required_list(list_id)?, action),
            _ => Ok(None),
        }
    }
}

impl Drop for PolicyWindow {
    fn drop(&mut self) {
        self.close();
    }
}

fn required_list(id: Option<EntityId>) -> anyhow::Result<EntityId> {
    id.ok_or_else(|| anyhow::anyhow!("Choose a block list first."))
}

pub(super) fn read_list(state: &AppState, id: EntityId) -> anyhow::Result<BlockList> {
    let CommandResult::BlockLists(lists) = execute(state, Command::ListBlockLists)? else {
        anyhow::bail!("Unexpected block list response.");
    };
    lists
        .into_iter()
        .find(|list| list.id == id)
        .ok_or_else(|| anyhow::anyhow!("This block list no longer exists."))
}

fn schedule_text(slots: &[TimeSlot]) -> String {
    slots
        .iter()
        .map(|slot| format!("{} {} {}", slot.day, slot.start, slot.end))
        .collect::<Vec<_>>()
        .join("\r\n")
}

fn schedule_command(list_id: EntityId, text: &str, always_active: bool) -> anyhow::Result<Command> {
    let mut slots = Vec::new();
    if !always_active {
        for (index, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let mut parts = line.split_whitespace();
            let day = parts.next().and_then(|day| day.parse::<Weekday>().ok());
            let start = parts.next().and_then(parse_time);
            let end = parts.next().and_then(parse_time);
            match (day, start, end, parts.next()) {
                (Some(day), Some(start), Some(end), None) => {
                    slots.push(TimeSlot { day, start, end })
                }
                _ => anyhow::bail!(
                    "Line {} must contain a weekday, start time and end time.",
                    index + 1
                ),
            }
        }
        anyhow::ensure!(
            !slots.is_empty(),
            "Enter at least one slot or choose Set always active."
        );
    }
    Ok(Command::UpdateSchedule {
        list_id,
        slots,
        always_active,
    })
}

fn parse_time(value: &str) -> Option<NaiveTime> {
    value
        .parse()
        .or_else(|_| NaiveTime::parse_from_str(value, "%H:%M"))
        .ok()
}

#[cfg(not(feature = "native-slint"))]
fn optional_number(text: &str, name: &str) -> anyhow::Result<Option<u32>> {
    if text.trim().is_empty() {
        Ok(None)
    } else {
        Ok(Some(number(text, name)?))
    }
}

fn number(text: &str, name: &str) -> anyhow::Result<u32> {
    text.trim()
        .parse()
        .map_err(|_| anyhow::anyhow!("{name} must be a whole number."))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn long_text(window: HWND) -> String {
    // SAFETY: A caller-owned buffer gets the text from a control on this thread.
    unsafe {
        let mut text = vec![0; GetWindowTextLengthW(window).max(0) as usize + 1];
        let len = GetWindowTextW(window, &mut text).max(0) as usize;
        String::from_utf16_lossy(&text[..len])
    }
}

type Rect = (i32, i32, i32, i32);

struct Controls {
    window: HWND,
    instance: HINSTANCE,
}

impl Controls {
    fn child(
        &self,
        class: PCWSTR,
        text: &str,
        style: WINDOW_STYLE,
        (x, y, width, height): Rect,
        id: usize,
    ) -> windows::core::Result<HWND> {
        let text = wide(text);
        // SAFETY: The string lives through creation, and these controls are owned by the tray thread.
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class,
                PCWSTR(text.as_ptr()),
                WS_CHILD | WS_VISIBLE | style,
                x,
                y,
                width,
                height,
                self.window,
                HMENU(id as _),
                self.instance,
                None,
            )
        }
    }

    fn label(&self, text: &str, rect: Rect) -> windows::core::Result<HWND> {
        self.child(w!("STATIC"), text, WINDOW_STYLE::default(), rect, 0)
    }

    fn button(&self, text: &str, rect: Rect, id: usize) -> windows::core::Result<HWND> {
        self.child(w!("BUTTON"), text, WS_TABSTOP, rect, id)
    }

    fn check(&self, text: &str, rect: Rect) -> windows::core::Result<HWND> {
        self.child(
            w!("BUTTON"),
            text,
            WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
            rect,
            0,
        )
    }

    fn edit(&self, rect: Rect, password: bool, limit: usize) -> windows::core::Result<HWND> {
        let style = ES_AUTOHSCROLL | if password { ES_PASSWORD } else { 0 };
        let edit = self.child(
            w!("EDIT"),
            "",
            WS_TABSTOP | WS_BORDER | WINDOW_STYLE(style as u32),
            rect,
            0,
        )?;
        send(edit, EM_SETLIMITTEXT, limit);
        Ok(edit)
    }

    fn multiline(&self, rect: Rect, readonly: bool) -> windows::core::Result<HWND> {
        let style =
            ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN | if readonly { ES_READONLY } else { 0 };
        let edit = self.child(
            w!("EDIT"),
            "",
            WS_TABSTOP | WS_BORDER | WS_VSCROLL | WINDOW_STYLE(style as u32),
            rect,
            0,
        )?;
        send(edit, EM_SETLIMITTEXT, 0);
        Ok(edit)
    }

    #[cfg(not(feature = "native-slint"))]
    fn combo(&self, rect: Rect, id: usize, choices: &[&str]) -> anyhow::Result<HWND> {
        let combo = self.child(
            w!("COMBOBOX"),
            "",
            WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST as u32),
            rect,
            id,
        )?;
        for text in choices {
            append(combo, CB_ADDSTRING, text)?;
        }
        send(combo, CB_SETCURSEL, 0);
        Ok(combo)
    }
}

fn checked(control: HWND) -> bool {
    send(control, BM_GETCHECK, 0) == 1
}

fn check(control: HWND, value: bool) {
    send(control, BM_SETCHECK, usize::from(value));
}

mod allowances;
#[cfg(not(feature = "native-slint"))]
mod protection;
#[cfg(test)]
mod tests;
