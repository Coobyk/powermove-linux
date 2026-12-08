//! Powermove P-CHILD (Linux): app activation/hidden tracking and development-lane
//! sheet holds, mirroring `gpui_macos::child_window`.
//!
//! In a normal launch, sheets begin immediately and `would_hold()` is always false.
//! In a debug development lane launch (`hold_sheets_while_inactive`), sheets asked
//! for while no window of the app is active wait without taking focus and begin
//! once the app becomes active (or run `cancel` if forgotten or their parent closes).
//! When `app_hidden()` is true, window orderings queued via `when_shown` wait until
//! the app is shown again (`set_app_hidden(false)`), which also triggers any
//! registered unhide diagnostic hook (`on_will_unhide`, PM-401).

use std::cell::{Cell, RefCell};

thread_local! {
    /// Whether any window of this app currently has keyboard focus (X11/Wayland).
    static APP_ACTIVE: Cell<bool> = const { Cell::new(false) };
    /// Whether the app is currently hidden (mirrors `NSApplication.isHidden`).
    static APP_HIDDEN: Cell<bool> = const { Cell::new(false) };
    /// Orderings waiting for the hidden app to be shown again (`when_shown`).
    static ON_SHOWN: RefCell<Vec<Box<dyn FnOnce()>>> = const { RefCell::new(Vec::new()) };
    /// Diagnostic hooks invoked when transitioning from hidden to visible (`diag::trace_unhide`).
    static WILL_UNHIDE: RefCell<Vec<Box<dyn Fn()>>> = const { RefCell::new(Vec::new()) };
}

/// Whether any window of the app is currently active/focused.
pub fn app_active() -> bool {
    APP_ACTIVE.with(Cell::get)
}

/// Updates the app's active state (driven by X11 `FocusIn`/`FocusOut` and
/// Wayland `wl_keyboard::Event::Enter`/`Leave`). Becoming active drains held
/// development-lane sheets in FIFO order.
pub fn set_app_active(active: bool) {
    let was_active = APP_ACTIVE.with(|a| a.replace(active));
    if active && !was_active {
        show_pending();
    }
}

/// Whether the app is currently hidden.
pub fn app_hidden() -> bool {
    APP_HIDDEN.with(Cell::get)
}

/// Registers a diagnostic callback invoked right before the app transitions
/// from hidden to visible (PM-401: `diag::trace_unhide`).
pub fn on_will_unhide(hook: impl Fn() + 'static) {
    WILL_UNHIDE.with(|hooks| hooks.borrow_mut().push(Box::new(hook)));
}

/// Updates whether the app is hidden. Transitioning from hidden to visible
/// invokes registered `on_will_unhide` hooks first and then drains `when_shown`.
pub fn set_app_hidden(hidden: bool) {
    let was_hidden = APP_HIDDEN.with(Cell::get);
    if was_hidden && !hidden {
        // Clone-free snapshot: invoke hooks without holding the RefCell borrow.
        let count = WILL_UNHIDE.with(|h| h.borrow().len());
        for i in 0..count {
            WILL_UNHIDE.with(|h| {
                if let Some(hook) = h.borrow().get(i) {
                    // Safety of borrow: hooks only read backtrace and log to diag::Queue.
                    hook();
                }
            });
        }
        APP_HIDDEN.with(|h| h.set(false));
        let pending = ON_SHOWN.with(|o| std::mem::take(&mut *o.borrow_mut()));
        for order in pending {
            order();
        }
    } else {
        APP_HIDDEN.with(|h| h.set(hidden));
    }
}

/// Runs `order` now, or once the hidden app is shown again (`set_app_hidden(false)`).
pub fn when_shown(order: impl FnOnce() + 'static) {
    if !app_hidden() {
        order();
        return;
    }
    ON_SHOWN.with(|o| o.borrow_mut().push(Box::new(order)));
}

/// How many orderings wait for the hidden app to be shown (`when_shown`).
pub fn waiting_for_shown() -> usize {
    ON_SHOWN.with(|o| o.borrow().len())
}

/// Drains held sheets once the app becomes active.
pub fn show_pending() {
    #[cfg(debug_assertions)]
    held::begin_all();
}

/// Begins a sheet: in a normal launch `begin` runs immediately and `cancel` is
/// dropped unused. In a debug development lane launch (`hold_sheets_while_inactive`)
/// while the app is inactive, the sheet waits until activation; if forgotten or
/// its parent closes first, `cancel` runs. Returns whether it began immediately.
pub fn sheet(
    parent: u64,
    sheet_id: u64,
    begin: impl FnOnce() + 'static,
    cancel: impl FnOnce() + 'static,
) -> bool {
    #[cfg(debug_assertions)]
    if would_hold() {
        eprintln!("powermove: a sheet waits for the app to become active (lane launch)");
        held::push(parent, sheet_id, Box::new(begin), Box::new(cancel));
        return false;
    }
    let _ = (parent, sheet_id, cancel);
    begin();
    true
}

/// Development lane launches only: from now on, a sheet asked for while the
/// app is inactive waits for it to become active (see [`sheet`]). Set once,
/// in process, by the development launch flag the lane launcher passes;
/// never by the environment. Release builds have no such mode.
#[cfg(debug_assertions)]
pub fn hold_sheets_while_inactive(stage_for_review: bool) {
    held::MODE.with(|m| m.set(if stage_for_review { 2 } else { 1 }));
}

/// Whether a sheet asked for now would wait (a debug lane launch, app inactive).
pub fn would_hold() -> bool {
    #[cfg(debug_assertions)]
    {
        held::MODE.with(Cell::get) > 0 && !app_active()
    }
    #[cfg(not(debug_assertions))]
    {
        false
    }
}

/// Whether review-capture staging (`--open` + `--draw-occluded`) is enabled.
pub fn staging_for_review() -> bool {
    #[cfg(debug_assertions)]
    {
        held::MODE.with(Cell::get) == 2
    }
    #[cfg(not(debug_assertions))]
    {
        false
    }
}

/// Whether a sheet waits to go on `parent`. Always false in a normal launch.
pub fn sheet_pending(parent: u64) -> bool {
    #[cfg(debug_assertions)]
    {
        held::pending_on(parent)
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = parent;
        false
    }
}

/// The owner closed or dismissed a sheet before it began: its waiting entry
/// goes and its `cancel` runs. Nothing in a normal launch.
pub fn forget_sheet(sheet_id: u64) {
    #[cfg(debug_assertions)]
    held::forget(|h| h.sheet_id == sheet_id);
    #[cfg(not(debug_assertions))]
    let _ = sheet_id;
}

/// A window is going away: every sheet waiting to go on it is cancelled.
pub fn forget_sheets_on(parent: u64) {
    #[cfg(debug_assertions)]
    held::forget(|h| h.parent == parent);
    #[cfg(not(debug_assertions))]
    let _ = parent;
}

#[cfg(debug_assertions)]
mod held {
    use super::*;

    thread_local! {
        /// 0: a normal launch; 1: hold while inactive; 2: hold + review staging.
        pub(super) static MODE: Cell<u8> = const { Cell::new(0) };
        static SHEETS: RefCell<Vec<Held>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) struct Held {
        pub(super) parent: u64,
        pub(super) sheet_id: u64,
        begin: Option<Box<dyn FnOnce()>>,
        cancel: Option<Box<dyn FnOnce()>>,
    }

    /// Dropped without beginning: its owner hears it was cancelled.
    impl Drop for Held {
        fn drop(&mut self) {
            if self.begin.is_some()
                && let Some(cancel) = self.cancel.take()
            {
                cancel();
            }
        }
    }

    pub(super) fn push(
        parent: u64,
        sheet_id: u64,
        begin: Box<dyn FnOnce()>,
        cancel: Box<dyn FnOnce()>,
    ) {
        forget(|h| h.sheet_id == sheet_id);
        SHEETS.with(|s| {
            s.borrow_mut().push(Held {
                parent,
                sheet_id,
                begin: Some(begin),
                cancel: Some(cancel),
            });
        });
    }

    pub(super) fn pending_on(parent: u64) -> bool {
        SHEETS.with(|s| s.borrow().iter().any(|h| h.parent == parent))
    }

    /// Removes the entries `which` matches; each one's `cancel` runs after
    /// the queue is released (a cancelled answer may ask for another sheet).
    pub(super) fn forget(which: impl Fn(&Held) -> bool) {
        let gone: Vec<Held> = SHEETS.with(|s| {
            let mut s = s.borrow_mut();
            let (gone, kept) = std::mem::take(&mut *s).into_iter().partition(|h| which(h));
            *s = kept;
            gone
        });
        drop(gone);
    }

    /// The app became active: every waiting sheet begins, oldest first.
    pub(super) fn begin_all() {
        let waiting = SHEETS.with(|s| std::mem::take(&mut *s.borrow_mut()));
        for mut entry in waiting {
            if let Some(begin) = entry.begin.take() {
                begin();
            }
        }
    }

    #[cfg(test)]
    pub(super) fn reset() {
        MODE.with(|m| m.set(0));
        // Clear without triggering cancel hooks on stale entries.
        let mut stale = SHEETS.with(|s| std::mem::take(&mut *s.borrow_mut()));
        for entry in &mut stale {
            entry.begin.take();
            entry.cancel.take();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    fn reset_state() {
        APP_ACTIVE.with(|a| a.set(false));
        APP_HIDDEN.with(|h| h.set(false));
        ON_SHOWN.with(|o| o.borrow_mut().clear());
        WILL_UNHIDE.with(|h| h.borrow_mut().clear());
        #[cfg(debug_assertions)]
        held::reset();
    }

    #[test]
    fn normal_launch_never_holds_sheets() {
        reset_state();
        assert!(!app_active());
        assert!(!would_hold());
        let began = Rc::new(Cell::new(false));
        let cancelled = Rc::new(Cell::new(false));
        let b = began.clone();
        let c = cancelled.clone();
        assert!(sheet(1, 10, move || b.set(true), move || c.set(true)));
        assert!(began.get());
        assert!(!cancelled.get());
        assert!(!sheet_pending(1));
    }

    #[cfg(debug_assertions)]
    #[test]
    fn lane_launch_holds_sheets_while_inactive_and_releases_fifo_on_activation() {
        reset_state();
        hold_sheets_while_inactive(false);
        assert!(would_hold());
        assert!(!staging_for_review());

        let order = Rc::new(RefCell::new(Vec::new()));
        let o1 = order.clone();
        let o2 = order.clone();
        assert!(!sheet(1, 10, move || o1.borrow_mut().push(10), || {}));
        assert!(!sheet(1, 20, move || o2.borrow_mut().push(20), || {}));
        assert!(sheet_pending(1));
        assert!(!sheet_pending(2));
        assert!(order.borrow().is_empty());

        // Becoming active flips would_hold() to false and drains oldest first.
        set_app_active(true);
        assert!(!would_hold());
        assert!(!sheet_pending(1));
        assert_eq!(*order.borrow(), vec![10, 20]);

        // Deactivating restores hold mode.
        set_app_active(false);
        assert!(would_hold());
        reset_state();
    }

    #[cfg(debug_assertions)]
    #[test]
    fn forget_sheet_and_forget_sheets_on_cancel_without_reentrancy_panic() {
        reset_state();
        hold_sheets_while_inactive(true);
        assert!(staging_for_review());

        let cancelled = Rc::new(RefCell::new(Vec::new()));
        let c1 = cancelled.clone();
        let c2 = cancelled.clone();
        let c3 = cancelled.clone();
        assert!(!sheet(7, 100, || {}, move || {
            c1.borrow_mut().push(100);
            // Re-entrant queue during cancel must not panic.
            assert!(!sheet(8, 200, || {}, || {}));
        }));
        assert!(!sheet(7, 101, || {}, move || c2.borrow_mut().push(101)));
        assert!(!sheet(9, 102, || {}, move || c3.borrow_mut().push(102)));

        forget_sheet(100);
        assert_eq!(*cancelled.borrow(), vec![100]);
        assert!(sheet_pending(8));
        assert!(sheet_pending(7));

        forget_sheets_on(7);
        assert_eq!(*cancelled.borrow(), vec![100, 101]);
        assert!(!sheet_pending(7));
        assert!(sheet_pending(9));

        reset_state();
    }

    #[test]
    fn app_hidden_defers_when_shown_and_fires_unhide_trace_hook() {
        reset_state();
        let unhide_events = Rc::new(Cell::new(0usize));
        let u = unhide_events.clone();
        on_will_unhide(move || u.set(u.get() + 1));

        let shown_order = Rc::new(RefCell::new(Vec::new()));
        let s0 = shown_order.clone();
        when_shown(move || s0.borrow_mut().push("immediate"));
        assert_eq!(*shown_order.borrow(), vec!["immediate"]);
        assert_eq!(waiting_for_shown(), 0);

        set_app_hidden(true);
        assert!(app_hidden());
        let s1 = shown_order.clone();
        let s2 = shown_order.clone();
        when_shown(move || s1.borrow_mut().push("first"));
        when_shown(move || s2.borrow_mut().push("second"));
        assert_eq!(waiting_for_shown(), 2);
        assert_eq!(unhide_events.get(), 0);

        // Unhiding fires the trace hook once and drains queued orderings in order.
        set_app_hidden(false);
        assert!(!app_hidden());
        assert_eq!(waiting_for_shown(), 0);
        assert_eq!(unhide_events.get(), 1);
        assert_eq!(*shown_order.borrow(), vec!["immediate", "first", "second"]);

        // Calling set_app_hidden(false) again when already visible is a no-op.
        set_app_hidden(false);
        assert_eq!(unhide_events.get(), 1);
        reset_state();
    }
}
