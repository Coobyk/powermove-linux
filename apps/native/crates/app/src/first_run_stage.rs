//! The first run on the stage (`pm_shell::stage`): the intro, then the
//! first-run steps in the Welcome window (drawn by the wave, then a real
//! window on the same rectangle, as the stage's lights go down and the stage
//! leaves), then the hand-off into the app. Also the intro replayed from Help
//! and `--replay-onboarding`.
#[cfg(target_os = "macos")]
mod macos_stage {
use gpui::{AnyWindowHandle, AppContext, Bounds, Entity, WindowHandle};
use pm_shell::{
    stage::{
        CueSheet, Stage, StageEvent,
        native_window::{self, OnClose},
    },
    welcome::{Button, Frame},
    welcome_view::{OnAction, WelcomeView},
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

/// The stage, the card on it, and the real Welcome window once it is live.
#[derive(Clone)]
pub struct StageWindow {
    pub window: WindowHandle<Stage>,
    stage: Entity<Stage>,
    card: Rc<RefCell<Entity<WelcomeView>>>,
    on_action: OnAction,
    native: Rc<RefCell<Option<AnyWindowHandle>>>,
    /// Hand-off has started: no late `WindowLive` event may open a new native
    /// Welcome window, and repeated hand-offs are ignored.
    handed_off: Rc<Cell<bool>>,
    /// The stage window has been removed (its lights went out, or the
    /// hand-off's safety net): never removed twice.
    stage_gone: Rc<Cell<bool>>,
    /// The window's close button quits (the first run); else it hands off
    /// (the intro replayed).
    quits: bool,
}
impl StageWindow {
    /// The window the person works in: the real Welcome window once live.
    pub fn activate(&self, cx: &mut gpui::App) {
        let native = *self.native.borrow();
        let _ = match native {
            Some(native) => native.update(cx, |_, window, _| window.activate()),
            None => self.window.update(cx, |_, window, _| window.activate()),
        };
    }
    /// The wave has drawn the window: the Welcome moves into a real window
    /// on the same rectangle, with a card of its own.
    fn go_native(&self, stage: Entity<Stage>, cx: &mut gpui::App) {
        if self.handed_off.get() || self.native.borrow().is_some() {
            return;
        }
        let Ok((bounds, stage_ns)) = self.window.update(cx, |s, window, _| {
            let screen = window.bounds();
            let rect = s.welcome_rect(screen.size);
            (
                Bounds::new(screen.origin + rect.origin, rect.size),
                native_window::ns_window(window),
            )
        }) else {
            return;
        };
        let (frame, tokens) = {
            let card = self.card.borrow();
            let card = card.read(cx);
            (card.frame.clone(), card.tokens.clone())
        };
        let on_action = self.on_action.clone();
        let made = self.card.clone();
        let this = self.clone();
        let on_close: OnClose = Rc::new(move |_, cx| {
            if this.quits {
                cx.quit();
                true
            } else {
                this.hand_off(cx);
                false
            }
        });
        let card = move |_: &mut gpui::Window, cx: &mut gpui::App| {
            let card = cx.new(|cx| {
                let mut c = WelcomeView::new(tokens, frame, on_action, cx);
                c.stage = true;
                c
            });
            *made.borrow_mut() = card.clone();
            card
        };
        match native_window::open(stage, stage_ns, bounds, card, on_close, cx) {
            Ok(handle) => {
                native_window::show(handle.into(), cx);
                *self.native.borrow_mut() = Some(handle.into());
            }
            // The stage keeps drawing the window.
            Err(error) => eprintln!("The Welcome window could not open: {error:#}"),
        }
    }
    /// The card shows `frame`; a new step (another surface) arrives with
    /// the wave from the card before.
    pub fn set_frame(&self, frame: Frame, cx: &mut gpui::App) {
        let card = self.card.borrow().clone();
        if card.read(cx).frame.surface == frame.surface {
            card.update(cx, |c, cx| c.set_frame(frame, cx));
            return;
        }
        let tokens = card.read(cx).tokens.clone();
        let on_action = self.on_action.clone();
        let next = cx.new(|cx| {
            let mut c = WelcomeView::new(tokens, frame, on_action, cx);
            c.stage = true;
            c
        });
        *self.card.borrow_mut() = next.clone();
        // The `Stage` entity, not its window: once the Welcome has its own
        // window the stage window has gone.
        self.stage
            .update(cx, |stage, cx| stage.set_card(next.clone(), cx));
        let holder = self.native.borrow().unwrap_or_else(|| self.window.into());
        let _ = holder.update(cx, |_, window, cx| {
            next.update(cx, |c, cx| c.hold_focus(window, cx));
        });
    }
    /// The last step: the window eases out and the app's first window,
    /// opened a moment before, is there. Whatever is left of the stage (the
    /// intro replayed, a hand-off while its lights were still going down)
    /// fades with it; a stage already gone stays gone.
    pub fn hand_off(&self, cx: &mut gpui::App) {
        if self.handed_off.replace(true) {
            return;
        }
        let this = self.clone();
        cx.spawn(async move |cx| {
            // A few frames for the app's window to draw.
            cx.background_executor()
                .timer(std::time::Duration::from_millis(120))
                .await;
            let deadline = cx.update(|cx| {
                if let Some(native) = this.native.borrow_mut().take() {
                    native_window::ease_out(native, cx);
                }
                // The `Stage` entity directly, not through the window: that
                // update fails while the stage window is mid-draw, and the
                // entity outlives a stage window already gone.
                this.stage.update(cx, |stage, cx| stage.hand_off(cx));
                this.stage.read(cx).sheet.dim_out.seconds + 0.45
            });
            // Safety net: a fullscreen Space switch or an occluded window
            // stops the stage drawing before its lights are out; never leave
            // the status-level veil on screen.
            cx.background_executor()
                .timer(std::time::Duration::from_secs_f64(deadline))
                .await;
            cx.update(|cx| this.remove_stage(cx));
        })
        .detach();
    }
    /// The stage's lights are out: its window goes, once, and the Welcome
    /// (if it is still up) becomes an ordinary window.
    fn remove_stage(&self, cx: &mut gpui::App) {
        if self.stage_gone.replace(true) {
            return;
        }
        remove_window_reliably(self.window.into(), cx);
        let native = *self.native.borrow();
        if let Some(native) = native {
            native_window::stage_left(native, cx);
        }
    }
}

/// Removes `handle`, retrying once via `cx.defer` if the window is currently
/// borrowed on GPUI's update stack.
fn remove_window_reliably(handle: AnyWindowHandle, cx: &mut gpui::App) {
    if handle.update(cx, |_, window, _| window.remove_window()).is_err() {
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        });
    }
}

/// Opens the stage over the display with `frame` in its window; `intro`
/// plays the intro first (the first launch's Welcome).
pub fn open(
    frame: Frame,
    on_action: OnAction,
    intro: bool,
    quits: bool,
    on_sound: pm_shell::stage::OnSound,
    cx: &mut gpui::App,
) -> anyhow::Result<StageWindow> {
    // The stage is a screening room: its own dark scheme whatever the
    // system's, with the person's accessibility settings.
    let tokens = pm_design::Tokens::new(pm_design::Scheme::Dark, pm_shell::tokens().accessibility);
    let card = Rc::new(RefCell::new(None::<Entity<WelcomeView>>));
    let made = card.clone();
    let action = on_action.clone();
    let window = pm_shell::stage::open_stage(
        move |_, cx| {
            let mut stage = Stage::new(tokens.clone(), CueSheet::default(), intro, cx);
            stage.on_sound(on_sound);
            let c = cx.new(|cx| {
                let mut c = WelcomeView::new(tokens, frame, action, cx);
                c.stage = true;
                c
            });
            stage.set_card(c.clone(), cx);
            *made.borrow_mut() = Some(c);
            stage
        },
        cx,
    )?;
    let card = card
        .borrow_mut()
        .take()
        .ok_or_else(|| anyhow::anyhow!("the stage opened without its card"))?;
    let stage = window.root(cx)?;
    let staged = StageWindow {
        window,
        stage: stage.clone(),
        card: Rc::new(RefCell::new(card)),
        on_action,
        native: Rc::default(),
        handed_off: Rc::new(Cell::new(false)),
        stage_gone: Rc::new(Cell::new(false)),
        quits,
    };
    let live = staged.clone();
    cx.subscribe(&stage, move |stage, event: &StageEvent, cx| match event {
        StageEvent::WindowLive => {
            // Defer out of `Stage::render` so `self.window` is no longer
            // borrowed on GPUI's update stack when `go_native` queries its bounds.
            let live = live.clone();
            cx.defer(move |cx| live.go_native(stage, cx));
        }
        StageEvent::Dark => {
            let live = live.clone();
            cx.defer(move |cx| live.remove_stage(cx));
        }
    })
    .detach();
    Ok(staged)
}

/// The intro again (Help › Replay Intro, `--replay-onboarding`):
/// the intro, then a window whose one action closes the stage. Nothing is
/// set up again.
pub fn replay(cx: &mut gpui::App) {
    let handle = Rc::new(RefCell::new(None::<StageWindow>));
    let close = handle.clone();
    let on_action: OnAction = Rc::new(move |id, cx| {
        if id == "done"
            && let Some(stage) = close.borrow().clone()
        {
            stage.hand_off(cx);
        }
    });
    let frame = Frame {
        surface: "S107-replay".into(),
        animate: true,
        preview: Some("welcome".into()),
        title: "Welcome to Powermove".into(),
        centred: true,
        buttons: vec![Button::new("done", "Done")],
        default: Some("done".into()),
        ..Frame::default()
    };
    match open(
        frame,
        on_action,
        true,
        false,
        Rc::new(crate::first_run::play_sound),
        cx,
    ) {
        Ok(stage) => *handle.borrow_mut() = Some(stage),
        Err(error) => eprintln!("The Welcome intro could not open: {error:#}"),
    }
}
}

#[cfg(target_os = "macos")]
pub use macos_stage::*;

#[cfg(not(target_os = "macos"))]
pub use linux_stage::*;

/// The first run on Linux's stage (`pm_shell::stage`): the same intro over a
/// clear fullscreen window, the Welcome coming up out of the mark's light,
/// then a real Welcome window on the same rectangle as the lights go down.
/// `POWERMOVE_NO_STAGE=1` (a desktop without a compositor) opens the plain
/// Welcome window instead.
#[cfg(not(target_os = "macos"))]
mod linux_stage {
use gpui::{AnyWindowHandle, AppContext, Entity, WindowHandle};
use pm_shell::{
    stage::{CueSheet, Stage, StageEvent},
    welcome::{Button, Frame},
    welcome_view::{OnAction, WelcomeView},
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

#[derive(Clone)]
pub struct StageWindow {
    pub window: WindowHandle<Stage>,
    stage: Entity<Stage>,
    card: Entity<WelcomeView>,
    on_action: OnAction,
    native: Rc<RefCell<Option<WindowHandle<WelcomeView>>>>,
    handed_off: Rc<Cell<bool>>,
    stage_gone: Rc<Cell<bool>>,
    quits: bool,
}
impl StageWindow {
    /// The window the person works in: the real Welcome window once live.
    pub fn activate(&self, cx: &mut gpui::App) {
        let native = *self.native.borrow();
        let _ = match native {
            Some(native) => native.update(cx, |_, window, _| window.activate()),
            None => self.window.update(cx, |_, window, _| window.activate()),
        };
    }
    /// The drawn window stands complete: the Welcome moves into a real
    /// window with the step it shows, and the stage's lights go down.
    fn go_native(&self, cx: &mut gpui::App) {
        if self.handed_off.get() || self.native.borrow().is_some() {
            return;
        }
        let (tokens, frame) = {
            let card = self.card.read(cx);
            (card.tokens.clone(), card.frame.clone())
        };
        match pm_shell::welcome_view::open_welcome_window(
            tokens,
            frame,
            self.on_action.clone(),
            "Welcome to Powermove",
            self.quits,
            cx,
        ) {
            Ok(native) => {
                *self.native.borrow_mut() = Some(native);
                let _ = native.update(cx, |_, window, _| window.activate());
                let any: AnyWindowHandle = native.into();
                self.stage.update(cx, |stage, cx| stage.host_natively(any, cx));
            }
            // The drawn window stays on the stage and works there.
            Err(e) => eprintln!("The Welcome window could not open: {e:#}"),
        }
    }
    pub fn set_frame(&self, frame: Frame, cx: &mut gpui::App) {
        let native = *self.native.borrow();
        if let Some(native) = native {
            let _ = native.update(cx, |view, _, cx| view.set_frame(frame, cx));
        } else {
            self.card.update(cx, |c, cx| c.set_frame(frame, cx));
        }
    }
    /// The last step: the Welcome window goes once the app's first window
    /// has drawn, and whatever is left of the stage fades with it.
    pub fn hand_off(&self, cx: &mut gpui::App) {
        if self.handed_off.replace(true) {
            return;
        }
        let this = self.clone();
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(120))
                .await;
            let deadline = cx.update(|cx| {
                if let Some(native) = this.native.borrow_mut().take() {
                    remove_window_reliably(native.into(), cx);
                }
                this.stage.update(cx, |stage, cx| stage.hand_off(cx));
                this.stage.read(cx).sheet.dim_out.seconds + 0.45
            });
            // Safety net: a stage that stopped drawing never stays up.
            cx.background_executor()
                .timer(std::time::Duration::from_secs_f64(deadline))
                .await;
            cx.update(|cx| this.remove_stage(cx));
        })
        .detach();
    }
    fn remove_stage(&self, cx: &mut gpui::App) {
        if self.stage_gone.replace(true) {
            return;
        }
        remove_window_reliably(self.window.into(), cx);
        let native = *self.native.borrow();
        if let Some(native) = native {
            let _ = native.update(cx, |_, window, _| window.activate());
        }
    }
}

fn remove_window_reliably(handle: AnyWindowHandle, cx: &mut gpui::App) {
    if handle.update(cx, |_, window, _| window.remove_window()).is_err() {
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        });
    }
}

/// Opens the stage over the display with `frame` in its window; `intro`
/// plays the intro first.
pub fn open(
    frame: Frame,
    on_action: OnAction,
    intro: bool,
    quits: bool,
    on_sound: pm_shell::stage::OnSound,
    cx: &mut gpui::App,
) -> anyhow::Result<StageWindow> {
    if std::env::var_os("POWERMOVE_NO_STAGE").is_some_and(|v| !v.is_empty() && v != "0") {
        anyhow::bail!("the stage is turned off (POWERMOVE_NO_STAGE)");
    }
    let tokens = pm_design::Tokens::new(pm_design::Scheme::Dark, pm_shell::tokens().accessibility);
    let card = Rc::new(RefCell::new(None::<Entity<WelcomeView>>));
    let made = card.clone();
    let action = on_action.clone();
    let window = pm_shell::stage::open_stage(
        move |_, cx| {
            let mut stage = Stage::new(tokens.clone(), CueSheet::default(), intro, cx);
            stage.on_sound(on_sound);
            let c = cx.new(|cx| {
                let mut c = WelcomeView::new(tokens, frame, action, cx);
                c.stage = true;
                c
            });
            stage.set_card(c.clone(), cx);
            *made.borrow_mut() = Some(c);
            stage
        },
        cx,
    )?;
    let card = card
        .borrow_mut()
        .take()
        .ok_or_else(|| anyhow::anyhow!("the stage opened without its card"))?;
    let stage = window.root(cx)?;
    let staged = StageWindow {
        window,
        stage: stage.clone(),
        card,
        on_action,
        native: Rc::default(),
        handed_off: Rc::new(Cell::new(false)),
        stage_gone: Rc::new(Cell::new(false)),
        quits,
    };
    let live = staged.clone();
    cx.subscribe(&stage, move |_, event: &StageEvent, cx| {
        let live = live.clone();
        match event {
            StageEvent::WindowLive => cx.defer(move |cx| live.go_native(cx)),
            StageEvent::Dark => cx.defer(move |cx| live.remove_stage(cx)),
        }
    })
    .detach();
    Ok(staged)
}

fn replay_frame() -> Frame {
    Frame {
        surface: "S107-replay".into(),
        animate: true,
        preview: Some("welcome".into()),
        title: "Welcome to Powermove".into(),
        centred: true,
        buttons: vec![Button::new("done", "Done")],
        default: Some("done".into()),
        ..Frame::default()
    }
}

/// The intro again (Help › Replay Intro, `--replay-onboarding`): the stage,
/// then a window whose Done hands off. Without the stage, Welcome's intro
/// film and the chime in a window whose Done closes it.
pub fn replay(cx: &mut gpui::App) {
    let handle = Rc::new(RefCell::new(None::<StageWindow>));
    let close = handle.clone();
    let on_action: OnAction = Rc::new(move |id, cx| {
        if id == "done"
            && let Some(stage) = close.borrow().clone()
        {
            stage.hand_off(cx);
        }
    });
    match open(
        replay_frame(),
        on_action,
        true,
        false,
        Rc::new(crate::first_run::play_sound),
        cx,
    ) {
        Ok(stage) => *handle.borrow_mut() = Some(stage),
        Err(error) => {
            eprintln!("The Welcome intro stage could not open: {error:#}");
            replay_window(cx);
        }
    }
}

fn replay_window(cx: &mut gpui::App) {
    let handle = Rc::new(RefCell::new(None::<WindowHandle<WelcomeView>>));
    let close = handle.clone();
    let on_action: OnAction = Rc::new(move |id, cx| {
        if id == "done"
            && let Some(window) = *close.borrow()
        {
            let _ = window.update(cx, |_, window, _| window.remove_window());
        }
    });
    match pm_shell::welcome_view::open_welcome_window(
        pm_shell::tokens(),
        replay_frame(),
        on_action,
        "Welcome to Powermove",
        false,
        cx,
    ) {
        Ok(window) => {
            *handle.borrow_mut() = Some(window);
            crate::first_run::play_chime();
        }
        Err(e) => eprintln!("Could not replay the intro: {e:#}"),
    }
}
}
