//! Keyboard shortcuts: the list of actions, their default keys, the
//! operator's own keys (`gui.json` → `keys`) and conflict checks. Pure
//! logic; the window passes key presses in (`bridge::hotkeys`).

use std::collections::BTreeMap;
use std::fmt;

/// An action that can have a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Action {
    pub id: &'static str,
    pub label: &'static str,
    pub group: Group,
    /// Default key ("" = none).
    pub default: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Navigation,
    Editing,
    Air,
}

impl Group {
    pub fn title(self) -> &'static str {
        match self {
            Group::Navigation => "Разделы",
            Group::Editing => "Работа с экраном",
            Group::Air => "Эфир",
        }
    }
}

const fn a(id: &'static str, label: &'static str, group: Group, default: &'static str) -> Action {
    Action { id, label, group, default }
}

use Group::*;

/// Every action, in the order of the settings screen. Section actions are
/// `nav:<section id>`.
pub const ACTIONS: &[Action] = &[
    a("nav:home", "Главная", Navigation, "Ctrl+1"),
    a("nav:air", "Эфир", Navigation, "Ctrl+2"),
    a("nav:playlists", "Плейлисты", Navigation, "Ctrl+3"),
    a("nav:library", "Медиатека", Navigation, "Ctrl+4"),
    a("nav:scenes", "Сцены", Navigation, "Ctrl+5"),
    a("nav:schedule", "Сетка вещания", Navigation, "Ctrl+6"),
    a("nav:jingles", "Заставки и переходы", Navigation, "Ctrl+7"),
    a("nav:ads", "Реклама и анонсы", Navigation, "Ctrl+8"),
    a("nav:graphics", "Экранная графика", Navigation, "Ctrl+9"),
    a("nav:sources", "Источники и сцены", Navigation, "Ctrl+0"),
    a("nav:stats", "Статистика", Navigation, ""),
    a("nav:log", "Журнал событий", Navigation, ""),
    a("nav:settings", "Настройки", Navigation, ""),
    a("save", "Сохранить", Editing, "Ctrl+S"),
    a("undo", "Отменить", Editing, "Ctrl+Z"),
    a("redo", "Повторить", Editing, "Ctrl+Y"),
    a("redo-alt", "Повторить (второе сочетание)", Editing, "Ctrl+Shift+Z"),
    a("search", "Поиск", Editing, "Ctrl+F"),
    a("delete", "Удалить выбранное", Editing, "Delete"),
    a("refresh", "Обновить данные с сервера", Editing, "F5"),
    a("fullscreen", "Монитор эфира на весь экран", Editing, "F11"),
    a("air:start", "Начать вещание", Air, ""),
    a("air:stop", "Остановить вещание (с подтверждением)", Air, ""),
    a("air:skip", "Пропустить текущий ролик", Air, ""),
    a("air:restart", "Текущий ролик сначала", Air, ""),
    a("air:standby", "Заставка ожидания (пауза расписания)", Air, ""),
    a("air:manual", "Пауза / продолжение расписания", Air, ""),
];

pub fn action(id: &str) -> Option<&'static Action> {
    ACTIONS.iter().find(|a| a.id == id)
}

/// A key with modifiers. `key` is a lowercase letter or digit, or a key
/// name from [`NAMED`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Chord {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub key: String,
}

/// Named keys: (name, character Slint sends for it).
pub const NAMED: &[(&str, char)] = &[
    ("F1", '\u{F704}'),
    ("F2", '\u{F705}'),
    ("F3", '\u{F706}'),
    ("F4", '\u{F707}'),
    ("F5", '\u{F708}'),
    ("F6", '\u{F709}'),
    ("F7", '\u{F70A}'),
    ("F8", '\u{F70B}'),
    ("F9", '\u{F70C}'),
    ("F10", '\u{F70D}'),
    ("F11", '\u{F70E}'),
    ("F12", '\u{F70F}'),
    ("Delete", '\u{007F}'),
    ("Insert", '\u{F727}'),
    ("Home", '\u{F729}'),
    ("End", '\u{F72B}'),
    ("PageUp", '\u{F72C}'),
    ("PageDown", '\u{F72D}'),
    ("Up", '\u{F700}'),
    ("Down", '\u{F701}'),
    ("Left", '\u{F702}'),
    ("Right", '\u{F703}'),
    ("Pause", '\u{F730}'),
    ("Space", ' '),
    ("Enter", '\n'),
    ("Escape", '\u{001B}'),
    ("Backspace", '\u{0008}'),
    ("Tab", '\t'),
];

/// Shifted digits on the US layout: Ctrl+Shift+1 arrives as «!».
const SHIFTED_DIGITS: &str = ")!@#$%^&*(";

impl Chord {
    /// From a key press as Slint reports it. `None` for modifier keys
    /// alone and for characters that cannot be a shortcut.
    pub fn from_event(text: &str, ctrl: bool, shift: bool, alt: bool) -> Option<Chord> {
        let mut chars = text.chars();
        let ch = chars.next()?;
        if chars.next().is_some() {
            return None;
        }
        let key = if let Some((name, _)) = NAMED.iter().find(|(_, c)| *c == ch) {
            (*name).to_string()
        } else if ch.is_ascii_alphanumeric() {
            ch.to_ascii_lowercase().to_string()
        } else {
            SHIFTED_DIGITS.find(ch).filter(|_| shift)?.to_string()
        };
        Some(Chord { ctrl, shift, alt, key })
    }

    /// "Ctrl+Shift+Z", "F5", "Alt+Delete".
    pub fn parse(s: &str) -> Option<Chord> {
        let mut c = Chord { ctrl: false, shift: false, alt: false, key: String::new() };
        for part in s.split('+').map(str::trim) {
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" | "cmd" => c.ctrl = true,
                "shift" => c.shift = true,
                "alt" | "option" => c.alt = true,
                _ if !c.key.is_empty() => return None,
                p if p.len() == 1 && p.chars().all(|ch| ch.is_ascii_alphanumeric()) => c.key = p.to_string(),
                _ => c.key = NAMED.iter().find(|(n, _)| n.eq_ignore_ascii_case(part))?.0.to_string(),
            }
        }
        (!c.key.is_empty()).then_some(c)
    }

    fn is_function_key(&self) -> bool {
        self.key.len() > 1 && self.key.starts_with('F') && self.key[1..].chars().all(|c| c.is_ascii_digit())
    }

    /// Can this key be a shortcut? Plain letters, digits and editing keys
    /// would steal typing in text fields; Ctrl+C / V / X / A are copy and
    /// paste; Esc closes dialogs.
    pub fn check(&self) -> Result<(), String> {
        match self.key.as_str() {
            "Escape" => return Err("Esc закрывает диалоги — выберите другую клавишу".into()),
            "Tab" | "Enter" | "Backspace" => return Err("Эта клавиша нужна для ввода и переходов между полями".into()),
            _ => {}
        }
        if self.ctrl && !self.alt && !self.shift && matches!(self.key.as_str(), "c" | "v" | "x" | "a") {
            return Err(format!("{self} — копирование и вставка в полях ввода"));
        }
        let free = self.is_function_key() || matches!(self.key.as_str(), "Delete" | "Insert" | "Pause");
        if !(self.ctrl || self.alt || free) {
            return Err("Нужен Ctrl или Alt (без них подходят только F1–F12, Delete, Insert и Pause)".into());
        }
        Ok(())
    }
}

impl fmt::Display for Chord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.ctrl {
            f.write_str("Ctrl+")?;
        }
        if self.alt {
            f.write_str("Alt+")?;
        }
        if self.shift {
            f.write_str("Shift+")?;
        }
        if self.key.len() == 1 { f.write_str(&self.key.to_ascii_uppercase()) } else { f.write_str(&self.key) }
    }
}

/// Keys in effect: defaults with the operator's changes (`overrides`:
/// action id → key, "" = no key).
#[derive(Debug, Clone, Default)]
pub struct Keymap {
    binds: Vec<(&'static str, Option<Chord>)>,
}

impl Keymap {
    pub fn new(overrides: &BTreeMap<String, String>) -> Keymap {
        let binds = ACTIONS
            .iter()
            .map(|a| {
                let s = overrides.get(a.id).map(String::as_str).unwrap_or(a.default);
                (a.id, Chord::parse(s))
            })
            .collect();
        Keymap { binds }
    }

    pub fn get(&self, id: &str) -> Option<&Chord> {
        self.binds.iter().find(|(a, _)| *a == id).and_then(|(_, c)| c.as_ref())
    }

    /// The action bound to a key press.
    pub fn lookup(&self, chord: &Chord) -> Option<&'static str> {
        self.binds.iter().find(|(_, c)| c.as_ref() == Some(chord)).map(|(a, _)| *a)
    }

    /// Another action that already has this key.
    pub fn conflict(&self, id: &str, chord: &Chord) -> Option<&'static str> {
        self.binds.iter().find(|(a, c)| *a != id && c.as_ref() == Some(chord)).map(|(a, _)| *a)
    }

    /// Air actions with keys (for global shortcuts).
    pub fn air(&self) -> impl Iterator<Item = (&'static str, &Chord)> {
        self.binds.iter().filter(|(a, _)| action(a).is_some_and(|a| a.group == Air)).filter_map(|(a, c)| c.as_ref().map(|c| (*a, c)))
    }
}

/// Store a new key for `id` in `overrides` (`None` = no key): only
/// differences from the default are kept.
pub fn set(overrides: &mut BTreeMap<String, String>, id: &str, chord: Option<&Chord>) {
    let Some(a) = action(id) else { return };
    let value = chord.map(|c| c.to_string()).unwrap_or_default();
    if Chord::parse(a.default).map(|c| c.to_string()).unwrap_or_default() == value {
        overrides.remove(id);
    } else {
        overrides.insert(id.to_string(), value);
    }
}

/// Drop unknown actions and unreadable keys (hand-edited `gui.json`).
pub fn sanitize(overrides: &mut BTreeMap<String, String>) {
    overrides.retain(|id, v| action(id).is_some() && (v.is_empty() || Chord::parse(v).is_some()));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ch(s: &str) -> Chord {
        Chord::parse(s).unwrap()
    }

    #[test]
    fn chords_parse_and_print() {
        assert_eq!(ch("ctrl+shift+z").to_string(), "Ctrl+Shift+Z");
        assert_eq!(ch("Shift+Ctrl+Z"), ch("Ctrl+Shift+Z"));
        assert_eq!(ch("f5").to_string(), "F5");
        assert_eq!(ch("Alt+PageDown").to_string(), "Alt+PageDown");
        assert!(Chord::parse("Ctrl+").is_none());
        assert!(Chord::parse("Ctrl+S+D").is_none());
        assert!(Chord::parse("Ctrl+Ы").is_none());
        // every default is readable
        for a in ACTIONS {
            assert!(a.default.is_empty() || Chord::parse(a.default).is_some(), "{}", a.id);
        }
    }

    #[test]
    fn key_presses_become_chords() {
        assert_eq!(Chord::from_event("S", true, true, false), Some(ch("Ctrl+Shift+S")));
        assert_eq!(Chord::from_event("!", true, true, false), Some(ch("Ctrl+Shift+1")));
        assert_eq!(Chord::from_event("\u{F708}", false, false, false), Some(ch("F5")));
        assert_eq!(Chord::from_event("\u{7f}", false, false, false), Some(ch("Delete")));
        assert_eq!(Chord::from_event("", true, false, false), None);
        assert_eq!(Chord::from_event("ы", true, false, false), None);
    }

    #[test]
    fn defaults_match_the_old_hard_coded_keys() {
        let k = Keymap::new(&BTreeMap::new());
        assert_eq!(k.lookup(&ch("Ctrl+1")), Some("nav:home"));
        assert_eq!(k.lookup(&ch("Ctrl+0")), Some("nav:sources"));
        assert_eq!(k.lookup(&ch("Ctrl+S")), Some("save"));
        assert_eq!(k.lookup(&ch("Ctrl+Shift+Z")), Some("redo-alt"));
        assert_eq!(k.lookup(&ch("Delete")), Some("delete"));
        assert_eq!(k.lookup(&ch("F11")), Some("fullscreen"));
        assert_eq!(k.lookup(&ch("Ctrl+Q")), None);
        assert_eq!(k.air().count(), 0);
        // no two defaults share a key
        for a in ACTIONS.iter().filter(|a| !a.default.is_empty()) {
            assert_eq!(k.conflict(a.id, &ch(a.default)), None, "{}", a.id);
        }
    }

    #[test]
    fn rebinding_keeps_only_differences_and_finds_conflicts() {
        let mut o = BTreeMap::new();
        set(&mut o, "air:skip", Some(&ch("Ctrl+Alt+N")));
        set(&mut o, "save", Some(&ch("Ctrl+S")));
        set(&mut o, "refresh", None);
        assert_eq!(o.get("air:skip").map(String::as_str), Some("Ctrl+Alt+N"));
        assert!(!o.contains_key("save"));
        assert_eq!(o.get("refresh").map(String::as_str), Some(""));
        let k = Keymap::new(&o);
        assert_eq!(k.lookup(&ch("Ctrl+Alt+N")), Some("air:skip"));
        assert_eq!(k.get("refresh"), None);
        assert_eq!(k.lookup(&ch("F5")), None);
        assert_eq!(k.conflict("air:stop", &ch("Ctrl+S")), Some("save"));
        assert_eq!(k.conflict("save", &ch("Ctrl+S")), None);
        assert_eq!(k.air().map(|(a, _)| a).collect::<Vec<_>>(), ["air:skip"]);
        // back to the default: the override goes away
        set(&mut o, "refresh", Some(&ch("F5")));
        assert!(!o.contains_key("refresh"));
    }

    #[test]
    fn unsafe_keys_are_refused() {
        assert!(ch("s").check().is_err());
        assert!(ch("Shift+S").check().is_err());
        assert!(ch("Ctrl+C").check().is_err());
        assert!(ch("Escape").check().is_err());
        assert!(ch("Ctrl+Enter").check().is_err());
        assert!(ch("Ctrl+Shift+C").check().is_ok());
        assert!(ch("F9").check().is_ok());
        assert!(ch("Alt+1").check().is_ok());
        assert!(ch("Pause").check().is_ok());
    }

    #[test]
    fn sanitize_drops_junk() {
        let mut o = BTreeMap::from([
            ("save".to_string(), "Ctrl+Shift+S".to_string()),
            ("nope".to_string(), "Ctrl+K".to_string()),
            ("search".to_string(), "Ctrl+Ж".to_string()),
            ("refresh".to_string(), String::new()),
        ]);
        sanitize(&mut o);
        assert_eq!(o.keys().map(String::as_str).collect::<Vec<_>>(), ["refresh", "save"]);
    }
}
