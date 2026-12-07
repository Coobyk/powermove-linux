//! Settings › General › Appearance on Linux. macOS sets the app's own
//! NSAppearance and every window reports the new look; GPUI's Linux platform
//! has no per-application appearance, so the profile's choice is held here
//! and consulted wherever a window's reported (desktop) appearance becomes a
//! scheme. Match System clears it, and the desktop's colour scheme is
//! followed live again.
use gpui::{AnyWindowHandle, App, WindowAppearance};
use pm_design::Scheme;
use std::sync::{
    OnceLock,
    atomic::{AtomicU8, Ordering},
};

const SYSTEM: u8 = 0;
const LIGHT: u8 = 1;
const DARK: u8 = 2;

static OVERRIDE: AtomicU8 = AtomicU8::new(SYSTEM);
static RESTYLE: OnceLock<async_channel::Sender<()>> = OnceLock::new();

fn encode(scheme: Option<Scheme>) -> u8 {
    match scheme {
        None => SYSTEM,
        Some(Scheme::Light) => LIGHT,
        Some(Scheme::Dark) => DARK,
    }
}

fn decode(value: u8) -> Option<Scheme> {
    match value {
        LIGHT => Some(Scheme::Light),
        DARK => Some(Scheme::Dark),
        _ => None,
    }
}

/// The scheme the profile forces, if any.
pub fn appearance_override() -> Option<Scheme> {
    decode(OVERRIDE.load(Ordering::Acquire))
}

/// Stores the profile's choice (`None`: Match System). Returns whether it
/// changed; open windows are restyled on the app's next turn when it did.
pub fn set_appearance_override(scheme: Option<Scheme>) -> bool {
    let changed = OVERRIDE.swap(encode(scheme), Ordering::AcqRel) != encode(scheme);
    if changed && let Some(tx) = RESTYLE.get() {
        let _ = tx.try_send(());
    }
    changed
}

/// The desktop's reported appearance, as the scheme the app draws with.
pub fn scheme_of(reported: WindowAppearance) -> Scheme {
    resolve(appearance_override(), reported)
}

fn resolve(forced: Option<Scheme>, reported: WindowAppearance) -> Scheme {
    forced.unwrap_or(match reported {
        WindowAppearance::Dark | WindowAppearance::VibrantDark => Scheme::Dark,
        WindowAppearance::Light | WindowAppearance::VibrantLight => Scheme::Light,
    })
}

/// The scheme for app-wide tokens: the profile's choice, else the desktop.
pub fn scheme_or(system_dark: impl FnOnce() -> bool) -> Scheme {
    appearance_override().unwrap_or_else(|| {
        if system_dark() {
            Scheme::Dark
        } else {
            Scheme::Light
        }
    })
}

/// Once per app: a changed choice restyles every open window, as AppKit's
/// appearance change does on macOS (editors rebuild their tokens; every other
/// window redraws with `tokens()`).
pub(crate) fn install(cx: &mut App) {
    let (tx, rx) = async_channel::unbounded();
    if RESTYLE.set(tx).is_err() {
        return;
    }
    cx.spawn(async move |cx| {
        while rx.recv().await.is_ok() {
            cx.update(restyle);
        }
    })
    .detach();
}

fn restyle(cx: &mut App) {
    let windows: Vec<AnyWindowHandle> = cx.windows();
    for handle in windows {
        if let Some(editor) = handle.downcast::<crate::view::Editor>() {
            let _ = editor.update(cx, |v, window, cx| v.follow_appearance(window, cx));
        } else if let Some(settings) = handle.downcast::<super::Settings>() {
            let _ = settings.update(cx, |v, _, cx| {
                v.tokens = super::tokens();
                cx.notify();
            });
        }
    }
    cx.refresh_windows();
}

#[cfg(test)]
mod tests {
    use super::{Scheme, WindowAppearance, decode, encode, resolve};

    #[test]
    fn a_forced_scheme_wins_over_the_desktop() {
        for reported in [
            WindowAppearance::Light,
            WindowAppearance::VibrantLight,
            WindowAppearance::Dark,
            WindowAppearance::VibrantDark,
        ] {
            assert_eq!(resolve(Some(Scheme::Light), reported), Scheme::Light);
            assert_eq!(resolve(Some(Scheme::Dark), reported), Scheme::Dark);
        }
    }

    #[test]
    fn match_system_follows_the_reported_appearance() {
        assert_eq!(resolve(None, WindowAppearance::Dark), Scheme::Dark);
        assert_eq!(resolve(None, WindowAppearance::VibrantDark), Scheme::Dark);
        assert_eq!(resolve(None, WindowAppearance::Light), Scheme::Light);
        assert_eq!(resolve(None, WindowAppearance::VibrantLight), Scheme::Light);
    }

    #[test]
    fn the_choice_round_trips() {
        for scheme in [None, Some(Scheme::Light), Some(Scheme::Dark)] {
            assert_eq!(decode(encode(scheme)), scheme);
        }
        assert_eq!(decode(9), None);
    }
}
