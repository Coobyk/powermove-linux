//! Update facade. macOS uses Sparkle; Linux keeps update settings, fixture
//! release notes and What's New behaviour portable while self-update is
//! reported unavailable (Linux packages update through their package/channel
//! owner rather than replacing a running App bundle).
#[cfg(target_os = "macos")]
mod updates_macos;
#[cfg(target_os = "macos")]
pub use updates_macos::*;

#[cfg(not(target_os = "macos"))]
mod linux_impl {
    use gpui::*;
    use pm_kernel::state::StateSnapshot;
    use pm_services::{
        Result as ServiceResult, ServiceErrorCode,
        storage::ServiceStorage,
        surface_backing::maintenance::{Release, ReleaseClaim, ReleaseHost, WhatsNew},
    };
    use serde::Deserialize;
    use std::path::{Path, PathBuf};

    const SEEN: &str = "app.whats-new.seen";
    pub(crate) const AUTO_DOWNLOAD: &str = "autoDownloadUpdates";
    pub(crate) const READY_MESSAGE: &str = "Update installed.";
    pub(crate) const RELAUNCH_NOW: &str = "Relaunch Now";
    const FIXTURE: &str = "update-feed.json";
    pub const RELEASES_PAGE: &str = "https://github.com/iterative-computer/powermove/releases";
    pub const PRODUCTION_ID: &str = "com.zellzoi.powermove";

    /// What the development fixture holds: the release history for What's New.
    #[derive(Clone, Default, Deserialize)]
    pub struct Feed {
        #[serde(default)]
        pub releases: Vec<serde_json::Value>,
    }
    impl Feed {
        fn releases(&self) -> Vec<Release> {
            self.releases
                .iter()
                .filter_map(|r| {
                    Some(Release {
                        version: r["tag_name"].as_str()?.to_owned(),
                        draft: r["draft"].as_bool().unwrap_or(false),
                        prerelease: r["prerelease"].as_bool().unwrap_or(false),
                        metadata: r.clone(),
                    })
                })
                .collect()
        }
    }

    fn fixture(profile: &Path) -> Option<PathBuf> {
        let path = profile.join(FIXTURE);
        (cfg!(debug_assertions) && path.is_file()).then_some(path)
    }
    pub fn current_version() -> String {
        env!("CARGO_PKG_VERSION").into()
    }
    fn read_feed(path: &Path) -> std::result::Result<Feed, ServiceErrorCode> {
        let bytes = std::fs::read(path).map_err(|_| ServiceErrorCode::Unavailable)?;
        serde_json::from_slice(&bytes).map_err(|_| ServiceErrorCode::InvalidData)
    }
    fn storage(profile: &Path) -> ServiceResult<ServiceStorage> {
        ServiceStorage::open(profile.join("updates"))
    }

    #[derive(Default)]
    struct State {
        whats_new: WhatsNew,
    }
    impl Global for State {}
    struct Profile(PathBuf);
    impl Global for Profile {}

    pub(crate) fn feed_allowed(feed: &str, has_key: bool, bundle: &str, shipping: bool) -> bool {
        let Ok(url) = url::Url::parse(feed) else {
            return false;
        };
        let shipping_id = bundle == PRODUCTION_ID || bundle == pm_first_launch::BETA_BUNDLE_ID;
        let loopback = match url.host() {
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            _ => false,
        };
        if !has_key || url.username() != "" || url.password().is_some() {
            return false;
        }
        if loopback {
            return matches!(url.scheme(), "http" | "https") && !shipping_id;
        }
        url.scheme() == "https" && shipping && shipping_id
    }

    pub(crate) fn available(_cx: &App) -> bool {
        false
    }
    pub(crate) fn auto_download(state: &StateSnapshot) -> bool {
        state.settings.get(AUTO_DOWNLOAD) != Some(&pm_model::Value::Bool(false))
    }
    pub(crate) fn follow(_state: &StateSnapshot, _cx: &mut App) {}
    pub(crate) fn toast_wanted(ready: Option<&str>, dismissed: Option<&str>, busy: bool) -> bool {
        ready.is_some_and(|version| dismissed != Some(version)) && !busy
    }

    pub fn check_now<W>(_profile: PathBuf, _window: W, _cx: &mut App) {
        if crate::platform::command_available("zenity") {
            let _ = std::process::Command::new("zenity")
                .arg("--info")
                .arg("--title=Updates aren’t available in this build")
                .arg("--text=This Linux build does not update itself.")
                .spawn();
        }
    }

    fn persist(key: &'static str, value: serde_json::Value, cx: &mut App) {
        let Some(profile) = cx.try_global::<Profile>().map(|p| p.0.clone()) else {
            return;
        };
        cx.background_executor()
            .spawn(async move {
                if let Ok(mut s) = storage(&profile) {
                    let _ = s.set(key, value);
                }
            })
            .detach();
    }

    /// Show What's New once after launch when a local release fixture supplies
    /// notes. Linux does not contact an update feed.
    pub fn after_launch<W>(profile: PathBuf, window: W, cx: &mut App) {
        drop(window);
        if cx.has_global::<Profile>() {
            return;
        }
        cx.set_global(Profile(profile.clone()));
        let current = current_version();
        let work = cx.background_executor().spawn({
            let profile = profile.clone();
            async move {
                let store = storage(&profile).ok();
                let seen = store
                    .as_ref()
                    .and_then(|s| s.setting(SEEN).ok().flatten())
                    .and_then(|v| v.as_str().map(str::to_owned));
                let releases = fixture(&profile)
                    .as_deref()
                    .and_then(|p| read_feed(p).ok())
                    .map(|f| f.releases())
                    .unwrap_or_default();
                (seen, releases)
            }
        });
        cx.spawn(async move |cx| {
            let (seen, releases) = work.await;
            cx.update(|cx| {
                if releases.is_empty() {
                    return;
                }
                let key = "main";
                let mut host = Prefetched {
                    seen,
                    releases: Some(releases),
                    marked: None,
                };
                let claim = cx
                    .default_global::<State>()
                    .whats_new
                    .pending(&mut host, key, &current)
                    .ok()
                    .flatten();
                if let Some(version) = host.marked.take() {
                    persist(SEEN, serde_json::json!(version), cx);
                }
                if let Some(claim) = claim {
                    whats_new(claim, cx);
                }
            });
        })
        .detach();
    }

    pub fn show_whats_new<W>(profile: PathBuf, window: W, cx: &mut App) {
        drop(window);
        let source = fixture(&profile);
        let current = current_version();
        let work = cx.background_executor().spawn(async move {
            source
                .as_deref()
                .and_then(|p| read_feed(p).ok())
                .map(|f| f.releases())
                .unwrap_or_default()
        });
        cx.spawn(async move |cx| {
            let releases = work.await;
            cx.update(|_| {
                let t = pm_shell::tokens();
                let content = if releases.is_empty() {
                    crate::whats_new_sheet::WhatsNewContent::v2_default(&current, RELEASES_PAGE)
                } else {
                    crate::whats_new_sheet::WhatsNewContent::from_releases(
                        &releases,
                        &current,
                        RELEASES_PAGE,
                    )
                };
                let _ = &content;
                crate::whats_new_sheet::present(&(), content, &t);
            });
        })
        .detach();
    }

    fn whats_new(claim: ReleaseClaim, cx: &mut App) {
        let t = pm_shell::tokens();
        let content = crate::whats_new_sheet::WhatsNewContent::from_releases(
            &claim.releases,
            &claim.current,
            RELEASES_PAGE,
        );
        crate::whats_new_sheet::present(&(), content, &t);
        let mut host = Prefetched::default();
        if cx
            .global_mut::<State>()
            .whats_new
            .shown(&mut host, &claim)
            .is_ok()
            && let Some(version) = host.marked
        {
            persist(SEEN, serde_json::json!(version), cx);
        }
    }

    #[derive(Default)]
    struct Prefetched {
        seen: Option<String>,
        releases: Option<Vec<Release>>,
        marked: Option<String>,
    }
    impl ReleaseHost for Prefetched {
        fn seen_version(&mut self) -> ServiceResult<Option<String>> {
            Ok(self.seen.clone())
        }
        fn releases(&mut self) -> ServiceResult<Vec<Release>> {
            self.releases.clone().ok_or_else(|| {
                pm_services::ServiceError::message(ServiceErrorCode::Offline, "no release notes")
            })
        }
        fn mark_seen(&mut self, version: &str) -> ServiceResult<()> {
            self.marked = Some(version.to_owned());
            Ok(())
        }
    }
}
#[cfg(not(target_os = "macos"))]
pub use linux_impl::*;
