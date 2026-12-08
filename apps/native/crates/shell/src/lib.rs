//! Shell contracts run headlessly; AppKit/GPUI presentation is macOS-only.
pub mod agent_launcher;
/// Settings › General › "Open projects in": Separate windows (the default,
/// owner 2026-11-25) or Tabs. The app sets it from the setting at launch and
/// whenever it changes; the next project opened follows it.
static TABS_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Projects open as tabs of the window in use (else each in a window of its own).
pub fn tabs_mode() -> bool {
    TABS_MODE.load(std::sync::atomic::Ordering::Relaxed)
}
/// Sets the mode for the projects opened from now on.
pub fn set_tabs_mode(tabs: bool) {
    TABS_MODE.store(tabs, std::sync::atomic::Ordering::Relaxed);
}
pub mod agent_menu;
pub mod area;
pub mod brand;
pub mod drag;
pub mod ease;
pub mod grade;
pub mod input;
pub mod integration;
pub mod keyboard;
pub mod keymap;
pub mod kit;
pub mod layout;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
#[path = "linux/viewer_overlay.rs"]
pub mod viewer_overlay;
#[cfg(target_os = "linux")]
#[path = "linux/viewer_share.rs"]
pub mod viewer_share;
#[cfg(target_os = "macos")]
mod macos;
/// The tokens that do not change with the appearance (sizes, text steps,
/// ink steps, fixed art colours): readable on any thread, without AppKit.
pub fn scale() -> &'static pm_design::Tokens {
    static SCALE: std::sync::OnceLock<pm_design::Tokens> = std::sync::OnceLock::new();
    SCALE.get_or_init(|| pm_design::Tokens::new(pm_design::Scheme::Dark, Default::default()))
}
pub mod icons;
pub mod menu;
pub mod menu_input;
pub mod motion;
#[cfg(target_os = "macos")]
mod native;
#[cfg(target_os = "linux")]
#[path = "linux/native.rs"]
mod native;
#[cfg(target_os = "macos")]
pub mod native_control;
#[cfg(target_os = "linux")]
#[path = "linux/native_control.rs"]
pub mod native_control;
pub mod pill;
#[cfg(target_os = "macos")]
pub mod glass_bar;
#[cfg(target_os = "linux")]
#[path = "linux/glass_bar.rs"]
pub mod glass_bar;
#[cfg(target_os = "macos")]
pub mod region_pick;
#[cfg(target_os = "linux")]
#[path = "linux/region_pick.rs"]
pub mod region_pick;
pub mod scopes;
pub mod session;
#[cfg(target_os = "macos")]
pub mod settings_window;
#[cfg(target_os = "linux")]
#[path = "linux/settings_window.rs"]
pub mod settings_window;
#[cfg(target_os = "macos")]
pub mod slot_stage;
#[cfg(target_os = "linux")]
#[path = "linux/slot_stage.rs"]
pub mod slot_stage;
pub mod symbol;
pub mod telemetry;
#[cfg(target_os = "macos")]
pub mod text;
#[cfg(target_os = "linux")]
#[path = "linux/text.rs"]
pub mod text;
pub mod theme;
pub mod transient;
pub mod typing;
pub mod view;
pub mod welcome;
pub mod welcome_view;
pub mod workspace;
#[cfg(target_os = "linux")]
pub use native::{NativeFrame, NativeSize, NativeView, NativeWindow};
#[cfg(target_os = "linux")]
pub use linux::open_editor_tab;
#[cfg(target_os = "linux")]
pub(crate) use linux::open_settings;
#[cfg(target_os = "linux")]
pub use linux::{
    Finish, Gate, OpenUrls, host_of, json_menu, left_button_held, open_editor,
    refresh_appearance, run, run_gated, run_integrated, scheme_override, set_scheme_override,
    smoke, tokens,
};
#[cfg(target_os = "linux")]
pub use linux::colour_sample::sample_screen_colour;
#[cfg(target_os = "linux")]
pub use linux::quick_look::{
    Preview, QuickLookItem, Resolve, quick_look_install, quick_look_show_at, quick_look_showing,
    quick_look_toggle,
};
#[cfg(all(debug_assertions, target_os = "macos"))]
pub use macos::capture_app;
#[cfg(target_os = "macos")]
pub use macos::open_editor_tab;
#[cfg(target_os = "macos")]
pub(crate) use macos::open_settings;
#[cfg(target_os = "macos")]
pub use macos::{
    Finish, Gate, OpenUrls, left_button_held, open_editor, run, run_gated, run_integrated,
    run_with_device, smoke, tokens,
};
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use native::agent_chooser::Spec as ChooserSpec;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use native::{
    ADD, ADD_3D, AgentStatus, Command, ExportActivity, FlowchartRow, Host, MenuEntry, SHAPES,
    TaskStatus, accent_color, agent_menu_windows, apply_tabs_mode, capture_agent_picker,
    check_palette_typing, check_view3d, document_subtitle, editor_window_tabbing, flush_typing,
    front_window_id, history_titles, live_window_ids, native_color, opens_in_place, popover_frame,
    project_menu_entries, request_close, resize_from_top, send_menu_command, set_viewer_preference,
    system_accent, viewer_preference, viewer_slot, viewer_window, window_backdrop, zoom_limit,
};
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use native::{
    ExtensionAddMenuItem, ExtensionMenuItem, ExtensionMenuSection, ExtensionToolbarItem,
    ExtensionToolbarMod, bring_forward, install_menus, quit_blocker_window, set_extension_menus,
    set_quit_hook, show_in_tab_group,
};
#[cfg(target_os = "macos")]
#[doc(hidden)]
pub use native::{ToolsGeometry, tools_geometry};
pub use native::{
    composer_passes, front_restoring, restore_arranging, set_front_restoring, window_shown,
};

#[cfg(all(test, target_os = "macos"))]
mod utility_capture_tests;

// Keep pure model and headless dock regressions available under `cargo test --lib`.
// The standalone native-window harnesses are intentionally separate.
#[cfg(test)]
extern crate self as pm_shell;
#[cfg(all(test, target_os = "macos"))]
#[path = "../tests/dock_scroll.rs"]
mod regression_dock_scroll;
#[cfg(all(test, target_os = "macos"))]
#[path = "../tests/docking_electron.rs"]
mod regression_docking_electron;
#[cfg(all(test, target_os = "macos"))]
#[path = "../tests/docking_feel.rs"]
mod regression_docking_feel;
#[cfg(all(test, target_os = "macos"))]
#[path = "../tests/docking_main.rs"]
mod regression_docking_main;
#[cfg(all(test, target_os = "macos"))]
#[path = "../tests/models.rs"]
mod regression_models;
#[cfg(all(test, target_os = "macos"))]
#[path = "../tests/shell2.rs"]
mod regression_shell2;
#[cfg(all(test, target_os = "macos"))]
#[path = "../tests/shell3.rs"]
mod regression_shell3;
#[cfg(target_os = "macos")]
pub mod stage;
#[cfg(target_os = "linux")]
#[path = "linux/stage.rs"]
pub mod stage;
#[cfg(target_os = "macos")]
pub mod wave;
