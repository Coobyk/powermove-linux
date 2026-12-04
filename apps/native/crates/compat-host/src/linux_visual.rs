//! Visual replies on Linux: a GTK window around a WebKitGTK view showing the
//! reply's self-contained document, as `visual.rs` does with a WKWebView.
//! Navigation, new windows, downloads and permission requests are refused.
use gtk::{glib, prelude::*};
use std::cell::RefCell;
use webkit2gtk::{
    PermissionRequestExt, PolicyDecisionExt, PolicyDecisionType, Settings, SettingsExt, WebContext,
    WebView, WebViewExt,
};

/// The reply's window (a token when no display is available).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct VisualWindow {
    reply: String,
}

thread_local! {
    static OPEN: RefCell<Vec<(String, gtk::Window)>> = const { RefCell::new(Vec::new()) };
}

/// Shows the viewer for reply `reply`; one already showing is raised instead
/// of opening twice. Main thread only.
pub fn show<P>(
    _parent: Option<&P>,
    reply: &str,
    title: &str,
    document: &str,
    height: f64,
) -> VisualWindow {
    let token = VisualWindow {
        reply: reply.into(),
    };
    if !crate::linux::gtk_available() {
        return token;
    }
    let shown = OPEN.with_borrow_mut(|open| {
        open.retain(|(_, window)| window.is_visible());
        open.iter()
            .find(|(id, _)| id == reply)
            .map(|(_, window)| window.clone())
    });
    if let Some(window) = shown {
        window.present();
        return token;
    }
    let settings = Settings::new();
    settings.set_javascript_can_open_windows_automatically(false);
    settings.set_enable_developer_extras(false);
    let web = WebView::builder()
        .web_context(&WebContext::new_ephemeral())
        .settings(&settings)
        .build();
    web.connect_decide_policy(|_, decision, kind| {
        let initial = kind == PolicyDecisionType::NavigationAction
            && decision
                .downcast_ref::<webkit2gtk::NavigationPolicyDecision>()
                .and_then(|d| {
                    use webkit2gtk::{NavigationPolicyDecisionExt, URIRequestExt};
                    d.navigation_action()?.request()?.uri()
                })
                .is_some_and(|uri| uri == "about:blank");
        if initial || kind == PolicyDecisionType::Response {
            decision.use_();
        } else {
            decision.ignore();
        }
        true
    });
    web.connect_permission_request(|_, request| {
        request.deny();
        true
    });
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title(title);
    window.set_default_size(720, height.clamp(160., 900.) as i32);
    window.set_position(gtk::WindowPosition::Center);
    window.add(&web);
    web.load_html(document, None);
    window.show_all();
    window.connect_delete_event(|window, _| {
        window.hide();
        glib::Propagation::Stop
    });
    OPEN.with_borrow_mut(|open| open.push((reply.into(), window)));
    token
}
