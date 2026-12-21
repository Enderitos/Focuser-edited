//! Text representation of precise weekly schedule slots for both native UIs.
use chrono::{NaiveTime, Weekday};
use focuser_app::Command;
use focuser_common::types::{EntityId, TimeSlot};

pub(super) fn schedule_text(slots: &[TimeSlot]) -> String {
    slots
        .iter()
        .map(|slot| format!("{} {} {}", slot.day, slot.start, slot.end))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn schedule_command(
    list_id: EntityId,
    text: &str,
    always_active: bool,
) -> anyhow::Result<Command> {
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
