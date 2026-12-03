//! What's New release-sheet facade. macOS presents the AppKit sheet; Linux
//! retains the release-content model and parsing while portable GPUI sheet
//! presentation is supplied by the shell.
#[cfg(target_os = "macos")]
mod whats_new_sheet_macos;
#[cfg(target_os = "macos")]
pub use whats_new_sheet_macos::*;

#[cfg(not(target_os = "macos"))]
mod linux_impl {
    use pm_services::surface_backing::maintenance::Release;

    const V2_HERO_JPEG: &[u8] = include_bytes!("../assets/whats-new-hero.jpg");

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Highlight {
        pub symbol: String,
        pub title: String,
        pub subtitle: String,
    }

    #[derive(Clone, Debug)]
    pub struct WhatsNewContent {
        pub version_badge: String,
        pub title: String,
        pub summary: String,
        pub cover_image: Option<Vec<u8>>,
        pub highlights: Vec<Highlight>,
        pub releases_url: String,
    }

    impl WhatsNewContent {
        pub fn v2_default(version: &str, releases_url: &str) -> Self {
            Self {
                version_badge: format_version_badge(version, true),
                title: "Powermove, rewritten in Rust".into(),
                summary: "Rebuilt natively on Rust, Metal, and GPUI — without Electron.".into(),
                cover_image: Some(V2_HERO_JPEG.to_vec()),
                highlights: vec![
                    Highlight {
                        symbol: "gauge.with.needle".into(),
                        title: "Significantly better performance".into(),
                        subtitle: "Native Rust & Metal playback and lower memory use".into(),
                    },
                    Highlight {
                        symbol: "sparkles".into(),
                        title: "Introducing Powermove Aerolite".into(),
                        subtitle: "Built-in agent with inference included".into(),
                    },
                    Highlight {
                        symbol: "macwindow".into(),
                        title: "Refined user interface".into(),
                        subtitle: "Native controls, typography, and motion".into(),
                    },
                ],
                releases_url: releases_url.into(),
            }
        }

        pub fn from_releases(releases: &[Release], current: &str, releases_url: &str) -> Self {
            let Some(latest) = releases.first() else {
                return Self::v2_default(current, releases_url);
            };
            let meta = &latest.metadata;
            let body = meta["body"].as_str().unwrap_or("");
            let cover_image = meta["cover_image"]
                .as_str()
                .and_then(|path| std::fs::read(path).ok())
                .or_else(|| {
                    let tag = latest.version.trim_start_matches('v');
                    (tag == "2.0" || tag == "2.0.0").then(|| V2_HERO_JPEG.to_vec())
                });
            let version = if latest.version.is_empty() {
                current
            } else {
                &latest.version
            };
            let (parsed_summary, parsed_highlights) = parse_release_body(body);
            let highlights = meta["highlights"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| {
                            let title = item["title"].as_str()?.trim().to_owned();
                            (!title.is_empty()).then(|| {
                                let subtitle = item["subtitle"].as_str().unwrap_or("").to_owned();
                                Highlight {
                                    symbol: item["symbol"]
                                        .as_str()
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_owned)
                                        .unwrap_or_else(|| infer_symbol(&title, &subtitle)),
                                    title,
                                    subtitle,
                                }
                            })
                        })
                        .take(5)
                        .collect::<Vec<_>>()
                })
                .filter(|items| !items.is_empty())
                .unwrap_or(parsed_highlights);
            Self {
                version_badge: format_version_badge(version, cover_image.is_some()),
                title: meta["name"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| "What’s New in Powermove".into()),
                summary: meta["summary"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or(parsed_summary)
                    .unwrap_or_else(|| "Fixes and performance improvements".into()),
                cover_image,
                highlights,
                releases_url: releases_url.into(),
            }
        }
    }

    fn format_version_badge(version: &str, long: bool) -> String {
        let trimmed = version.trim().trim_start_matches('v');
        let display = if trimmed.is_empty() {
            "2.0"
        } else if let Some(short) = trimmed.strip_suffix(".0") {
            if short.contains('.') { short } else { trimmed }
        } else {
            trimmed
        };
        if long {
            format!("Version {display}")
        } else {
            format!("v{display}")
        }
    }

    pub(crate) fn parse_release_body(body: &str) -> (Option<String>, Vec<Highlight>) {
        let mut summary = None;
        let mut highlights = Vec::new();
        for raw in body.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with("![") {
                continue;
            }
            let bullet = line
                .strip_prefix("- ")
                .or_else(|| line.strip_prefix("* "))
                .or_else(|| line.strip_prefix("• "));
            if let Some(item) = bullet {
                if highlights.len() < 5 {
                    let (title, subtitle) = split_highlight(item.trim());
                    if !title.is_empty() {
                        let symbol = infer_symbol(&title, &subtitle);
                        highlights.push(Highlight {
                            symbol,
                            title,
                            subtitle,
                        });
                    }
                }
            } else if summary.is_none() && highlights.is_empty() {
                summary = Some(strip_markdown_inline(line));
            }
        }
        (summary, highlights)
    }

    fn split_highlight(item: &str) -> (String, String) {
        if let Some(rest) = item.strip_prefix("**")
            && let Some((bold, tail)) = rest.split_once("**")
        {
            let subtitle = tail.trim().trim_start_matches([':', '—', '–', '-']).trim();
            return (bold.trim().to_owned(), strip_markdown_inline(subtitle));
        }
        for sep in [" — ", " – ", ": ", " - "] {
            if let Some((left, right)) = item.split_once(sep) {
                return (
                    strip_markdown_inline(left.trim()),
                    strip_markdown_inline(right.trim()),
                );
            }
        }
        (strip_markdown_inline(item), String::new())
    }

    fn strip_markdown_inline(s: &str) -> String {
        s.replace("**", "").replace('`', "").trim().to_owned()
    }

    fn infer_symbol(title: &str, subtitle: &str) -> String {
        let hay = format!("{title} {subtitle}").to_ascii_lowercase();
        if hay.contains("aerolite") || hay.contains("agent") || hay.contains("ai ") {
            "sparkles"
        } else if hay.contains("performance") || hay.contains("playback") || hay.contains("memory")
        {
            "gauge.with.needle"
        } else if hay.contains("export") || hay.contains("render") {
            "arrow.up.circle"
        } else if hay.contains("shader") || hay.contains("faster") || hay.contains("speed") {
            "bolt"
        } else if hay.contains("3d") || hay.contains("mesh") || hay.contains("camera") {
            "cube"
        } else if hay.contains("interface")
            || hay.contains("macos")
            || hay.contains("window")
            || hay.contains("sidebar")
            || hay.contains("ui")
        {
            "macwindow"
        } else if hay.contains("audio") || hay.contains("speech") || hay.contains("caption") {
            "waveform"
        } else {
            "checkmark.circle"
        }
        .to_owned()
    }

    /// Linux sheets are GPUI-owned. The update flow keeps content construction
    /// platform-neutral; presentation is a no-op until the portable sheet host
    /// opens it, rather than depending on AppKit sheet parenting.
    pub fn present<W>(_owner: &W, content: WhatsNewContent, _tokens: &pm_design::Tokens) {
        let _ = content;
    }
}
#[cfg(not(target_os = "macos"))]
pub use linux_impl::*;
