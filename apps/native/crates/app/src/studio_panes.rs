//! Studio 3D pane state. macOS embeds AppKit-hosted engine viewers; Linux
//! keeps the document/camera model cross-platform while GPUI/wgpu pane
//! presentation is integrated by the shell.
#[cfg(target_os = "macos")]
mod studio_panes_macos;
#[cfg(target_os = "macos")]
pub use studio_panes_macos::*;
#[cfg(target_os = "macos")]
pub(crate) type PaneTargetToken = objc2::rc::Retained<objc2_foundation::NSObject>;

#[cfg(not(target_os = "macos"))]
mod linux_impl {
    use crate::session::Controller;
    use gpui::Context;
    use pm_engine_service::studio::{Axis, Preview, ViewCamera};
    use pm_scene3d::navigation::Vec3;

    #[derive(Default)]
    pub(crate) struct PaneScenes {
        pub(crate) owner: Option<(u64, String)>,
        pub(crate) ready: Option<(u64, Option<PaneScene>)>,
        pub(crate) pending: bool,
    }
    impl PaneScenes {
        /// Single view never enters the scene worker, including when one is
        /// still winding down after the user closed the extra panes.
        pub(crate) fn wants_scene(&mut self, views: usize) -> bool {
            if views == 1 {
                self.ready = None;
                self.owner = None;
                return false;
            }
            true
        }
    }

    #[derive(Clone)]
    pub(crate) struct PaneScene {
        pub(crate) bounds: [Vec3; 2],
        pub(crate) flat: pm_kernel::Snapshot,
    }

    /// What a pane looks through: the shot, or a flat view along an axis.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Look {
        Shot,
        Axis(Axis),
    }

    /// GPUI-hosted pane state. Presentation is declarative on Linux; input and
    /// camera math remain here so a surface can bind it without a rewrite.
    pub struct Pane {
        pub look: Look,
        pub tier: Preview,
        pub pan: [f64; 2],
        pub zoom: f64,
        pub press: Option<([f64; 2], [f64; 2], bool)>,
        pub applied: Option<(ViewCamera, Preview)>,
        pub document: Option<String>,
    }
    impl Default for Pane {
        fn default() -> Self {
            Self {
                look: Look::Shot,
                tier: Preview::Live,
                pan: [0.; 2],
                zoom: 1.,
                press: None,
                applied: None,
                document: None,
            }
        }
    }

    const EMPTY_BOUNDS: [Vec3; 2] = [[-1.; 3], [1.; 3]];
    fn ortho(axis: Axis, bounds: [Vec3; 2]) -> ViewCamera {
        let center = std::array::from_fn(|a| (bounds[0][a] + bounds[1][a]) / 2.);
        let size = |a: usize| (bounds[1][a] - bounds[0][a]).abs().max(0.1);
        let (across, up) = match axis {
            Axis::Top | Axis::Bottom => (size(2), size(0)),
            Axis::Front | Axis::Back => (size(1), size(0)),
            Axis::Left | Axis::Right => (size(1), size(2)),
        };
        let span = (up.max(across * 9. / 16.) * 1.6).clamp(4., 1e5);
        ViewCamera::Orthographic { axis, center, span }
    }

    impl Controller {
        /// Linux presents studio panes through the GPUI scene. Keep viewer
        /// split state synchronized here; actual embedded engine surfaces are
        /// created by the wgpu shell rather than by embedding native windows.
        pub(crate) fn sync_studio_panes(&mut self, cx: &mut Context<Self>) {
            let Some(p) = self.published.clone() else {
                self.close_studio_panes();
                return;
            };
            let views = p
                .ui_state
                .viewer
                .get("studioViews")
                .and_then(pm_model::Value::as_str)
                .unwrap_or("1");
            let requested = match views {
                "2" => 2,
                "4" => 4,
                _ => 1,
            };
            let wants = self.studio_pane_scenes.wants_scene(requested);
            let count = if wants { requested } else { 1 };
            {
                let host = self.host.borrow();
                if host.viewer_split.get() as usize != count {
                    host.viewer_split.set(count as u8);
                    drop(host);
                    if let Some(shell) = self.shell.as_ref().and_then(|s| s.upgrade()) {
                        shell.update(cx, |_, cx| cx.notify());
                    }
                }
            }
            if !wants {
                self.hide_studio_panes();
                return;
            }
            while self.studio_panes.len() < count.saturating_sub(1) {
                self.studio_panes.push(Pane::default());
            }
            self.studio_panes.truncate(count.saturating_sub(1));
            let document = format!("{}:{:?}", p.snapshot.doc_id, p.snapshot.render_comp());
            for pane in &mut self.studio_panes {
                if pane.document.as_deref() != Some(document.as_str()) {
                    pane.document = Some(document.clone());
                    pane.applied = None;
                }
            }
        }

        pub(crate) fn publish_studio_panes(&self, _p: &pm_kernel::Published) {}
        pub(crate) fn sync_studio_pane_clock(&mut self, _clock: &pm_protocol::clock::ClockSample) {
            for pane in &mut self.studio_panes {
                pane.applied = pane.applied.take().map(|(camera, tier)| (camera, tier));
            }
        }
        pub(crate) fn close_studio_panes(&mut self) {
            self.studio_pane_scenes.ready = None;
            self.studio_pane_scenes.owner = None;
            self.hide_studio_panes();
        }
        fn hide_studio_panes(&mut self) {
            self.studio_panes.clear();
            self.studio_pane_targets.clear();
            if self.host.borrow().viewer_split.get() != 1 {
                self.host.borrow().viewer_split.set(1);
            }
        }
    }

    /// What a flat (Top, Front, ...) view draws: the composition with its 2D
    /// layers off. Groups holding 3D layers stay so those layers do.
    pub(crate) fn flat_view_snapshot(p: &pm_kernel::Published) -> pm_kernel::document::Snapshot {
        use pm_model::{Patch, PathPart};
        let snapshot = p.snapshot.clone();
        let Some(root) = snapshot.root() else {
            return snapshot;
        };
        let comp = snapshot.render_comp();
        let main = comp.is_empty()
            || root
                .get("compId")
                .map(|n| n.to_value())
                .is_none_or(|v| v.as_str().is_none_or(|id| id == comp));
        let path: Vec<PathPart> = if main {
            vec![PathPart::Key("layers".into())]
        } else {
            vec![
                PathPart::Key("comps".into()),
                PathPart::Key(comp.as_str().into()),
                PathPart::Key("layers".into()),
            ]
        };
        let Some(layers) = root.lookup(&path).map(|n| n.to_value()) else {
            return snapshot;
        };
        let Ok(layers) = pm_scene3d::from_model(&layers) else {
            return snapshot;
        };
        let Some(layers) = layers.as_array() else {
            return snapshot;
        };
        let by_id: std::collections::HashMap<_, _> = layers
            .iter()
            .rev()
            .filter_map(|layer| Some((layer["id"].as_str()?, layer)))
            .collect();
        let up = |id: &str| by_id.get(id).and_then(|layer| layer["group"].as_str());
        let is_3d = |l: &serde_json::Value| {
            pm_scene3d::schema::role(l).is_some() || pm_scene3d::extrusion::enabled(l)
        };
        let mut holds_3d: std::collections::HashSet<&str> = Default::default();
        for l in layers.iter().filter(|l| is_3d(l)) {
            let mut at = l["group"].as_str();
            let mut guard = 0;
            while let Some(g) = at {
                if !holds_3d.insert(g) || guard > 64 {
                    break;
                }
                at = up(g);
                guard += 1;
            }
        }
        let hidden = |l: &serde_json::Value| {
            !is_3d(l)
                && l["on"] != false
                && !(l["type"] == "group" && holds_3d.contains(l["id"].as_str().unwrap_or("")))
        };
        let mut patches = vec![];
        for (i, l) in layers.iter().enumerate() {
            if !hidden(l) {
                continue;
            }
            let mut inside_hidden = false;
            let mut at = l["group"].as_str();
            let mut guard = 0;
            while let Some(g) = at {
                if by_id.get(g).is_some_and(|layer| hidden(layer)) || guard > 64 {
                    inside_hidden = true;
                    break;
                }
                at = up(g);
                guard += 1;
            }
            if !inside_hidden {
                let mut at = path.clone();
                at.push(PathPart::Index(i as f64));
                at.push(PathPart::Key("on".into()));
                patches.push(Patch::set(at, pm_model::Value::Bool(false)));
            }
        }
        if patches.is_empty() {
            return snapshot;
        }
        let mut document = (*snapshot.document).clone();
        if document.apply(&patches).is_err() {
            return snapshot;
        }
        pm_kernel::document::Snapshot {
            document: std::sync::Arc::new(document),
            ..snapshot
        }
    }

    #[cfg(test)]
    mod tests {
        use super::PaneScenes;
        #[test]
        fn single_view_skips_scene_work_even_with_a_pending_read() {
            let mut scenes = PaneScenes {
                owner: Some((42, String::new())),
                ready: Some((7, None)),
                pending: true,
            };
            assert!(!scenes.wants_scene(1));
            assert!(scenes.ready.is_none());
            assert!(scenes.owner.is_none());
            assert!(scenes.pending);
        }
    }
}
#[cfg(not(target_os = "macos"))]
pub use linux_impl::*;
pub(crate) type PaneTargetToken = ();
