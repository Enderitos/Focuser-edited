//! Formatting and deadlines for the native tray's IOV presentation.
use chrono::{DateTime, Datelike, Local};
use focuser_core::intentional_override::SiteGrant;

const SECOND: i64 = 1_000;
const MINUTE: i64 = 60 * SECOND;
const LAST_MINUTE_LABEL: i64 = 99 * MINUTE;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;
const TOOLTIP_LIMIT: usize = 127; // NOTIFYICONDATAW::szTip, reserving the NUL

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tone {
    Purple,
    Orange,
    Red,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Digits {
    pub text: String,
    pub tone: Tone,
}

pub(super) struct Countdown {
    pub digits: Digits,
    pub tooltip: String,
    pub wake_in_ms: i64,
}

struct Remaining {
    value: i64,
    unit: i64,
}

pub(super) fn remaining_label(expires_at_ms: i64, now_ms: i64) -> String {
    Remaining::new(expires_at_ms.saturating_sub(now_ms)).label(true)
}

impl Remaining {
    fn new(ms: i64) -> Self {
        let (value, unit) = match ms {
            DAY.. => (ms / DAY, DAY),
            ms if ms > LAST_MINUTE_LABEL => (ms / HOUR, HOUR),
            MINUTE.. => (1 + (ms - 1) / MINUTE, MINUTE),
            _ => (1 + (ms - 1) / SECOND, SECOND),
        };
        Self { value, unit }
    }

    fn next_change(&self, ms: i64) -> i64 {
        match self.unit {
            DAY => ms % DAY + 1,
            HOUR if self.value == 1 => ms - LAST_MINUTE_LABEL,
            HOUR => ms % HOUR + 1,
            MINUTE if self.value == 1 => ms - MINUTE + 1,
            _ => ms - (self.value - 1) * self.unit,
        }
    }

    fn label(&self, with_units: bool) -> String {
        let suffix = match self.unit {
            DAY => "d",
            HOUR => "h",
            MINUTE if with_units => "m",
            SECOND if with_units => "s",
            _ => "",
        };
        format!("{}{suffix}", self.value)
    }
}

impl Countdown {
    pub(super) fn new(grants: &[SiteGrant], now_ms: i64) -> Option<Self> {
        let mut grants: Vec<_> = grants
            .iter()
            .filter(|grant| grant.expires_at_ms > now_ms)
            .collect();
        grants.sort_unstable_by(|a, b| {
            (a.expires_at_ms, &a.hostname).cmp(&(b.expires_at_ms, &b.hostname))
        });
        grants.dedup();

        let ms = grants.first()?.expires_at_ms.saturating_sub(now_ms);
        let remaining = Remaining::new(ms);
        let (tone, color_change) = if ms < 15 * SECOND {
            (Tone::Red, ms)
        } else if ms < MINUTE {
            (Tone::Orange, ms - 15 * SECOND + 1)
        } else {
            (Tone::Purple, ms - MINUTE + 1)
        };
        let text = if remaining.unit == DAY && remaining.value > 99 {
            "99d+".to_owned()
        } else {
            remaining.label(false)
        };

        let mut lines = Vec::new();
        let mut used = 0;
        let mut wake_in_ms = ms.min(color_change);
        for grant in &grants {
            let ms = grant.expires_at_ms.saturating_sub(now_ms);
            let remaining = Remaining::new(ms);
            let time = remaining.label(true);
            let others = grants.len() - lines.len() - 1;
            let separator = usize::from(!lines.is_empty());
            let budget = TOOLTIP_LIMIT.saturating_sub(used + separator + more_sites(others).len());
            let mut line = format!("{}  {time}", grant.hostname);
            if line.encode_utf16().count() > budget {
                if !lines.is_empty() {
                    break;
                }
                // Leave room for the countdown even if the first hostname is long.
                let mut left = budget - time.len() - 3;
                let host: String = grant
                    .hostname
                    .chars()
                    .take_while(|ch| {
                        if ch.len_utf16() > left {
                            return false;
                        }
                        left -= ch.len_utf16();
                        true
                    })
                    .collect();
                line = format!("{host}…  {time}");
            }
            used += separator + line.encode_utf16().count();
            lines.push(line);
            wake_in_ms = wake_in_ms.min(remaining.next_change(ms));
        }

        let more = more_sites(grants.len() - lines.len());
        let mut spare = TOOLTIP_LIMIT - used - more.len();
        for (line, grant) in lines.iter_mut().zip(&grants) {
            if let Some(expiry) = local_expiry(grant.expires_at_ms) {
                let exact = format!(" (until {expiry})");
                if exact.len() <= spare {
                    line.push_str(&exact);
                    spare -= exact.len();
                }
            }
        }
        let tooltip = lines.join("\n") + &more;

        Some(Self {
            digits: Digits { text, tone },
            tooltip,
            wake_in_ms,
        })
    }
}

fn more_sites(count: usize) -> String {
    if count == 0 {
        String::new()
    } else {
        format!("\n+{count} more")
    }
}

fn local_expiry(ms: i64) -> Option<String> {
    let utc = DateTime::from_timestamp_millis(ms)?;
    // Far-future grants can reach Chrono's upper limit. Display those in UTC
    // instead of asking Windows for local time zone rules outside its range.
    if utc.year() > 9999 {
        return Some(utc.format("%Y-%m-%d %H:%M:%S UTC").to_string());
    }
    Some(
        utc.with_timezone(&Local)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(hostname: &str, expires_at_ms: i64) -> SiteGrant {
        SiteGrant {
            hostname: hostname.into(),
            expires_at_ms,
        }
    }

    fn at(ms: i64) -> Countdown {
        Countdown::new(&[grant("example.com", ms)], 0).unwrap()
    }

    #[test]
    fn formats_rounded_units_and_strict_color_thresholds() {
        for (ms, text, tone, wake) in [
            (2 * DAY, "2d", Tone::Purple, 1),
            (DAY + 1, "1d", Tone::Purple, 2),
            (DAY, "1d", Tone::Purple, 1),
            (DAY - 1, "23h", Tone::Purple, HOUR),
            (2 * HOUR + 1, "2h", Tone::Purple, 2),
            (2 * HOUR - 1, "1h", Tone::Purple, 21 * MINUTE - 1),
            (LAST_MINUTE_LABEL + 1, "1h", Tone::Purple, 1),
            (LAST_MINUTE_LABEL, "99", Tone::Purple, MINUTE),
            (70 * MINUTE, "70", Tone::Purple, MINUTE),
            (41 * MINUTE + 1, "42", Tone::Purple, 1),
            (MINUTE, "1", Tone::Purple, 1),
            (MINUTE - 1, "60", Tone::Orange, 999),
            (29 * SECOND + 1, "30", Tone::Orange, 1),
            (15 * SECOND, "15", Tone::Orange, 1),
            (15 * SECOND - 1, "15", Tone::Red, 999),
            (1, "1", Tone::Red, 1),
        ] {
            let view = at(ms);
            assert_eq!(view.digits.text, text, "{ms}");
            assert_eq!(view.digits.tone, tone, "{ms}");
            assert_eq!(view.wake_in_ms, wake, "{ms}");
        }
        assert_eq!(at(i64::MAX).digits.text, "99d+");
        assert!(
            at(DateTime::<chrono::Utc>::MAX_UTC.timestamp_millis())
                .tooltip
                .contains("UTC")
        );
    }

    #[test]
    fn selects_soonest_grant_and_schedules_tooltip_changes() {
        let now = 10 * SECOND;
        let view = Countdown::new(
            &[
                grant("later.test", now + 69 * MINUTE + 1),
                grant("soon.test", now + 42 * MINUTE),
                grant("expired.test", now),
                grant("expired-earlier.test", now - 1),
                grant("soon.test", now + 42 * MINUTE),
            ],
            now,
        )
        .unwrap();
        assert_eq!(view.digits.text, "42");
        assert_eq!(view.wake_in_ms, 1);
        assert!(view.tooltip.starts_with("soon.test  42m"));
        assert!(view.tooltip.contains("later.test  70m"));
        assert!(!view.tooltip.contains("expired"));
        assert_eq!(view.tooltip.matches("soon.test").count(), 1);
        assert!(Countdown::new(&[grant("expired.test", now)], now).is_none());
    }

    #[test]
    fn tooltip_fits_windows_buffer_and_reports_omitted_sites() {
        let mut grants = vec![grant(&"🌐".repeat(100), SECOND)];
        grants.extend((2..10).map(|n| grant("later.example", n * SECOND)));
        let tooltip = Countdown::new(&grants, 0).unwrap().tooltip;
        assert!(tooltip.encode_utf16().count() <= TOOLTIP_LIMIT);
        assert!(tooltip.contains("…  1s\n+8 more"));
    }
}
