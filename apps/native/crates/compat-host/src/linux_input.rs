//! GDK events synthesized from [`PageInput`] for an offscreen WebKit view, so
//! WebKit sees the pointer, wheel and keyboard as from a real window.
use crate::{Modifiers, PageInput};
use gtk::{gdk, gdk::ffi as gdk_sys, glib, glib::translate::ToGlibPtr, prelude::*};
use webkit2gtk::WebView;

fn time() -> u32 {
    (glib::monotonic_time() / 1000) as u32
}

fn state(modifiers: Modifiers, buttons: u8) -> gdk_sys::GdkModifierType {
    let mut state = 0;
    if modifiers.shift {
        state |= gdk_sys::GDK_SHIFT_MASK;
    }
    if modifiers.control {
        state |= gdk_sys::GDK_CONTROL_MASK;
    }
    if modifiers.alt {
        state |= gdk_sys::GDK_MOD1_MASK;
    }
    if modifiers.platform {
        state |= gdk_sys::GDK_SUPER_MASK | gdk_sys::GDK_MOD4_MASK;
    }
    for (bit, mask) in [
        (1, gdk_sys::GDK_BUTTON1_MASK),
        (2, gdk_sys::GDK_BUTTON2_MASK),
        (4, gdk_sys::GDK_BUTTON3_MASK),
    ] {
        if buttons & bit != 0 {
            state |= mask;
        }
    }
    state
}

fn button_mask(button: u32) -> u8 {
    match button {
        1 => 1,
        2 => 2,
        3 => 4,
        _ => 0,
    }
}

struct Devices {
    pointer: *mut gdk_sys::GdkDevice,
    keyboard: *mut gdk_sys::GdkDevice,
    display: *mut gdk_sys::GdkDisplay,
}

fn devices(window: &gdk::Window) -> Option<Devices> {
    let display = window.display();
    let seat = display.default_seat()?;
    let pointer = seat.pointer()?;
    let keyboard = seat.keyboard()?;
    Some(Devices {
        pointer: pointer.to_glib_none().0,
        keyboard: keyboard.to_glib_none().0,
        display: display.to_glib_none().0,
    })
}

/// Allocates an event for `window`; the event owns a reference to it.
unsafe fn new_event(
    kind: gdk_sys::GdkEventType,
    window: &gdk::Window,
    device: *mut gdk_sys::GdkDevice,
) -> *mut gdk_sys::GdkEvent {
    unsafe {
        let event = gdk_sys::gdk_event_new(kind);
        let any = event as *mut gdk_sys::GdkEventAny;
        (*any).window = window.to_glib_full();
        (*any).send_event = 1;
        gdk_sys::gdk_event_set_device(event, device);
        gdk_sys::gdk_event_set_source_device(event, device);
        event
    }
}

unsafe fn deliver(event: *mut gdk_sys::GdkEvent) {
    unsafe {
        gtk::ffi::gtk_main_do_event(event);
        gdk_sys::gdk_event_free(event);
    }
}

/// GDK keyval for GPUI's key name, or the typed character's.
pub(crate) fn keyval(key: &str, text: Option<&str>) -> Option<u32> {
    let named = match key {
        "enter" => 0xff0d,
        "backspace" => 0xff08,
        "tab" => 0xff09,
        "escape" => 0xff1b,
        "left" => 0xff51,
        "up" => 0xff52,
        "right" => 0xff53,
        "down" => 0xff54,
        "home" => 0xff50,
        "end" => 0xff57,
        "pageup" => 0xff55,
        "pagedown" => 0xff56,
        "delete" => 0xffff,
        "insert" => 0xff63,
        "space" => 0x20,
        "shift" => 0xffe1,
        "control" => 0xffe3,
        "alt" => 0xffe9,
        "platform" => 0xffeb,
        _ => 0,
    };
    if named != 0 {
        return Some(named);
    }
    if let Some(n) = key.strip_prefix('f').and_then(|n| n.parse::<u32>().ok())
        && (1..=24).contains(&n)
    {
        return Some(0xffbe + n - 1);
    }
    let ch = text
        .filter(|t| t.chars().count() == 1)
        .and_then(|t| t.chars().next())
        .or_else(|| {
            (key.chars().count() == 1)
                .then(|| key.chars().next())
                .flatten()
        })?;
    Some(unsafe { gdk_sys::gdk_unicode_to_keyval(ch as u32) })
}

fn hardware_keycode(display: *mut gdk_sys::GdkDisplay, keyval: u32) -> u16 {
    unsafe {
        let keymap = gdk_sys::gdk_keymap_get_for_display(display);
        let mut keys: *mut gdk_sys::GdkKeymapKey = std::ptr::null_mut();
        let mut count = 0;
        if keymap.is_null()
            || gdk_sys::gdk_keymap_get_entries_for_keyval(keymap, keyval, &mut keys, &mut count)
                == 0
            || keys.is_null()
        {
            return 0;
        }
        let code = (*keys).keycode as u16;
        glib::ffi::g_free(keys as *mut _);
        code
    }
}

/// Gives the page's toplevel keyboard focus, or takes it away.
/// Sent to the web view itself (`gtk_widget_send_focus_change`): an offscreen
/// toplevel's own focus-in handling queries an X pointer it does not have.
pub(crate) fn focus(toplevel: &gtk::Window, web: &WebView, on: bool) {
    let Some(window) = web.window() else {
        return;
    };
    let Some(devices) = devices(&window) else {
        return;
    };
    if on {
        toplevel.set_focus(Some(web));
    }
    unsafe {
        let event = new_event(gdk_sys::GDK_FOCUS_CHANGE, &window, devices.keyboard);
        (*(event as *mut gdk_sys::GdkEventFocus)).in_ = i16::from(on);
        gtk::ffi::gtk_widget_send_focus_change(
            web.upcast_ref::<gtk::Widget>().to_glib_none().0,
            event,
        );
        gdk_sys::gdk_event_free(event);
    }
}

/// The pointer left the page: hover state ends.
pub(crate) fn leave(web: &WebView) {
    let Some(window) = web.window() else { return };
    let Some(devices) = devices(&window) else {
        return;
    };
    unsafe {
        let event = new_event(gdk_sys::GDK_LEAVE_NOTIFY, &window, devices.pointer);
        let crossing = event as *mut gdk_sys::GdkEventCrossing;
        (*crossing).time = time();
        (*crossing).x = -1.;
        (*crossing).y = -1.;
        (*crossing).mode = gdk_sys::GDK_CROSSING_NORMAL;
        (*crossing).detail = gdk_sys::GDK_NOTIFY_ANCESTOR;
        deliver(event);
    }
}

/// Delivers `input` (already in page pixels) to `web` inside `toplevel`.
pub(crate) fn dispatch(toplevel: &gtk::Window, web: &WebView, input: &PageInput) {
    let Some(window) = web.window() else { return };
    let Some(devices) = devices(&window) else {
        return;
    };
    unsafe {
        match *input {
            PageInput::Move {
                x,
                y,
                buttons,
                modifiers,
            } => {
                let event = new_event(gdk_sys::GDK_MOTION_NOTIFY, &window, devices.pointer);
                let motion = event as *mut gdk_sys::GdkEventMotion;
                (*motion).time = time();
                (*motion).x = x;
                (*motion).y = y;
                (*motion).x_root = x;
                (*motion).y_root = y;
                (*motion).state = state(modifiers, buttons);
                deliver(event);
            }
            PageInput::Down {
                x,
                y,
                button,
                clicks,
                modifiers,
            } => {
                let kinds: &[gdk_sys::GdkEventType] = match clicks {
                    2 => &[gdk_sys::GDK_BUTTON_PRESS, gdk_sys::GDK_DOUBLE_BUTTON_PRESS],
                    n if n >= 3 => &[gdk_sys::GDK_BUTTON_PRESS, gdk_sys::GDK_TRIPLE_BUTTON_PRESS],
                    _ => &[gdk_sys::GDK_BUTTON_PRESS],
                };
                for kind in kinds {
                    let event = new_event(*kind, &window, devices.pointer);
                    let press = event as *mut gdk_sys::GdkEventButton;
                    (*press).time = time();
                    (*press).x = x;
                    (*press).y = y;
                    (*press).x_root = x;
                    (*press).y_root = y;
                    (*press).button = button;
                    (*press).state = state(modifiers, 0);
                    deliver(event);
                }
                web.grab_focus();
            }
            PageInput::Up {
                x,
                y,
                button,
                modifiers,
            } => {
                let event = new_event(gdk_sys::GDK_BUTTON_RELEASE, &window, devices.pointer);
                let release = event as *mut gdk_sys::GdkEventButton;
                (*release).time = time();
                (*release).x = x;
                (*release).y = y;
                (*release).x_root = x;
                (*release).y_root = y;
                (*release).button = button;
                (*release).state = state(modifiers, button_mask(button));
                deliver(event);
            }
            PageInput::Scroll {
                x,
                y,
                dx,
                dy,
                modifiers,
            } => {
                let event = new_event(gdk_sys::GDK_SCROLL, &window, devices.pointer);
                let scroll = event as *mut gdk_sys::GdkEventScroll;
                (*scroll).time = time();
                (*scroll).x = x;
                (*scroll).y = y;
                (*scroll).x_root = x;
                (*scroll).y_root = y;
                (*scroll).direction = gdk_sys::GDK_SCROLL_SMOOTH;
                (*scroll).delta_x = dx;
                (*scroll).delta_y = dy;
                (*scroll).state = state(modifiers, 0);
                deliver(event);
            }
            PageInput::Key {
                down,
                ref key,
                ref text,
                modifiers,
            } => {
                let Some(keyval) = keyval(key, text.as_deref()) else {
                    return;
                };
                let Some(top) = toplevel.window() else { return };
                let kind = if down {
                    gdk_sys::GDK_KEY_PRESS
                } else {
                    gdk_sys::GDK_KEY_RELEASE
                };
                let event = new_event(kind, &top, devices.keyboard);
                let k = event as *mut gdk_sys::GdkEventKey;
                (*k).time = time();
                (*k).state = state(modifiers, 0);
                (*k).keyval = keyval;
                (*k).hardware_keycode = hardware_keycode(devices.display, keyval);
                (*k).is_modifier = u32::from(matches!(
                    key.as_str(),
                    "shift" | "control" | "alt" | "platform"
                ));
                let typed = text.as_deref().filter(|_| down && !modifiers.control);
                if let Some(typed) = typed {
                    (*k).string = typed.to_glib_full();
                    (*k).length = typed.len() as i32;
                }
                deliver(event);
            }
        }
    }
}
