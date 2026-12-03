// Cargo test targets cannot be gated by target OS. This shim keeps the macOS
//-only composer keyboard test out of Linux builds while preserving it byte-for-byte on macOS.
#[cfg(target_os = "macos")]
include!("../../../vendor/gpui-ce/crates/gpui_macos/src/native_text_keyboard.rs");

#[cfg(not(target_os = "macos"))]
fn main() {}
