//! Interface language. The code keeps its English strings as the source; `tr` looks the text
//! up in the table of the chosen language (French, embedded in the binary) and falls back to
//! English when an entry is missing. The language can change at any moment (the next frame is
//! drawn in it).
//!
//! Strings added later without a French entry stay English: run NextIDE with
//! `--dump-untranslated <file>` to collect the ones seen on screen that have none.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    English,
    French,
}

/// What the user chose in Settings > Appearance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    System,
    English,
    French,
}

impl Choice {
    pub const ALL: [Choice; 3] = [Choice::System, Choice::English, Choice::French];

    pub fn id(self) -> &'static str {
        match self {
            Choice::System => "system",
            Choice::English => "en",
            Choice::French => "fr",
        }
    }

    pub fn from_id(id: &str) -> Self {
        Self::ALL.into_iter().find(|c| c.id() == id).unwrap_or(Choice::System)
    }

    /// Shown in its own language, as language pickers do.
    pub fn title(self) -> &'static str {
        match self {
            Choice::System => "System",
            Choice::English => "English",
            Choice::French => "Français",
        }
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);
static RECORD: AtomicBool = AtomicBool::new(false);

pub fn set_language(language: Language) {
    CURRENT.store(matches!(language, Language::French) as u8, Ordering::Relaxed);
}

pub fn current() -> Language {
    if CURRENT.load(Ordering::Relaxed) == 1 { Language::French } else { Language::English }
}

/// The language of a locale name ("fr_FR.UTF-8", "fr-CA", "en_US").
pub fn language_of_locale(locale: &str) -> Option<Language> {
    let code: String = locale.trim().chars().take_while(|c| c.is_ascii_alphabetic()).collect::<String>().to_ascii_lowercase();
    match code.as_str() {
        "" | "c" | "posix" => None,
        "fr" => Some(Language::French),
        _ => Some(Language::English),
    }
}

/// The language of the system, when it can be told without starting a program: the locale
/// variables, then (Windows) the user's locale. `None` on macOS when the variables are unset
/// (see `system_language_slow`).
pub fn system_language() -> Option<Language> {
    for name in ["LC_ALL", "LC_MESSAGES", "LANG", "LANGUAGE"] {
        if let Some(language) = std::env::var(name).ok().as_deref().and_then(language_of_locale) {
            return Some(language);
        }
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
        let mut buffer = [0u16; 85];
        // SAFETY: the buffer outlives the call and its length is given in u16 units.
        let length = unsafe { GetUserDefaultLocaleName(buffer.as_mut_ptr(), buffer.len() as i32) };
        if length > 1 {
            return language_of_locale(&String::from_utf16_lossy(&buffer[..length as usize - 1]));
        }
    }
    if cfg!(target_os = "macos") { None } else { Some(Language::English) }
}

/// macOS apps started from the Finder get no locale variable: the user's locale is asked to
/// `defaults` (a program: call it off the interface thread).
pub fn system_language_slow() -> Language {
    std::process::Command::new("defaults")
        .args(["read", "-g", "AppleLocale"])
        .output()
        .ok()
        .and_then(|o| language_of_locale(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or(Language::English)
}

fn french() -> &'static HashMap<&'static str, &'static str> {
    static TABLE: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    TABLE.get_or_init(|| french_entries().collect())
}

/// Every French entry: the main table, then its extensions (split by area of the interface).
fn french_entries() -> impl Iterator<Item = (&'static str, &'static str)> {
    use super::{i18n_fr, i18n_fr_a, i18n_fr_b, i18n_fr_c};
    [i18n_fr::TABLE, i18n_fr_a::TABLE, i18n_fr_b::TABLE, i18n_fr_c::TABLE].into_iter().flatten().copied()
}

/// The text in the interface language (the English text itself when it has no translation).
pub fn tr(text: &str) -> &str {
    if current() == Language::English || text.is_empty() {
        return text;
    }
    match french().get(text) {
        Some(translated) => translated,
        None => {
            if RECORD.load(Ordering::Relaxed) {
                record_missing(text);
            }
            text
        }
    }
}

/// `tr` for a text that means something else in one place ("Record" is a button and a C# type):
/// the tables may hold an entry `"context|text"`, which is used there instead of the entry for
/// `text`.
pub fn tr_in<'a>(context: &str, text: &'a str) -> &'a str {
    if current() == Language::English || text.is_empty() {
        return text;
    }
    match french().get(format!("{context}|{text}").as_str()) {
        Some(translated) => translated,
        None => tr(text),
    }
}

/// A translated template with `{0}`, `{1}`… replaced by the arguments: `trf("Delete {0}?", &[name])`.
pub fn trf(template: &str, args: &[&str]) -> String {
    let mut text = tr(template).to_string();
    for (index, arg) in args.iter().enumerate() {
        text = text.replace(&format!("{{{index}}}"), arg);
    }
    text
}

fn misses() -> &'static Mutex<BTreeSet<String>> {
    static MISSES: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();
    MISSES.get_or_init(Default::default)
}

fn record_missing(text: &str) {
    // Paths, numbers and code are not interface text.
    let letters = text.chars().filter(|c| c.is_alphabetic()).count();
    // Already French (a translated text with a shortcut added), or not interface text.
    let accented = text.chars().any(|c| c.is_alphabetic() && !c.is_ascii());
    if letters < 2 || accented || !text.chars().any(char::is_lowercase) || text.contains(['/', '\\']) || text.len() > 400 {
        return;
    }
    if let Ok(mut set) = misses().lock() {
        if set.len() < 20_000 {
            set.insert(text.to_string());
        }
    }
}

/// Starts collecting the texts shown without a translation (`--dump-untranslated`).
pub fn record_untranslated(on: bool) {
    RECORD.store(on, Ordering::Relaxed);
}

/// The texts shown so far that have no French entry, sorted.
pub fn untranslated() -> Vec<String> {
    misses().lock().map(|s| s.iter().cloned().collect()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_french_table_is_consistent() {
        // One translation per text: the same text may not be entered twice with two meanings.
        let mut seen: HashMap<&str, &str> = HashMap::new();
        for (english, french) in french_entries() {
            let (english, french) = (&english, &french);
            assert!(seen.insert(*english, *french).is_none(), "{english:?} is in the tables twice");
            assert!(!french.trim().is_empty(), "{english:?} has an empty translation");
            // The same placeholders on both sides, and the ellipsis of a menu entry kept.
            for index in 0..4 {
                let placeholder = format!("{{{index}}}");
                assert_eq!(english.contains(&placeholder), french.contains(&placeholder), "{english:?}: {placeholder}");
            }
            assert_eq!(english.ends_with('…'), french.ends_with('…'), "{english:?} → {french:?}: the ellipsis");
        }
        assert!(seen.len() > 300);
    }

    #[test]
    fn lookups_fall_back_to_english_and_misses_are_collected() {
        // The language is global: one test drives it.
        set_language(Language::French);
        assert_eq!(tr("File"), "Fichier");
        assert_eq!(tr("Go to definition"), "Atteindre la définition");
        assert_eq!(tr("No such string, really"), "No such string, really");
        assert_eq!(trf("Delete {0}?", &["a.cs"]), "Supprimer a.cs ?");
        // The same English text with another meaning in one place.
        assert_eq!(tr("Record"), "Enregistrer");
        assert_eq!(tr_in("template", "Record"), "Record");
        assert_eq!(tr_in("action", "Edit"), "Modifier");
        assert_eq!(tr_in("nowhere", "File"), "Fichier");
        record_untranslated(true);
        tr("Some new label nobody translated");
        tr("/home/me/file.cs");
        tr("42");
        record_untranslated(false);
        let missing = untranslated();
        assert!(missing.contains(&"Some new label nobody translated".to_string()));
        assert!(!missing.iter().any(|m| m.contains('/') || m == "42"));
        set_language(Language::English);
        assert_eq!(tr("File"), "File");
        assert_eq!(language_of_locale("fr_FR.UTF-8"), Some(Language::French));
        assert_eq!(language_of_locale("fr-CA"), Some(Language::French));
        assert_eq!(language_of_locale("en_US"), Some(Language::English));
        assert_eq!(language_of_locale("C"), None);
        assert_eq!(Choice::from_id("fr"), Choice::French);
        assert_eq!(Choice::from_id("?"), Choice::System);
    }
}
