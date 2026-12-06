//! The user's changes to a keymap preset (Settings > Keymap). Each action — a command of the
//! IDE by its name, or an external tool as `tool:<plugin>/<tool>` — that the user changed gets
//! the full list of its shortcuts, which replaces the preset's own. Every preset keeps its own
//! overrides: switching from Rider to VS Code and back finds the Rider changes again.
//!
//! Shortcuts are the keymap's labels ("Ctrl+K Ctrl+D", "Shift+F6"); the keymap normalizes them
//! before they get here, so comparing strings is enough.

use std::collections::BTreeMap;

/// The settings key of a preset's overrides (a JSON object, action id → shortcuts).
pub fn settings_key(preset_id: &str) -> String {
    format!("{}{preset_id}", super::db::keys::KEYMAP_OVERRIDES_PREFIX)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyOverrides {
    map: BTreeMap<String, Vec<String>>,
}

impl KeyOverrides {
    /// Reads what `to_json` wrote; anything unreadable is ignored (never an error at start-up).
    pub fn from_json(text: &str) -> Self {
        let mut map = BTreeMap::new();
        if let Ok(serde_json::Value::Object(object)) = serde_json::from_str::<serde_json::Value>(text) {
            for (action, shortcuts) in object {
                if let serde_json::Value::Array(items) = shortcuts {
                    let list: Vec<String> = items.iter().filter_map(|v| v.as_str()).map(str::to_string).filter(|s| !s.trim().is_empty()).collect();
                    map.insert(action, list);
                }
            }
        }
        Self { map }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(&self.map).unwrap_or_else(|_| "{}".into())
    }

    /// The shortcuts the user gave an action, if they changed it (an empty list removes them all).
    pub fn get(&self, action: &str) -> Option<&[String]> {
        self.map.get(action).map(Vec::as_slice)
    }

    pub fn is_overridden(&self, action: &str) -> bool {
        self.map.contains_key(action)
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn actions(&self) -> impl Iterator<Item = &str> {
        self.map.keys().map(String::as_str)
    }

    /// Gives an action these shortcuts (duplicates dropped, order kept). The same list as the
    /// preset's is no override at all.
    pub fn set(&mut self, action: &str, shortcuts: Vec<String>, defaults: &[String]) {
        let mut list: Vec<String> = Vec::new();
        for shortcut in shortcuts {
            if !shortcut.trim().is_empty() && !list.contains(&shortcut) {
                list.push(shortcut);
            }
        }
        if list == defaults {
            self.map.remove(action);
        } else {
            self.map.insert(action.to_string(), list);
        }
    }

    /// Adds a shortcut after the action's current ones.
    pub fn add(&mut self, action: &str, shortcut: &str, current: &[String], defaults: &[String]) {
        let mut list = current.to_vec();
        list.push(shortcut.to_string());
        self.set(action, list, defaults);
    }

    /// Removes one shortcut of the action.
    pub fn remove(&mut self, action: &str, shortcut: &str, current: &[String], defaults: &[String]) {
        let list = current.iter().filter(|s| *s != shortcut).cloned().collect();
        self.set(action, list, defaults);
    }

    /// Back to the preset's shortcuts.
    pub fn reset(&mut self, action: &str) {
        self.map.remove(action);
    }

    pub fn clear(&mut self) {
        self.map.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn add_remove_reset_and_back_to_defaults() {
        let defaults = list(&["Shift+Alt+F"]);
        let mut overrides = KeyOverrides::default();
        overrides.add("Format", "Ctrl+Alt+L", &defaults, &defaults);
        assert_eq!(overrides.get("Format"), Some(&list(&["Shift+Alt+F", "Ctrl+Alt+L"])[..]));
        // Adding the same one twice keeps one.
        let current = overrides.get("Format").unwrap().to_vec();
        overrides.add("Format", "Ctrl+Alt+L", &current, &defaults);
        assert_eq!(overrides.get("Format").unwrap().len(), 2);
        // Removing the added one gives the preset's list again: no override left.
        let current = overrides.get("Format").unwrap().to_vec();
        overrides.remove("Format", "Ctrl+Alt+L", &current, &defaults);
        assert!(!overrides.is_overridden("Format") && overrides.is_empty());
        // Removing the preset's shortcut is an override with no shortcut at all.
        overrides.remove("Format", "Shift+Alt+F", &defaults, &defaults);
        assert_eq!(overrides.get("Format"), Some(&[][..]));
        overrides.reset("Format");
        assert!(overrides.get("Format").is_none());
    }

    #[test]
    fn json_round_trip_keeps_empty_lists_and_ignores_garbage() {
        let mut overrides = KeyOverrides::default();
        overrides.set("Format", list(&["Ctrl+K Ctrl+F", "F7"]), &list(&["Shift+Alt+F"]));
        overrides.set("DeleteLine", vec![], &list(&["Ctrl+Shift+K"]));
        overrides.set("tool:user/Grep", list(&["Ctrl+Alt+G"]), &[]);
        let json = overrides.to_json();
        let back = KeyOverrides::from_json(&json);
        assert_eq!(back, overrides);
        assert_eq!(back.get("DeleteLine"), Some(&[][..]));
        assert_eq!(back.actions().collect::<Vec<_>>(), ["DeleteLine", "Format", "tool:user/Grep"]);
        assert!(KeyOverrides::from_json("not json").is_empty());
        assert_eq!(KeyOverrides::from_json(r#"{"Save": ["Ctrl+S", 3, ""], "Bad": "x"}"#).get("Save"), Some(&list(&["Ctrl+S"])[..]));
        assert_eq!(settings_key("rider"), "ui.keymap.overrides:rider");
    }
}
