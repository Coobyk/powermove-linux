//! Linux key path: a GPUI keystroke becomes the chord the shipped keymap
//! names, and goes through the same ordered resolver as on macOS.
//!
//! macOS reads Command chords; a Linux keyboard has Control where a Mac has
//! Command. The keymap ships a `ctrl+` row beside most `cmd+` rows, so a
//! Control chord is looked up as written first and as `cmd+` when no row
//! names it (`cmd+r`, `cmd+;`). Super is read as Command, for Mac keyboards.
use crate::keyboard::Binding;

/// The modifiers of one press.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub control: bool,
    pub platform: bool,
    pub alt: bool,
    pub shift: bool,
}

/// GPUI drops Shift from a shifted symbol (`?`); the keymap names the key
/// and its Shift (`shift+/`), as the macOS shell's US fallback does.
fn unshifted(key: &str) -> Option<&'static str> {
    Some(match key {
        "!" => "1",
        "@" => "2",
        "#" => "3",
        "$" => "4",
        "%" => "5",
        "^" => "6",
        "&" => "7",
        "*" => "8",
        "(" => "9",
        ")" => "0",
        "{" => "[",
        "}" => "]",
        "?" => "/",
        "<" => ",",
        ">" => ".",
        "|" => "\\",
        ":" => ";",
        "\"" => "'",
        "~" => "`",
        _ => return None,
    })
}

/// The key as the keymap names it, and whether it implies Shift.
fn key_name(key: &str) -> (String, bool) {
    if let Some(base) = unshifted(key) {
        return (base.into(), true);
    }
    // A literal plus keeps its name (`cmd+shift++`).
    if key == "+" {
        return ("+".into(), true);
    }
    let named = match key {
        "return" | "kp_enter" => "enter",
        "add" => "numpad+",
        "subtract" => "numpad-",
        "decimal" | "separator" => "numpad.",
        "back" => "backspace",
        other => other,
    };
    (named.to_lowercase(), false)
}

/// The chord of a press with Control written as `primary` (`ctrl` or `cmd`).
pub fn chord_with(key: &str, mods: Mods, primary: &str) -> String {
    let (key, implied_shift) = key_name(key);
    let mut cmd = mods.platform;
    let mut ctrl = false;
    if mods.control {
        if primary == "cmd" {
            cmd = true
        } else {
            ctrl = true
        }
    }
    let mut chord = String::new();
    for (on, name) in [
        (cmd, "cmd+"),
        (ctrl, "ctrl+"),
        (mods.alt, "alt+"),
        (mods.shift || implied_shift, "shift+"),
    ] {
        if on {
            chord.push_str(name);
        }
    }
    chord.push_str(&key);
    chord
}

/// The chord a press resolves with: Control as the keymap writes it when a
/// row has that exact chord, else Control as Command.
pub fn chord(key: &str, mods: Mods, bindings: &[Binding]) -> String {
    if !mods.control {
        return chord_with(key, mods, "cmd");
    }
    let literal = chord_with(key, mods, "ctrl");
    if bindings.iter().any(|b| b.chord == literal) {
        literal
    } else {
        chord_with(key, mods, "cmd")
    }
}

/// Menu-bar key equivalents the keymap has no row for (Close, New Window,
/// the tab keys). AppKit's menu bar matches them on macOS after the resolver
/// lets the key go; Linux has no menu bar to do so, so they join the table
/// behind every other row.
pub fn menu_fallbacks(bindings: &[Binding]) -> Vec<Binding> {
    crate::menu::equivalents()
        .into_iter()
        .filter(|e| !crate::menu::is_fixed(&e.command))
        .filter_map(|e| {
            let chord = crate::keymap::normalize(
                &e.accelerator
                    .replace("CommandOrControl", "cmd")
                    .replace("Command", "cmd")
                    // Control-Tab stays Control on every platform.
                    .replace("Control", "cmd"),
            )?;
            let taken = bindings
                .iter()
                .any(|b| b.chord == chord || b.chord == chord.replacen("cmd+", "ctrl+", 1));
            (!taken).then(|| Binding {
                id: format!("linux.menu.{}", e.id),
                chord,
                command: e.command,
                args: vec![],
                priority: i32::MAX - 1,
                in_fields: true,
                repeat: false,
                loose: false,
            })
        })
        .collect()
}

/// The shortcut text a Linux menu row shows for a keymap chord
/// (`cmd+shift+k` → `Ctrl+Shift+K`).
pub fn label(chord: &str) -> String {
    if chord.is_empty() {
        return String::new();
    }
    let (body, plus) = match chord.strip_suffix("++") {
        Some(body) => (body, true),
        None => (chord, false),
    };
    let mut out: Vec<String> = vec![];
    let mut key = String::new();
    for part in body.split('+') {
        match part {
            "cmd" | "ctrl" | "Command" | "CommandOrControl" | "Control" => {
                if !out.iter().any(|p| p == "Ctrl") {
                    out.insert(0, "Ctrl".into())
                }
            }
            "alt" | "Alt" => out.push("Alt".into()),
            "shift" | "Shift" => out.push("Shift".into()),
            k => key = k.to_lowercase(),
        }
    }
    if plus {
        key = "+".into()
    }
    let key = match key.as_str() {
        "enter" => "Enter".into(),
        "escape" => "Esc".into(),
        "backspace" => "Backspace".into(),
        "delete" => "Del".into(),
        "space" => "Space".into(),
        "tab" => "Tab".into(),
        "left" => "←".into(),
        "right" => "→".into(),
        "up" => "↑".into(),
        "down" => "↓".into(),
        "pageup" => "PgUp".into(),
        "pagedown" => "PgDn".into(),
        "home" => "Home".into(),
        "end" => "End".into(),
        k if k.starts_with("numpad") => format!("Num {}", &k[6..]),
        k => k.to_uppercase(),
    };
    out.push(key);
    out.join("+")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyboard::{Effect, Key, Resolver, shipped};

    const CTRL: Mods = Mods {
        control: true,
        platform: false,
        alt: false,
        shift: false,
    };
    fn dispatched(key: &str, mods: Mods, field: bool) -> Option<String> {
        let mut table = shipped();
        table.extend(menu_fallbacks(&table));
        let chord = chord(key, mods, &table);
        let mut resolver = Resolver::with(table);
        resolver
            .submit(Key {
                token: 1,
                chord,
                field,
                repeat: false,
                up: false,
                compat: false,
            })
            .into_iter()
            .find_map(|e| match e {
                Effect::Dispatch { command, .. } => Some(command),
                _ => None,
            })
    }

    #[test]
    fn control_is_the_primary_modifier() {
        assert_eq!(dispatched("k", CTRL, false).as_deref(), Some("palette"));
        assert_eq!(dispatched("s", CTRL, false).as_deref(), Some("save"));
        assert_eq!(dispatched("z", CTRL, false).as_deref(), Some("undo"));
        assert_eq!(
            dispatched(
                "z",
                Mods {
                    shift: true,
                    ..CTRL
                },
                false
            )
            .as_deref(),
            Some("redo")
        );
        // Super reads as Command, for a Mac keyboard.
        let cmd = Mods {
            platform: true,
            ..Default::default()
        };
        assert_eq!(dispatched("k", cmd, false).as_deref(), Some("palette"));
    }

    #[test]
    fn command_only_rows_answer_to_control() {
        let table = shipped();
        for row in table.iter().filter(|b| b.chord.starts_with("cmd+")) {
            let ctrl = row.chord.replacen("cmd+", "ctrl+", 1);
            if table.iter().any(|b| b.chord == ctrl) {
                continue;
            }
            let (mods, key) = row.chord.rsplit_once('+').map_or(("", ""), |(m, k)| (m, k));
            if row.chord.ends_with("++") {
                continue;
            }
            let mods = Mods {
                control: true,
                platform: false,
                alt: mods.contains("alt"),
                shift: mods.contains("shift"),
            };
            assert_eq!(chord(key, mods, &table), row.chord, "{}", row.id);
        }
    }

    #[test]
    fn shifted_symbols_name_their_key() {
        let none = Mods::default();
        assert_eq!(chord_with("?", none, "cmd"), "shift+/");
        assert_eq!(chord_with("}", CTRL, "cmd"), "cmd+shift+]");
        assert_eq!(chord_with("+", CTRL, "cmd"), "cmd+shift++");
        assert_eq!(chord_with("<", CTRL, "cmd"), "cmd+shift+,");
        assert_eq!(chord_with("numpad7", CTRL, "ctrl"), "ctrl+numpad7");
        assert_eq!(chord_with("subtract", none, "cmd"), "numpad-");
        assert_eq!(
            chord_with(
                "a",
                Mods {
                    shift: true,
                    ..none
                },
                "cmd"
            ),
            "shift+a"
        );
    }

    #[test]
    fn menu_bar_keys_without_a_row_still_run() {
        assert_eq!(dispatched("w", CTRL, false).as_deref(), Some("closeTab"));
        assert_eq!(
            dispatched(
                "w",
                Mods {
                    shift: true,
                    ..CTRL
                },
                false
            )
            .as_deref(),
            Some("closeWindow")
        );
        assert_eq!(
            dispatched(
                "n",
                Mods {
                    shift: true,
                    ..CTRL
                },
                false
            )
            .as_deref(),
            Some("newWindow")
        );
        assert_eq!(dispatched("tab", CTRL, false).as_deref(), Some("nextTab"));
        assert_eq!(dispatched("q", CTRL, false).as_deref(), Some("quit"));
        // Close works from a field too, as the menu bar's key does.
        assert_eq!(dispatched("w", CTRL, true).as_deref(), Some("closeTab"));
    }

    #[test]
    fn typing_in_a_field_is_not_a_shortcut() {
        assert_eq!(dispatched("v", Mods::default(), true), None);
        assert_eq!(dispatched("space", Mods::default(), true), None);
    }

    #[test]
    fn menu_rows_show_linux_shortcuts() {
        assert_eq!(label("cmd+shift+k"), "Ctrl+Shift+K");
        assert_eq!(label("CommandOrControl+Alt+N"), "Ctrl+Alt+N");
        assert_eq!(label("cmd+shift++"), "Ctrl+Shift++");
        assert_eq!(label("shift+numpad4"), "Shift+Num 4");
        assert_eq!(label(""), "");
    }
}
