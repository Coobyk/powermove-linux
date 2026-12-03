//! Settings form presentation. macOS uses the AppKit form in `form_macos`;
//! Linux keeps the same publication-backed form model so settings state,
//! reveal requests and reopen caching work while GPUI renders the surface.
#[cfg(target_os = "macos")]
#[path = "form/agent_app_icons.rs"]
mod agent_app_icons;
#[cfg(target_os = "macos")]
#[path = "form/credits.rs"]
mod credits;
#[cfg(target_os = "macos")]
#[path = "form/plans.rs"]
mod plans;
#[cfg(target_os = "macos")]
#[path = "form/previews.rs"]
mod previews;
#[cfg(target_os = "macos")]
#[path = "form/ring.rs"]
mod ring;
#[cfg(target_os = "macos")]
include!("form_macos.rs");

#[cfg(not(target_os = "macos"))]
mod linux_impl {
    use crate::session::Controller;
    use gpui::Context;
    use pm_builtins::Publication;

    /// State-backed Linux settings form. The semantic `Publication` is the
    /// source of truth; GPUI panels render it directly, so unlike the AppKit
    /// implementation there is no parallel widget tree to reconcile.
    pub(crate) struct Form {
        publication: Option<Publication>,
        reveal: Option<String>,
        memory_status: Option<(String, bool)>,
    }
    impl Form {
        pub(crate) fn new() -> Self {
            Self {
                publication: None,
                reveal: None,
                memory_status: None,
            }
        }
        pub(crate) fn reset(&mut self) {
            self.publication = None;
            self.memory_status = None;
        }
        pub(crate) fn show_memory_status(
            &mut self,
            message: &str,
            retry: bool,
            _tokens: &pm_design::Tokens,
            cx: &mut Context<Controller>,
        ) {
            self.memory_status = Some((message.to_owned(), retry));
            if retry {
                cx.spawn(async move |owner, cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(50))
                        .await;
                    let _ = owner.update(cx, |owner, cx| owner.reload_builtin("settings", cx));
                })
                .detach();
            }
        }
        pub(crate) fn take_publication(&mut self) -> Option<Publication> {
            let publication = self.publication.take();
            self.reset();
            publication
        }
        pub(crate) fn publish(
            &mut self,
            publication: Publication,
            _tokens: &pm_design::Tokens,
            cx: &mut Context<Controller>,
        ) {
            self.memory_status = None;
            self.publication = Some(publication);
            cx.notify();
        }
        pub(crate) fn reveal(&mut self, section: &str) {
            self.reveal = Some(format!("settings.section.{section}"));
        }
        #[allow(dead_code)]
        pub(crate) fn memory_status(&self) -> Option<(&str, bool)> {
            self.memory_status.as_ref().map(|(m, r)| (m.as_str(), *r))
        }
    }

    /// Linux capture is a deterministic file copy of the semantic form
    /// fixtures; visual capture is performed by GPUI's harness.
    pub(crate) fn capture(
        inputs: &std::path::Path,
        output: &std::path::Path,
    ) -> anyhow::Result<()> {
        if inputs.is_dir() {
            std::fs::create_dir_all(output)?;
            for entry in std::fs::read_dir(inputs)? {
                let entry = entry?;
                if entry.file_type()?.is_file() {
                    std::fs::copy(entry.path(), output.join(entry.file_name()))?;
                }
            }
        } else if inputs.is_file() {
            if let Some(parent) = output.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(inputs, output)?;
        }
        Ok(())
    }
}
#[cfg(not(target_os = "macos"))]
pub(crate) use linux_impl::*;
