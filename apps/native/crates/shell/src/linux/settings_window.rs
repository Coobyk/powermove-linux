//! Portable Linux Settings chrome contract.
use serde_json::json;

pub fn sidebar_width() -> f64 {
    crate::scale().settings.sidebar as f64
}
pub fn default_size() -> (f64, f64) {
    let s = crate::scale().settings;
    (s.window_width as f64, s.window_default_height as f64)
}
pub fn min_size() -> (f64, f64) {
    let s = crate::scale().settings;
    (s.window_width as f64, s.window_height as f64)
}
pub fn page_inset() -> f64 {
    crate::scale().settings.page_inset as f64
}
pub fn tile_image_size(side: f64) -> (f64, f64) {
    (side, side)
}
pub fn is_settings<W>(_window: &W) -> bool {
    false
}

#[derive(Clone, Debug, PartialEq)]
pub struct Section {
    pub id: String,
    pub title: String,
    pub account_name: Option<String>,
    pub account_email: Option<String>,
    pub dim: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Select(String),
    Search(String),
    Escape,
    Back,
    Forward,
}

pub fn group_of(id: &str) -> Option<&'static str> {
    match id {
        "providers" | "agents" | "transcription" => Some("Agents & Providers"),
        "extensions" | "privacy" | "about" => Some("Powermove"),
        _ => None,
    }
}

/// Linux Settings content is GPUI-rendered. The chrome object preserves the
/// same event/report/state contract even though no AppKit views are hosted.
pub struct SettingsChrome {
    sender: async_channel::Sender<Event>,
    sections: std::cell::RefCell<Vec<Section>>,
    active: std::cell::RefCell<String>,
    search: std::cell::RefCell<String>,
}

impl SettingsChrome {
    pub fn install<V>(_view: V, sender: async_channel::Sender<Event>) -> Option<Self> {
        Some(Self {
            sender,
            sections: Default::default(),
            active: Default::default(),
            search: Default::default(),
        })
    }
    pub fn show(&self, sections: &[Section], active: &str) {
        *self.sections.borrow_mut() = sections.to_vec();
        *self.active.borrow_mut() = active.to_owned();
    }
    pub fn page(&self) {}
    pub fn report(&self) -> serde_json::Value {
        json!({
            "platform": "linux",
            "sections": self.sections.borrow().len(),
            "active": self.active.borrow().clone(),
            "search": self.search.borrow().clone(),
        })
    }
    pub fn update_sidebar_appearance(&self) {}
    pub fn focus_search(&self) {}
    pub fn set_search(&self, text: &str) {
        *self.search.borrow_mut() = text.to_owned();
        let _ = self.sender.try_send(Event::Search(text.to_owned()));
    }
}

/// A GPUI window can install Settings chrome directly on Linux; the value is
/// a token rather than an AppKit view pointer.
#[derive(Clone, Debug, Default)]
pub struct SettingsView;
pub fn gpui_view<T: Default>(_window: &gpui::Window) -> Option<T> {
    Some(T::default())
}

pub fn tile_png(id: &str, dark: bool, side: f64, scale: f64) -> Option<Vec<u8>> {
    let glyph = crate::icons::glyph(id)?;
    let px = (side * scale).ceil().max(1.) as u32;
    let color = if dark { 0xffffff } else { 0x000000 };
    let bgra = crate::icons::tinted_bgra(glyph, px, color, 0.)?;
    let png = image::RgbaImage::from_raw(px, px, bgra)?;
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(png)
        .write_to(&mut out, image::ImageFormat::Png)
        .ok()?;
    Some(out.into_inner())
}
#[derive(Clone, Debug, Default)]
pub struct NativeImage;
#[derive(Clone, Debug, Default)]
pub struct NativeFont;
#[derive(Clone, Debug, Default)]
pub struct NativeColor;
#[derive(Clone, Debug, Default)]
pub struct NativeScrollView;

pub fn font(_size: f32, _weight: f32) -> NativeFont {
    NativeFont
}
pub fn form_background(_group: bool) -> NativeColor {
    NativeColor
}
pub fn extension_list_scroll<T>(_marker: T) -> NativeScrollView {
    NativeScrollView
}
pub fn tile_image(_id: &str, _dark: bool, _side: f64) -> Option<NativeImage> {
    Some(NativeImage)
}
pub fn svg_image(_svg: &str, _size: impl Copy) -> Option<NativeImage> {
    Some(NativeImage)
}

pub fn remembered_section() -> Option<String> {
    std::env::var("PM_SETTINGS_SECTION")
        .ok()
        .filter(|s| !s.is_empty())
}
pub fn remember_section(id: &str) {
    unsafe {
        std::env::set_var("PM_SETTINGS_SECTION", id);
    }
}
