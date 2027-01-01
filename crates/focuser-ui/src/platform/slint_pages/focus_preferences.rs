use focuser_common::pomodoro::{PomodoroConfig, PomodoroPreset, presets};
use serde::{Deserialize, Serialize};

pub(crate) const KEY: &str = "native_focus_preferences";

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Preferences {
    pub presets: Vec<PomodoroPreset>,
    pub shortcuts: Vec<u32>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            presets: presets(),
            shortcuts: (1..=4).collect(),
        }
    }
}

impl Preferences {
    pub(crate) fn decode(value: &str) -> Result<Self, String> {
        let prefs: Self = serde_json::from_str(value).map_err(|error| error.to_string())?;
        if prefs.presets.iter().any(|preset| {
            preset.label.trim().is_empty()
                || preset.label.chars().count() > 40
                || preset.config.validate().is_err()
        }) || prefs
            .shortcuts
            .iter()
            .any(|count| !(1..=PomodoroConfig::MAX_CYCLES).contains(count))
            || prefs.shortcuts.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err("Invalid Focus Session preferences.".into());
        }
        Ok(prefs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deleted_defaults_stay_deleted_and_preset_rounds_are_independent() {
        let mut prefs = Preferences::default();
        prefs.presets.remove(1);
        prefs.shortcuts.retain(|&count| count != 4);
        assert_eq!(prefs.shortcuts, [1, 2, 3]);
        prefs.shortcuts.extend([8, 15]);

        let saved = serde_json::to_string(&prefs).unwrap();
        let reloaded = Preferences::decode(&saved).unwrap();
        assert_eq!(reloaded.shortcuts, [1, 2, 3, 8, 15]);
        assert_eq!(reloaded.presets[0].config.cycles_until_long_break, 4);
        assert!(!reloaded.presets.iter().any(|preset| preset.key == "long"));

        prefs.presets.clear();
        prefs.shortcuts.clear();
        let empty = Preferences::decode(&serde_json::to_string(&prefs).unwrap()).unwrap();
        assert!(empty.presets.is_empty() && empty.shortcuts.is_empty());
    }
}
