//! Track short-lived Win32 menus on the tray thread.

mod dark;
pub(super) use dark::message;

use focuser_common::types::EntityId;
use focuser_core::intentional_override::SiteGrant;
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
        UI::{
            HiDpi::{
                DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
                SetThreadDpiAwarenessContext,
            },
            Shell::{NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect},
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, Result},
};

use super::{OPEN, QUIT, countdown};

pub(super) const CANCEL_ALL: usize = 3;
pub(super) const FIRST_GRANT: usize = 4;

pub(super) struct GrantEntry {
    pub list_id: EntityId,
    pub list_name: String,
    pub grant: SiteGrant,
}

struct Popup(HMENU);

impl Popup {
    fn empty() -> Result<Self> {
        // SAFETY: The menu is private to this thread.
        Ok(Self(unsafe { CreatePopupMenu()? }))
    }

    #[cfg(test)]
    fn new(grants: &[GrantEntry], now_ms: i64) -> Result<Self> {
        Self::from_rows(&rows(grants, now_ms))
    }

    fn from_rows(rows: &[Row]) -> Result<Self> {
        let menu = Self::empty()?;
        for row in rows {
            match &row.action {
                Action::Command(id) => menu.append(MF_STRING, *id, &row.label)?,
                Action::Submenu(children) => {
                    menu.submenu(Self::from_rows(children)?, &row.label)?
                }
                Action::Separator => menu.append(MF_SEPARATOR, 0, "")?,
            }
        }
        Ok(menu)
    }

    fn append(&self, flags: MENU_ITEM_FLAGS, id: usize, label: &str) -> Result<()> {
        // Escape native access-key markup and prevent user list names from
        // inserting an accelerator, line break, or embedded terminator.
        let mut text = Vec::new();
        for ch in label.chars() {
            let ch = if ch.is_control() { ' ' } else { ch };
            if ch == '&' {
                text.push(b'&' as u16);
            }
            text.extend_from_slice(ch.encode_utf16(&mut [0; 2]));
        }
        text.push(0);
        // SAFETY: The UTF-16 buffer is terminated and lives through the call.
        unsafe { AppendMenuW(self.0, flags, id, PCWSTR(text.as_ptr())) }
    }

    fn submenu(&self, child: Self, label: &str) -> Result<()> {
        self.append(MF_POPUP, child.0.0 as usize, label)?;
        // Win32 recursively destroys attached submenus with the parent.
        std::mem::forget(child);
        Ok(())
    }
}

enum Action {
    Command(usize),
    Submenu(Vec<Row>),
    Separator,
}

struct Row {
    label: String,
    action: Action,
}

impl Row {
    fn command(label: impl Into<String>, id: usize) -> Self {
        Self {
            label: label.into(),
            action: Action::Command(id),
        }
    }

    fn separator() -> Self {
        Self {
            label: String::new(),
            action: Action::Separator,
        }
    }
}

fn rows(grants: &[GrantEntry], now_ms: i64) -> Vec<Row> {
    let mut items = vec![Row::command("Open Focuser", OPEN)];
    match grants {
        [] => {}
        [entry] => items.push(Row::command(
            format!("Cancel override for {}", grant_label(&entry.grant, now_ms)),
            FIRST_GRANT,
        )),
        _ => {
            let mut overrides = Vec::new();
            let mut command = FIRST_GRANT;
            for group in grants.chunk_by(|a, b| a.grant.hostname == b.grant.hostname) {
                if let [entry] = group {
                    overrides.push(Row::command(grant_label(&entry.grant, now_ms), command));
                    command += 1;
                    continue;
                }
                let mut host = Vec::new();
                for entry in group {
                    let time = countdown::remaining_label(entry.grant.expires_at_ms, now_ms);
                    let mut name = entry.list_name.clone();
                    if group.iter().filter(|other| other.list_name == name).count() > 1 {
                        name.push_str(&format!(" [{}]", entry.list_id));
                    }
                    host.push(Row::command(format!("{name} ({time} left)"), command));
                    command += 1;
                }
                overrides.push(Row {
                    label: group[0].grant.hostname.clone(),
                    action: Action::Submenu(host),
                });
            }
            overrides.push(Row::separator());
            overrides.push(Row::command("Cancel all overrides", CANCEL_ALL));
            let mut lists = Vec::new();
            for (index, entry) in grants.iter().enumerate() {
                if grants[..index]
                    .iter()
                    .any(|prior| prior.list_id == entry.list_id)
                {
                    continue;
                }
                let count = grants
                    .iter()
                    .filter(|other| other.list_id == entry.list_id)
                    .count();
                if count > 1 {
                    let name = if grants.iter().any(|other| {
                        other.list_id != entry.list_id && other.list_name == entry.list_name
                    }) {
                        format!("{} [{}]", entry.list_name, entry.list_id)
                    } else {
                        entry.list_name.clone()
                    };
                    lists.push(Row::command(
                        format!("{name} ({count} overrides)"),
                        FIRST_GRANT + grants.len() + index,
                    ));
                }
            }
            if !lists.is_empty() {
                overrides.push(Row {
                    label: "Cancel overrides by block list".into(),
                    action: Action::Submenu(lists),
                });
            }
            items.push(Row {
                label: "Cancel override".into(),
                action: Action::Submenu(overrides),
            });
        }
    }
    items.push(Row::separator());
    items.push(Row::command("Quit", QUIT));
    items
}

fn grant_label(grant: &SiteGrant, now_ms: i64) -> String {
    let time = countdown::remaining_label(grant.expires_at_ms, now_ms);
    format!("{} ({time} left)", grant.hostname)
}

impl Drop for Popup {
    fn drop(&mut self) {
        // SAFETY: This is the menu returned by CreatePopupMenu.
        let _ = unsafe { DestroyMenu(self.0) };
    }
}

struct PhysicalDpi(DPI_AWARENESS_CONTEXT);

impl PhysicalDpi {
    fn enter() -> Self {
        // SAFETY: Only the calling thread's context changes, for this scope.
        Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}

impl Drop for PhysicalDpi {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            // SAFETY: Restore the calling thread's original context.
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }
}

pub(super) fn open(window: HWND, icon_id: u32, grants: &[GrantEntry], now_ms: i64) -> usize {
    let _dpi = PhysicalDpi::enter();
    anchor(window, icon_id)
        .and_then(|position| native(window, position, &rows(grants, now_ms)))
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "Could not open the system tray menu");
            0
        })
}

fn anchor(window: HWND, icon_id: u32) -> Result<RECT> {
    let id = NOTIFYICONIDENTIFIER {
        cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
        hWnd: window,
        uID: icon_id,
        ..Default::default()
    };
    // SAFETY: The shell reads the initialized identifier or writes the cursor point.
    unsafe {
        if let Ok(rect) = Shell_NotifyIconGetRect(&id)
            && rect.left < rect.right
            && rect.top < rect.bottom
        {
            return Ok(rect);
        }
        let mut point = POINT::default();
        GetCursorPos(&mut point)?;
        Ok(RECT {
            left: point.x,
            top: point.y,
            right: point.x,
            bottom: point.y,
        })
    }
}

fn native(window: HWND, anchor: RECT, rows: &[Row]) -> Result<usize> {
    if let Some(selection) = track_dark(window, anchor, rows) {
        return Ok(selection);
    }
    let menu = Popup::from_rows(rows)?;
    Ok(track(window, anchor, &menu, TPM_NONOTIFY))
}

fn track_dark(window: HWND, anchor: RECT, rows: &[Row]) -> Option<usize> {
    let mut style = dark::Style::new(window, anchor)?;
    let menu = Popup::from_rows(rows).ok()?;
    style.prepare(menu.0, rows)?;
    let active = match dark::Active::enter(style) {
        Ok(active) => active,
        Err(style) => {
            drop(menu);
            drop(style);
            return None;
        }
    };
    // The synchronous menu loop may request drawing or character navigation.
    let selected = track(window, anchor, &menu, TRACK_POPUP_MENU_FLAGS(0));
    drop(menu);
    drop(active);
    Some(selected)
}

fn track(window: HWND, anchor: RECT, menu: &Popup, options: TRACK_POPUP_MENU_FLAGS) -> usize {
    // SAFETY: Both handles and the exclusion rectangle stay alive through tracking.
    unsafe {
        let foreground_requested = SetForegroundWindow(window);
        #[cfg(not(test))]
        let _ = foreground_requested;
        #[cfg(test)]
        {
            eprintln!(
                "tracking: owner={window:?}, foreground={:?}, requested={foreground_requested:?}",
                GetForegroundWindow()
            );
            windows::Win32::Foundation::SetLastError(windows::Win32::Foundation::WIN32_ERROR(0));
        }
        let placement = TPMPARAMS {
            cbSize: size_of::<TPMPARAMS>() as u32,
            rcExclude: anchor,
        };
        let selected = TrackPopupMenuEx(
            menu.0,
            (TPM_RETURNCMD | options | TPM_RIGHTBUTTON | TPM_VERTICAL | TPM_BOTTOMALIGN).0,
            (anchor.left + anchor.right) / 2,
            anchor.top,
            window,
            Some(&placement),
        );
        #[cfg(test)]
        let last_error = (selected.0 == 0).then(|| windows::Win32::Foundation::GetLastError().0);
        let posted = PostMessageW(window, WM_NULL, WPARAM(0), LPARAM(0));
        #[cfg(not(test))]
        let _ = posted;
        #[cfg(test)]
        eprintln!(
            "tracking: result={}, raw last error={last_error:?}, WM_NULL={posted:?}",
            selected.0
        );
        selected.0 as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_contains_only_open_focuser_and_quit() {
        let menu = Popup::new(&[], 0).unwrap();
        // SAFETY: The popup is alive and Win32 copies its strings into the provided buffer.
        unsafe {
            assert_eq!(GetMenuItemCount(menu.0), 3);
            assert_ne!(GetMenuState(menu.0, 1, MF_BYPOSITION) & MF_SEPARATOR.0, 0);
            for (index, command, label) in [(0, OPEN, "Open Focuser"), (2, QUIT, "Quit")] {
                assert_eq!(GetMenuItemID(menu.0, index as i32), command as u32);
                let mut buffer = [0; 32];
                let length = GetMenuStringW(menu.0, index as u32, Some(&mut buffer), MF_BYPOSITION);
                assert_eq!(String::from_utf16_lossy(&buffer[..length as usize]), label);
            }
        }
    }

    #[test]
    fn repeated_popups_release_their_submenus() {
        let list_id = focuser_common::types::new_id();
        let grants = ["example.com", "other.test"].map(|host| GrantEntry {
            list_id,
            list_name: "Focus".into(),
            grant: SiteGrant {
                hostname: host.into(),
                expires_at_ms: 120_000,
            },
        });
        for _ in 0..64 {
            let menu = Popup::new(&grants, 0).unwrap();
            let root = menu.0;
            // SAFETY: The live menu owns both submenus until it is dropped.
            unsafe {
                let overrides = GetSubMenu(root, 1);
                let lists = GetSubMenu(overrides, 4);
                assert_eq!(GetMenuItemID(lists, 0), (FIRST_GRANT + grants.len()) as u32);
                drop(menu);
                assert!(!IsMenu(root).as_bool());
                assert!(!IsMenu(overrides).as_bool());
                assert!(!IsMenu(lists).as_bool());
            }
        }
    }

    #[test]
    fn popup_groups_overrides_and_keeps_list_commands_distinct() {
        let entry = |host: &str, name: &str, expires_at_ms| GrantEntry {
            list_id: focuser_common::types::new_id(),
            list_name: name.into(),
            grant: SiteGrant {
                hostname: host.into(),
                expires_at_ms,
            },
        };
        let grants = [
            entry("example.com", "Focus & study", 120_000),
            entry("example.com", "Work", 1_000),
            entry("other.test", "Work", 60_000),
        ];
        let single = Popup::new(&grants[..1], 0).unwrap();
        let multiple = Popup::new(&grants, 0).unwrap();
        // SAFETY: Menus and submenus remain owned by the live Popup values.
        unsafe {
            assert_eq!(GetMenuItemID(single.0, 1), FIRST_GRANT as u32);
            let mut buffer = [0; 64];
            let len = GetMenuStringW(single.0, 1, Some(&mut buffer), MF_BYPOSITION);
            assert_eq!(
                String::from_utf16_lossy(&buffer[..len as usize]),
                "Cancel override for example.com (2m left)"
            );
            let overrides = GetSubMenu(multiple.0, 1);
            assert_ne!(
                GetMenuState(multiple.0, 2, MF_BYPOSITION) & MF_SEPARATOR.0,
                0
            );
            assert_eq!(GetMenuItemID(multiple.0, 3), QUIT as u32);
            let same_host = GetSubMenu(overrides, 0);
            assert_eq!(GetMenuItemCount(same_host), 2);
            assert_eq!(GetMenuItemID(same_host, 0), FIRST_GRANT as u32);
            assert_eq!(GetMenuItemID(same_host, 1), FIRST_GRANT as u32 + 1);
            let len = GetMenuStringW(same_host, 0, Some(&mut buffer), MF_BYPOSITION);
            assert_eq!(
                String::from_utf16_lossy(&buffer[..len as usize]),
                "Focus && study (2m left)"
            );
            assert_eq!(GetMenuItemID(overrides, 1), FIRST_GRANT as u32 + 2);
            assert_eq!(GetMenuItemID(overrides, 3), CANCEL_ALL as u32);
            let root = multiple.0;
            drop(multiple);
            assert!(!IsMenu(root).as_bool());
            assert!(!IsMenu(overrides).as_bool());
            assert!(!IsMenu(same_host).as_bool());
        }
    }
}
