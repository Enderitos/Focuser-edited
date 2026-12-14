use chrono::Utc;
use focuser_core::intentional_override::ActiveOverrideGrant;
use slint::Model;

use super::super::OverrideGrantRow;
use super::{Page, WebsitesWindow, model};

impl Page {
    pub(super) fn refresh_override_grants(&self, view: &WebsitesWindow) {
        if !view.get_showing_override_grants() {
            return;
        }
        let now = Utc::now();
        let (rows, error) = match self.state.active_override_grants(now) {
            Ok(grants) => (
                grants
                    .into_iter()
                    .filter_map(|grant| display_grant(grant, now.timestamp_millis()))
                    .collect::<Vec<_>>(),
                String::new(),
            ),
            Err(error) => (Vec::new(), error.to_string()),
        };
        if !view
            .get_override_grant_rows()
            .iter()
            .eq(rows.iter().cloned())
        {
            view.set_override_grant_rows(model(rows));
        }
        view.set_override_grant_error(error.into());
    }
}

fn display_grant(grant: ActiveOverrideGrant, now_ms: i64) -> Option<OverrideGrantRow> {
    let left_ms = grant.expires_at_ms.saturating_sub(now_ms);
    if left_ms <= 0 {
        return None;
    }
    let secs = (left_ms as u64).div_ceil(1000);
    let (hours, minutes, seconds) = (secs / 3600, secs / 60 % 60, secs % 60);
    let remaining = if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    };
    Some(OverrideGrantRow {
        hostname: grant.hostname.into(),
        list_name: grant.list_name.into(),
        remaining: remaining.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn countdown_rounds_up_until_the_grant_expires() {
        let display = |now| {
            display_grant(
                ActiveOverrideGrant {
                    hostname: "example.com".into(),
                    list_name: "Focus".into(),
                    expires_at_ms: 3_661_000,
                },
                now,
            )
        };
        assert_eq!(display(0).unwrap().remaining, "1:01:01");
        assert_eq!(display(1001).unwrap().remaining, "1:01:00");
        assert_eq!(display(3_660_999).unwrap().remaining, "0:01");
        assert!(display(3_661_000).is_none());
    }
}
