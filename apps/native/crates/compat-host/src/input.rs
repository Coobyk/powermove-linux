//! Pointer and keyboard input a shell forwards into a page it presents itself
//! (Linux, where the page is drawn by GPUI rather than a native view below it).
//! Positions are window points, top-left origin.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    pub platform: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PageInput {
    /// `buttons`: held buttons, bit 0 primary, bit 1 middle, bit 2 secondary.
    Move {
        x: f64,
        y: f64,
        buttons: u8,
        modifiers: Modifiers,
    },
    /// `button`: 1 primary, 2 middle, 3 secondary.
    Down {
        x: f64,
        y: f64,
        button: u32,
        clicks: u32,
        modifiers: Modifiers,
    },
    Up {
        x: f64,
        y: f64,
        button: u32,
        modifiers: Modifiers,
    },
    /// Deltas in lines, positive scrolls the content down/right (the
    /// pointer's own wheel direction, as GDK's smooth scroll).
    Scroll {
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
        modifiers: Modifiers,
    },
    /// `key`: GPUI's key name (`a`, `enter`, `left`, `f5`…); `text`: what the
    /// key types, if anything.
    Key {
        down: bool,
        key: String,
        text: Option<String>,
        modifiers: Modifiers,
    },
}

impl PageInput {
    pub fn position(&self) -> Option<(f64, f64)> {
        match *self {
            Self::Move { x, y, .. }
            | Self::Down { x, y, .. }
            | Self::Up { x, y, .. }
            | Self::Scroll { x, y, .. } => Some((x, y)),
            Self::Key { .. } => None,
        }
    }
    pub(crate) fn offset(&self, dx: f64, dy: f64, scale: f64) -> Self {
        let mut moved = self.clone();
        match &mut moved {
            Self::Move { x, y, .. }
            | Self::Down { x, y, .. }
            | Self::Up { x, y, .. }
            | Self::Scroll { x, y, .. } => {
                *x = (*x - dx) * scale;
                *y = (*y - dy) * scale;
            }
            Self::Key { .. } => {}
        }
        moved
    }
}

/// What the page shows under the pointer, for the shell's cursor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PageCursor {
    #[default]
    Arrow,
    Pointer,
    Text,
}

/// Whether a key with these modifiers belongs to a focused page rather than
/// the app's shortcuts: plain and shifted keys, and the editing chords a text
/// field answers (select all, copy, cut, paste, undo, redo).
pub fn page_takes_key(key: &str, modifiers: Modifiers) -> bool {
    if modifiers.platform || modifiers.alt {
        return false;
    }
    if !modifiers.control {
        return true;
    }
    matches!(
        key,
        "a" | "c"
            | "v"
            | "x"
            | "z"
            | "y"
            | "left"
            | "right"
            | "backspace"
            | "delete"
            | "home"
            | "end"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn app_shortcuts_stay_with_the_app_while_editing_chords_reach_the_page() {
        let control = Modifiers {
            control: true,
            ..Default::default()
        };
        assert!(page_takes_key("q", Modifiers::default()));
        assert!(page_takes_key("c", control));
        assert!(!page_takes_key("s", control));
        assert!(!page_takes_key(
            "a",
            Modifiers {
                alt: true,
                ..Default::default()
            }
        ));
    }
    #[test]
    fn offset_maps_window_points_into_page_pixels() {
        let input = PageInput::Down {
            x: 110.,
            y: 60.,
            button: 1,
            clicks: 1,
            modifiers: Modifiers::default(),
        };
        assert_eq!(input.offset(100., 50., 2.).position(), Some((20., 20.)));
    }
}
