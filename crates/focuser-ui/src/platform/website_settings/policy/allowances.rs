use super::*;

impl AllowanceForm {
    pub(super) fn build(ui: &Controls, list: Option<&BlockList>) -> anyhow::Result<Self> {
        ui.label(
            "Shared allowance per scheduled block (minutes, blank to turn off)",
            (16, 16, 610, 22),
        )?;
        let shared = ui.edit((16, 43, 130, 25), false, 12)?;
        let save_shared = ui.button("Save shared allowance", (156, 43, 180, 26), SHARED)?;
        let shared_status = ui.label("", (16, 77, 610, 23))?;
        if list.is_none() {
            // SAFETY: These controls belong to this window on the tray thread.
            unsafe {
                let _ = EnableWindow(shared, false);
                let _ = EnableWindow(save_shared, false);
            }
        }
        ui.label("Daily website allowances", (16, 117, 330, 22))?;
        let entries = ui.combo((16, 144, 475, 200), DAILY_SELECT, &[])?;
        ui.button("Refresh", (503, 144, 123, 26), REFRESH)?;
        ui.label("Domain for a new allowance", (16, 187, 310, 20))?;
        ui.label("Daily limit (seconds)", (352, 187, 244, 20))?;
        let target = ui.edit((16, 212, 320, 25), false, 2048)?;
        let seconds = ui.edit((352, 212, 175, 25), false, 12)?;
        let strict = ui.check("Count only focused time", (16, 250, 260, 25))?;
        let enabled = ui.check("Selected allowance enabled", (280, 250, 320, 25))?;
        ui.button("Add domain", (16, 287, 140, 28), CREATE)?;
        ui.button("Save selected", (166, 287, 140, 28), UPDATE)?;
        ui.button("Reset today's use", (316, 287, 150, 28), RESET)?;
        ui.button("Delete selected", (476, 287, 150, 28), DELETE)?;
        ui.label(
            "60 seconds = 1 minute. Refresh to update remaining time.",
            (16, 333, 610, 24),
        )?;
        Ok(Self {
            shared,
            shared_status,
            entries,
            target,
            seconds,
            strict,
            enabled,
            snapshot: Vec::new(),
        })
    }

    pub(super) fn selected(&self) -> Option<&AllowanceStatus> {
        self.snapshot.get(selection(self.entries, CB_GETCURSEL)?)
    }

    fn render_entry(&self) {
        let allowance = self.selected().map(|row| &row.allowance);
        set_text(
            self.seconds,
            &allowance.map_or(1800, |a| a.daily_limit_secs).to_string(),
        );
        check(self.enabled, allowance.is_none_or(|a| a.enabled));
        check(self.strict, allowance.is_some_and(|a| a.strict_mode));
    }

    pub(super) fn reload(
        &mut self,
        state: &AppState,
        list_id: Option<EntityId>,
        preferred: Option<EntityId>,
    ) -> anyhow::Result<()> {
        if let Some(id) = list_id {
            let list = read_list(state, id)?;
            set_text(
                self.shared,
                &list
                    .shared_allowance
                    .as_ref()
                    .map(|config| config.minutes.to_string())
                    .unwrap_or_default(),
            );
            let statuses = if list.shared_allowance.is_some() {
                let CommandResult::SharedAllowanceStatus(statuses) =
                    execute(state, Command::GetSharedAllowanceStatus)?
                else {
                    anyhow::bail!("Unexpected shared allowance response.");
                };
                statuses
            } else {
                Vec::new()
            };
            let message = match statuses.iter().find(|status| status.block_list_id == id) {
                Some(status) if status.active => format!(
                    "Shared time left this block: {} seconds",
                    status.remaining_secs
                ),
                Some(_) => "Shared allowance is outside its scheduled block.".into(),
                None => "Shared allowance is off.".into(),
            };
            set_text(self.shared_status, &message);
        } else {
            set_text(
                self.shared_status,
                "Choose a block list to edit its shared allowance.",
            );
        }
        let CommandResult::Allowances(rows) = execute(state, Command::AllowanceList)? else {
            anyhow::bail!("Unexpected daily allowance response.");
        };
        self.snapshot.clear();
        send(self.entries, CB_RESETCONTENT, 0);
        for row in rows {
            let AllowanceMatch::Domain(domain) = &row.allowance.target else {
                continue;
            };
            let status = if !row.allowance.enabled {
                "disabled".into()
            } else if row.paused_by_shared {
                "paused by shared allowance".into()
            } else {
                format!("{} s left", row.remaining_secs)
            };
            append(self.entries, CB_ADDSTRING, &format!("{domain} ({status})"))?;
            self.snapshot.push(row);
        }
        let index =
            preferred.and_then(|id| self.snapshot.iter().position(|a| a.allowance.id == id));
        send(self.entries, CB_SETCURSEL, index.unwrap_or(0));
        self.render_entry();
        Ok(())
    }

    pub(super) fn apply(
        &mut self,
        state: &AppState,
        list_id: Option<EntityId>,
        action: usize,
    ) -> anyhow::Result<Option<&'static str>> {
        let selected = self.selected().map(|a| a.allowance.id);
        let command = match action {
            DAILY_SELECT => {
                self.render_entry();
                return Ok(None);
            }
            SHARED => shared_command(required_list(list_id)?, &read_text(self.shared))?,
            CREATE => Command::AllowanceCreate {
                target: AllowanceMatch::Domain(read_text(self.target).trim().to_owned()),
                daily_limit_secs: number(&read_text(self.seconds), "Daily limit")?,
                strict_mode: checked(self.strict),
            },
            UPDATE | DELETE | RESET => daily_command(
                selected.ok_or_else(|| anyhow::anyhow!("Select a daily website allowance."))?,
                action,
                &read_text(self.seconds),
                checked(self.strict),
                checked(self.enabled),
            )?,
            _ => return Ok(None),
        };
        let response = execute(state, command)?;
        let preferred = if let CommandResult::Allowance(allowance) = response {
            set_text(self.target, "");
            Some(allowance.id)
        } else {
            selected
        };
        self.reload(state, list_id, preferred)?;
        Ok(Some("Allowance saved."))
    }
}

pub(super) fn shared_command(list_id: EntityId, minutes: &str) -> anyhow::Result<Command> {
    Ok(Command::ConfigureSharedAllowance {
        list_id,
        minutes: optional_number(minutes, "Shared minutes")?,
    })
}

pub(super) fn daily_command(
    id: EntityId,
    action: usize,
    seconds: &str,
    strict_mode: bool,
    enabled: bool,
) -> anyhow::Result<Command> {
    Ok(match action {
        UPDATE => Command::AllowanceUpdate {
            id,
            daily_limit_secs: number(seconds, "Daily limit")?,
            strict_mode,
            enabled,
        },
        DELETE => Command::AllowanceDelete { id },
        RESET => Command::AllowanceResetToday { id },
        _ => anyhow::bail!("Unknown allowance action."),
    })
}
