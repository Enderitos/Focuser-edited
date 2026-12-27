use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LockScope {
    List,
    Scheduled,
    Override,
}

impl LockScope {
    pub(super) fn selected(control: HWND) -> anyhow::Result<Self> {
        match selection(control, CB_GETCURSEL) {
            Some(0) => Ok(Self::List),
            Some(1) => Ok(Self::Scheduled),
            Some(2) => Ok(Self::Override),
            _ => anyhow::bail!("Choose a protection scope."),
        }
    }

    pub(super) fn protect(
        self,
        list_id: EntityId,
        duration_minutes: Option<u32>,
        lock: Option<LockSetup>,
    ) -> Command {
        match self {
            Self::List => Command::EnableProtection {
                list_id,
                duration_minutes,
                prevent_uninstall: true,
                prevent_service_stop: true,
                prevent_modification: true,
                lock,
            },
            Self::Scheduled => Command::ConfigureScheduledProtection {
                list_id,
                enabled: true,
                lock,
            },
            Self::Override => Command::ProtectIntentionalOverride {
                list_id,
                duration_minutes,
                lock,
            },
        }
    }

    pub(super) fn challenge(self, list_id: EntityId) -> Command {
        if self == Self::Override {
            return Command::RequestIntentionalOverrideUnlockChallenge { list_id };
        }
        Command::RequestUnlockChallenge { list_id }
    }

    pub(super) fn unlock(self, list_id: EntityId, response: String) -> Command {
        if self == Self::Override {
            return Command::UnlockIntentionalOverride { list_id, response };
        }
        Command::UnlockProtection { list_id, response }
    }

    fn description(self, list: &BlockList) -> String {
        let method = |lock: Option<&Lock>| match lock {
            Some(Lock::Password { .. }) => "password",
            Some(Lock::RandomText { .. }) => "typing challenge",
            None => "wait for expiry",
        };
        match self {
            Self::List if list.has_active_protection() => {
                let kind = if list.manual_protection().is_some() {
                    "Manual"
                } else {
                    "Scheduled"
                };
                let end = list
                    .effective_protection()
                    .and_then(|p| p.expires_at)
                    .map_or("until unlocked".into(), |end| {
                        format!(
                            "until {}",
                            end.with_timezone(&chrono::Local)
                                .format("%a %Y-%m-%d %H:%M")
                        )
                    });
                format!(
                    "{kind} protection active {end} ({})",
                    method(list.effective_lock())
                )
            }
            Self::List => "No active list protection.".into(),
            Self::Scheduled => {
                let summary = match list.scheduled_lock_state() {
                    ScheduledLockState::Off => "Scheduled protection is off",
                    ScheduledLockState::Inactive => {
                        "Scheduled protection is outside an active block"
                    }
                    ScheduledLockState::Locked => "Scheduled block is protected",
                    ScheduledLockState::UnlockedForEditing => {
                        "Scheduled block is unlocked for editing"
                    }
                };
                list.scheduled_protection.as_ref().map_or_else(
                    || summary.into(),
                    |p| format!("{summary} ({})", method(p.lock.as_ref())),
                )
            }
            Self::Override => list
                .intentional_override_protection
                .as_ref()
                .filter(|p| p.is_active())
                .map_or(
                    "Override settings are not currently protected.".into(),
                    |p| format!("Override settings protected ({})", method(p.lock.as_ref())),
                ),
        }
    }
}

impl ProtectionForm {
    pub(super) fn build(ui: &Controls) -> anyhow::Result<Self> {
        ui.label("Protection scope", (16, 12, 155, 20))?;
        let scope = ui.combo(
            (174, 10, 452, 150),
            LOCK_SCOPE,
            &[
                "Block list (manual)",
                "Scheduled blocks",
                "Intentional Override settings",
            ],
        )?;
        let state = ui.label("", (16, 43, 610, 38))?;

        ui.label(
            "Duration in minutes (blank = until unlocked, ignored for scheduled blocks)",
            (16, 87, 610, 20),
        )?;
        let duration = ui.edit((16, 110, 145, 24), false, 12)?;
        set_text(duration, "60");
        let method = ui.combo(
            (174, 110, 452, 160),
            0,
            &[
                "Choose an unlock method",
                "Wait for expiry",
                "Password",
                "Typing challenge",
            ],
        )?;
        ui.label("New password", (16, 143, 260, 18))?;
        ui.label("Challenge length", (330, 143, 180, 18))?;
        let password = ui.edit((16, 164, 300, 25), true, 32767)?;
        let length = ui.edit((330, 164, 180, 25), false, 12)?;
        set_text(length, "64");
        ui.button("Apply protection", (16, 198, 150, 27), PROTECT)?;
        ui.button("Remove scheduled", (176, 198, 150, 27), REMOVE_RECURRING)?;
        ui.button("Relock scheduled", (336, 198, 150, 27), RELOCK)?;
        ui.button("Refresh", (496, 198, 130, 27), REFRESH)?;

        ui.label(
            "A manual list lock guards changes, quitting and uninstalling.",
            (16, 231, 610, 20),
        )?;
        ui.button("Get typing challenge", (16, 261, 175, 25), CHALLENGE)?;
        let challenge = ui.multiline((201, 261, 425, 94), true)?;
        ui.label("Type the password or challenge", (16, 365, 610, 18))?;
        let response = ui.child(
            w!("EDIT"),
            "",
            WS_TABSTOP | WS_BORDER | WINDOW_STYLE((ES_AUTOHSCROLL | ES_PASSWORD) as u32),
            (16, 386, 450, 25),
            PROTECTION_RESPONSE,
        )?;
        send(response, EM_SETLIMITTEXT, 32767);
        ui.button("Unlock", (476, 386, 150, 25), UNLOCK)?;
        // SAFETY: Static subclass procedures attach to controls on this thread.
        unsafe {
            anyhow::ensure!(
                SetWindowSubclass(challenge, Some(no_clipboard), 1, 0).as_bool(),
                "Could not protect the challenge control."
            );
            anyhow::ensure!(
                SetWindowSubclass(response, Some(no_clipboard), 2, challenge.0 as usize).as_bool(),
                "Could not configure the unlock control."
            );
            anyhow::ensure!(
                SetWindowSubclass(
                    ui.window,
                    Some(validate_challenge_edit),
                    1,
                    challenge.0 as usize
                )
                .as_bool(),
                "Could not validate typing challenge edits."
            );
        }
        Ok(Self {
            scope,
            method,
            duration,
            password,
            length,
            challenge,
            response,
            state,
        })
    }

    pub(super) fn render(&self, list: &BlockList) {
        if let Ok(scope) = LockScope::selected(self.scope) {
            set_text(self.state, &scope.description(list));
        }
    }

    fn clear_unlock(&self) {
        set_text(self.challenge, "");
        set_text(self.response, "");
        send(self.response, EM_SETPASSWORDCHAR, '●' as usize);
    }

    pub(super) fn apply(
        &self,
        state: &AppState,
        list_id: EntityId,
        action: usize,
    ) -> anyhow::Result<Option<&'static str>> {
        let scope = LockScope::selected(self.scope)?;
        let command = match action {
            LOCK_SCOPE => {
                self.clear_unlock();
                set_text(self.password, "");
                send(self.method, CB_SETCURSEL, 0);
                self.render(&read_list(state, list_id)?);
                return Ok(None);
            }
            PROTECT => {
                let lock = match selection(self.method, CB_GETCURSEL) {
                    Some(1) => None,
                    Some(2) => Some(LockSetup::Password {
                        password: long_text(self.password),
                    }),
                    Some(3) => Some(LockSetup::RandomText {
                        length: number(&read_text(self.length), "Challenge length")?,
                    }),
                    _ => anyhow::bail!("Choose an unlock method."),
                };
                let minutes = if scope == LockScope::Scheduled {
                    None
                } else {
                    optional_number(&read_text(self.duration), "Duration")?
                };
                set_text(self.password, "");
                scope.protect(list_id, minutes, lock)
            }
            REMOVE_RECURRING => Command::ConfigureScheduledProtection {
                list_id,
                enabled: false,
                lock: None,
            },
            RELOCK => Command::RelockScheduledProtection { list_id },
            CHALLENGE => {
                self.clear_unlock();
                let CommandResult::Text(challenge) = execute(state, scope.challenge(list_id))?
                else {
                    anyhow::bail!("Unexpected typing challenge response.");
                };
                set_text(self.challenge, &challenge);
                send(self.response, EM_SETPASSWORDCHAR, 0);
                return Ok(Some("Type the challenge exactly as shown."));
            }
            UNLOCK => {
                let response = long_text(self.response);
                self.clear_unlock();
                scope.unlock(list_id, response)
            }
            _ => return Ok(None),
        };
        execute(state, command)?;
        self.clear_unlock();
        self.render(&read_list(state, list_id)?);
        Ok(Some("Protection updated."))
    }
}

unsafe extern "system" fn validate_challenge_edit(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    challenge: usize,
) -> LRESULT {
    if message == WM_NCDESTROY {
        // SAFETY: This is the registered subclass on the UI thread.
        let _ = unsafe { RemoveWindowSubclass(window, Some(validate_challenge_edit), id) };
    } else if message == WM_COMMAND
        && wparam.0 & 0xffff == PROTECTION_RESPONSE
        && wparam.0 >> 16 == EN_CHANGE as usize
    {
        let response = HWND(lparam.0 as _);
        let challenge = long_text(HWND(challenge as _));
        // SAFETY: Look up the scope combo in the same protection panel.
        if !challenge.is_empty()
            && let Ok(scope) = unsafe { GetDlgItem(window, LOCK_SCOPE as i32) }
            && matches!(
                LockScope::selected(scope),
                Ok(LockScope::List | LockScope::Scheduled)
            )
            && !challenge.starts_with(&long_text(response))
        {
            // EN_CHANGE runs synchronously after the edit. Clearing sends a
            // second notification whose empty response is a valid prefix.
            set_text(response, "");
            send(response, EM_EMPTYUNDOBUFFER, 0);
        }
    }
    // SAFETY: Forward the original notification parameters to the parent procedure.
    unsafe { DefSubclassProc(window, message, wparam, lparam) }
}

unsafe extern "system" fn no_clipboard(
    control: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    challenge: usize,
) -> LRESULT {
    // Challenge text cannot be copied through the edit control. Pasting is
    // blocked in the response while a challenge is shown; passwords can be pasted.
    if message == WM_NCDESTROY {
        // SAFETY: This is the registered subclass on the UI thread.
        let _ = unsafe { RemoveWindowSubclass(control, Some(no_clipboard), id) };
    }
    // SAFETY: Read modifier state for this thread and text length of the
    // sibling edit control. A destroyed sibling returns zero.
    let (ctrl, shift, typing) = unsafe {
        (
            GetKeyState(i32::from(VK_CONTROL.0)) < 0,
            GetKeyState(i32::from(VK_SHIFT.0)) < 0,
            challenge != 0 && GetWindowTextLengthW(HWND(challenge as _)) > 0,
        )
    };
    let key = wparam.0;
    let insert = usize::from(VK_INSERT.0);
    if (id == 1
        && (matches!(message, WM_COPY | WM_CUT | WM_CONTEXTMENU)
            || (message == WM_KEYDOWN && ctrl && matches!(key, 0x43 | 0x58))
            || (message == WM_KEYDOWN && ctrl && key == insert)
            || (message == WM_CHAR && matches!(key, 3 | 24))))
        || (typing
            && (matches!(message, WM_PASTE | WM_CONTEXTMENU)
                || (message == WM_KEYDOWN && ((ctrl && key == 0x56) || (shift && key == insert)))
                || (message == WM_CHAR && key == 22)))
    {
        return LRESULT(0);
    }
    // SAFETY: Forward the parameters received from Win32 unchanged.
    unsafe { DefSubclassProc(control, message, wparam, lparam) }
}
