//! Windows file picker and on-demand Settings file operations.

use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf};

use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{ComponentHandle, winit_030::WinitWindowAccessor};
use windows::{
    Win32::{
        Foundation::HWND,
        UI::Controls::Dialogs::{
            CommDlgExtendedError, GetOpenFileNameW, GetSaveFileNameW, OFN_DONTADDTORECENT,
            OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT,
            OFN_PATHMUSTEXIST, OPENFILENAMEW,
        },
    },
    core::{PCWSTR, PWSTR, w},
};

use super::slint_websites::WebsitesWindow;

pub(super) enum Picker {
    Application,
    Import,
    Export,
    Sound,
}

impl Picker {
    pub(super) fn pick(self, view: &WebsitesWindow) -> Result<Option<PathBuf>, String> {
        let mut file = vec![0; 32768];
        let (title, filter) = match self {
            Self::Application => (w!("Choose an executable"), w!("Programs (*.exe)\0*.exe\0")),
            Self::Import => (
                w!("Import Focuser configuration"),
                w!("Focuser configuration (*.json)\0*.json\0"),
            ),
            Self::Export => {
                let name = format!("Focuser-{}.json", chrono::Local::now().format("%Y-%m-%d"));
                for (slot, value) in file.iter_mut().zip(name.encode_utf16()) {
                    *slot = value;
                }
                (
                    w!("Export Focuser configuration"),
                    w!("Focuser configuration (*.json)\0*.json\0"),
                )
            }
            Self::Sound => (
                w!("Choose a focus chime"),
                w!("Audio files\0*.wav;*.mp3;*.ogg;*.flac\0"),
            ),
        };
        let owner = view
            .window()
            .with_winit_window(|window| {
                let handle = window.window_handle().ok()?;
                match handle.as_raw() {
                    RawWindowHandle::Win32(handle) => Some(HWND(handle.hwnd.get() as *mut _)),
                    _ => None,
                }
            })
            .flatten()
            .unwrap_or_default();

        let saving = matches!(self, Self::Export);
        let mut dialog = OPENFILENAMEW {
            lStructSize: size_of::<OPENFILENAMEW>() as u32,
            hwndOwner: owner,
            lpstrFilter: filter,
            nFilterIndex: 1,
            lpstrFile: PWSTR(file.as_mut_ptr()),
            nMaxFile: file.len() as u32,
            lpstrTitle: title,
            lpstrDefExt: if saving { w!("json") } else { PCWSTR::null() },
            Flags: OFN_EXPLORER
                | OFN_NOCHANGEDIR
                | OFN_DONTADDTORECENT
                | OFN_PATHMUSTEXIST
                | if saving {
                    OFN_OVERWRITEPROMPT
                } else {
                    OFN_FILEMUSTEXIST
                },
            ..Default::default()
        };
        // SAFETY: the writable filename buffer, string constants and owner
        // window remain valid for this synchronous modal call.
        let accepted = unsafe {
            if saving {
                GetSaveFileNameW(&mut dialog)
            } else {
                GetOpenFileNameW(&mut dialog)
            }
        };
        if !accepted.as_bool() {
            // SAFETY: called on the thread that just ran the common dialog.
            let code = unsafe { CommDlgExtendedError() }.0;
            return if code == 0 {
                Ok(None)
            } else {
                Err(format!("The Windows file dialog failed ({code:#x})."))
            };
        }
        let end = file
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(file.len());
        let path = PathBuf::from(OsString::from_wide(&file[..end]));
        if saving
            && !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            return Err("Choose a filename ending in .json.".into());
        }
        Ok(Some(path))
    }
}
