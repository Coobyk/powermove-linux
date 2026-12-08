//! The desktop's accessibility display settings, as `pm_design::Accessibility`.
//!
//! macOS reads Increase Contrast, Reduce Transparency and Reduce Motion from
//! `NSWorkspace`. Linux has no single source, so this reads what desktops
//! publish: GNOME/GTK settings (`gsettings`), the GTK theme and the forced
//! `PM_NATIVE_ACCESSIBILITY` list. The probe is cached; `refresh` re-reads it
//! off the main thread and reports a change.
use pm_design::Accessibility;
use std::{process::Command, sync::Mutex};

/// What the desktop reports; `None` where it does not say.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Desktop {
    /// `org.gnome.desktop.a11y.interface high-contrast`.
    pub high_contrast: Option<bool>,
    /// `org.gnome.desktop.interface enable-animations`.
    pub animations: Option<bool>,
    /// `GTK_THEME`, else `org.gnome.desktop.interface gtk-theme`.
    pub gtk_theme: Option<String>,
}

/// The settings for a forced list (comma-separated `increase-contrast`,
/// `reduce-transparency`, `reduce-motion`) and the desktop's report.
///
/// Increase Contrast also reduces transparency, as it does on macOS; Linux
/// desktops have no Reduce Transparency switch of their own.
pub(crate) fn resolve(forced: &str, desktop: &Desktop) -> Accessibility {
    let on = |name: &str| forced.split(',').any(|f| f.trim() == name);
    let theme_contrast = desktop.gtk_theme.as_deref().is_some_and(|theme| {
        let theme = theme.to_ascii_lowercase();
        theme.contains("highcontrast") || theme.contains("high-contrast")
    });
    let increase_contrast =
        on("increase-contrast") || desktop.high_contrast == Some(true) || theme_contrast;
    Accessibility {
        reduce_transparency: on("reduce-transparency") || increase_contrast,
        increase_contrast,
        reduce_motion: on("reduce-motion") || desktop.animations == Some(false),
    }
}

/// A `gsettings get` answer: `true`, `false` or a quoted string.
pub(crate) fn parse_bool(answer: &str) -> Option<bool> {
    match answer.trim() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}
pub(crate) fn parse_string(answer: &str) -> Option<String> {
    let text = answer.trim().trim_matches('\'').trim_matches('"');
    (!text.is_empty()).then(|| text.to_owned())
}

#[cfg_attr(test, allow(dead_code))]
fn gsettings(schema: &str, key: &str) -> Option<String> {
    let out = Command::new("gsettings")
        .args(["get", schema, key])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Unit tests see a plain desktop: no `gsettings` from the host machine.
#[cfg(test)]
fn probe_desktop() -> Desktop {
    Desktop::default()
}

#[cfg(not(test))]
fn probe_desktop() -> Desktop {
    let interface = "org.gnome.desktop.interface";
    Desktop {
        high_contrast: gsettings("org.gnome.desktop.a11y.interface", "high-contrast")
            .as_deref()
            .and_then(parse_bool),
        animations: gsettings(interface, "enable-animations")
            .as_deref()
            .and_then(parse_bool),
        gtk_theme: std::env::var("GTK_THEME")
            .ok()
            .filter(|theme| !theme.is_empty())
            .or_else(|| {
                gsettings(interface, "gtk-theme")
                    .as_deref()
                    .and_then(parse_string)
            }),
    }
}

fn probe() -> Accessibility {
    // Linux has no system switch for every setting, so the forced list is
    // honoured in release builds too (macOS: development builds only).
    let forced = std::env::var("PM_NATIVE_ACCESSIBILITY").unwrap_or_default();
    resolve(&forced, &probe_desktop())
}

static CACHE: Mutex<Option<Accessibility>> = Mutex::new(None);

/// The current settings; probed once, then kept current by `refresh`.
pub fn settings() -> Accessibility {
    if let Some(known) = *CACHE.lock().unwrap_or_else(|e| e.into_inner()) {
        return known;
    }
    let found = probe();
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(found);
    found
}

/// Re-reads the desktop (spawns `gsettings`: call it off the main thread).
/// True when the settings changed.
pub fn refresh() -> bool {
    let found = probe();
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let changed = cache.is_some_and(|known| known != found);
    *cache = Some(found);
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_desktop_changes_nothing() {
        assert_eq!(resolve("", &Desktop::default()), Accessibility::default());
        let quiet = Desktop {
            high_contrast: Some(false),
            animations: Some(true),
            gtk_theme: Some("Adwaita-dark".into()),
        };
        assert_eq!(resolve("", &quiet), Accessibility::default());
    }

    #[test]
    fn high_contrast_also_reduces_transparency() {
        for desktop in [
            Desktop {
                high_contrast: Some(true),
                ..Desktop::default()
            },
            Desktop {
                gtk_theme: Some("HighContrastInverse".into()),
                ..Desktop::default()
            },
            Desktop {
                gtk_theme: Some("Adwaita:high-contrast".into()),
                ..Desktop::default()
            },
        ] {
            let found = resolve("", &desktop);
            assert!(found.increase_contrast && found.reduce_transparency, "{desktop:?}");
            assert!(!found.reduce_motion);
        }
    }

    #[test]
    fn disabled_animations_reduce_motion() {
        let desktop = Desktop {
            animations: Some(false),
            ..Desktop::default()
        };
        assert_eq!(
            resolve("", &desktop),
            Accessibility {
                reduce_motion: true,
                ..Accessibility::default()
            }
        );
    }

    #[test]
    fn the_forced_list_adds_to_the_desktop() {
        let found = resolve(" reduce-transparency , reduce-motion", &Desktop::default());
        assert!(found.reduce_transparency && found.reduce_motion && !found.increase_contrast);
        assert!(resolve("increase-contrast", &Desktop::default()).reduce_transparency);
        assert_eq!(resolve("contrast", &Desktop::default()), Accessibility::default());
    }

    #[test]
    fn gsettings_answers_parse() {
        assert_eq!(parse_bool("true\n"), Some(true));
        assert_eq!(parse_bool(" false"), Some(false));
        assert_eq!(parse_bool("'true'"), None);
        assert_eq!(parse_string("'HighContrast'\n").as_deref(), Some("HighContrast"));
        assert_eq!(parse_string("''\n"), None);
    }
}
