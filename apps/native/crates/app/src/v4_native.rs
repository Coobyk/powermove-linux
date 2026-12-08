//! System-menu facade for v4 controls. macOS uses AppKit menu tracking;
//! Linux uses the portable shell menu seam and keeps all pure menu-model
//! behaviour identical.
#[cfg(target_os = "macos")]
mod v4_native_macos;
#[cfg(target_os = "macos")]
pub use v4_native_macos::*;

#[cfg(not(target_os = "macos"))]
mod linux_impl {
    use gpui::{App, Window};
    use serde_json::Value;

    #[cfg(test)]
    thread_local! {
        static SHOWN: std::cell::RefCell<Vec<Value>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    #[cfg(test)]
    pub fn last_menu() -> Vec<(String, bool)> {
        SHOWN.with(|shown| {
            shown
                .borrow()
                .iter()
                .map(|o| {
                    let label = o.get("label").and_then(Value::as_str).unwrap_or_default();
                    (
                        label.to_owned(),
                        o.get("checked") == Some(&Value::Bool(true)),
                    )
                })
                .collect()
        })
    }

    /// Where a menu opens. The geometry is retained so the portable shell menu
    /// implementation can hang it from the same control as macOS does.
    #[derive(Clone, Copy, Debug)]
    pub enum Place {
        Pointer,
        Below(gpui::Bounds<gpui::Pixels>),
        Above(gpui::Bounds<gpui::Pixels>),
    }

    pub fn menu(
        window: &mut Window,
        options: &[Value],
        cx: &mut App,
        choose: impl FnOnce(Option<usize>, &mut App) + 'static,
    ) {
        menu_at(window, options, Place::Pointer, cx, choose);
    }

    /// The menu opens in the editor window, drawn by the shell; `choose`
    /// hears the picked row's preorder index, or `None` when it closes. A
    /// window without a shell host (none draws menus) answers `None`.
    pub fn menu_at(
        window: &mut Window,
        options: &[Value],
        place: Place,
        cx: &mut App,
        choose: impl FnOnce(Option<usize>, &mut App) + 'static,
    ) {
        #[cfg(test)]
        SHOWN.with(|shown| *shown.borrow_mut() = options.to_vec());
        let Some(host) = pm_shell::host_of(window.window_handle()) else {
            cx.defer(move |cx| choose(None, cx));
            return;
        };
        let at = match place {
            Place::Pointer => window.mouse_position(),
            Place::Below(bounds) => bounds.bottom_left(),
            Place::Above(bounds) => bounds.origin,
        };
        let entries = pm_shell::json_menu(options);
        // The host may be borrowed by the caller: the menu opens next turn.
        cx.defer(move |_| {
            host.borrow()
                .pick_menu(&entries, f32::from(at.x), f32::from(at.y), Box::new(choose));
        });
    }

    /// Preorder identity keeps existing flat menu indices unchanged and gives
    /// every nested item its own receipt. Separators and submenu headers are
    /// never actions.
    pub fn menu_item(options: &[Value], index: usize) -> Option<&Value> {
        fn find<'a>(options: &'a [Value], index: usize, next: &mut usize) -> Option<&'a Value> {
            for option in options {
                let current = *next;
                *next += 1;
                if current == index {
                    return Some(option);
                }
                if let Some(found) = find(children(option), index, next) {
                    return Some(found);
                }
            }
            None
        }
        find(options, index, &mut 0)
    }

    fn children(option: &Value) -> &[Value] {
        option
            .get("children")
            .and_then(Value::as_array)
            .map_or(&[], Vec::as_slice)
    }

    /// The same winning providers and saved recents used by the Effects panel.
    pub fn effect_options(state: &pm_kernel::state::StateSnapshot) -> Vec<Value> {
        use serde_json::json;
        use std::collections::{BTreeMap, BTreeSet};
        let mut providers = BTreeMap::new();
        for entry in state.registries.get("effects").into_iter().flatten() {
            providers.insert(entry.id.clone(), &entry.definition);
        }
        let item = |id: &str, definition: &pm_model::Value| json!({"id":id,"label":definition.get("label").and_then(pm_model::Value::as_str).unwrap_or(id)});
        let mut result = Vec::new();
        let mut seen = BTreeSet::new();
        let recent = state
            .settings
            .get("ext.builtin.effects")
            .and_then(|v| v.get("pm.fx.recent"))
            .and_then(pm_model::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(pm_model::Value::as_str)
            .filter(|id| seen.insert((*id).to_owned()))
            .filter_map(|id| providers.get(id).map(|definition| item(id, definition)))
            .take(8)
            .collect::<Vec<_>>();
        if !recent.is_empty() {
            result.push(json!({"label":"Recent","children":recent}));
        }
        let mut groups = BTreeMap::<String, Vec<Value>>::new();
        for (id, definition) in providers {
            let group = definition
                .get("group")
                .and_then(pm_model::Value::as_str)
                .unwrap_or("");
            groups
                .entry(group.into())
                .or_default()
                .push(item(&id, definition));
        }
        for (group, items) in groups {
            if group.is_empty() {
                result.extend(items);
            } else {
                result.push(json!({"label":group,"children":items}));
            }
        }
        result
    }

    /// Speaks `message` through the active window's AccessKit live region
    /// (AT-SPI `Announcement`), where macOS posts an NSAccessibility
    /// announcement.
    pub fn announce<W>(_window: &W, message: &str) {
        gpui::a11y_announce(message);
    }
}
#[cfg(not(target_os = "macos"))]
pub use linux_impl::*;
