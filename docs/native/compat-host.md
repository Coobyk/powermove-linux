# Compat WebKit host

`apps/native/crates/compat-host` supplies the `pm-compat-host` library (WKWebView on macOS, WebKitGTK on Linux).
It renders DOM panels for the V8-owned v1–3 realm. Extension logic, synchronous
service objects, recorder canvases and authoritative project state belong to the
V8/kernel/engine lanes. This follows orchestrator decision 5 in
p0-decisions.md, superseding the older WebKit-owned realm.
No spike, shell or vendor source is changed by this crate.

## Linux (WebKitGTK)

`src/linux.rs` hosts the same page, bridge and Store policy on WebKitGTK 4.1
(GTK 3). Each page and panel renderer is a `WebView` in a `gtk::OffscreenWindow`;
`pmcompat://` is served by a URI scheme handler on an ephemeral `WebContext`, and
WebKit's bubblewrap sandbox is on when `bwrap`/`xdg-dbus-proxy` exist
(`PM_WEBKIT_SANDBOX=0|1` overrides). Store pages must report an opaque origin.
Frames are `WebView::snapshot`s (straight-alpha BGRA, `LinuxPanelImage`);
`LinuxDomHost::layers()` gives the shell each frame with its clips and ground,
and the shell paints them in GPUI and forwards pointer/keys as `PageInput`
(`linux_input.rs` synthesizes the GDK events). Captures (`capture_png`,
`capture_rect_png`, `capture_panel_png`, `inspect_capture`, `read_contribution`)
read the live WebKit pixels and DOM. The app calls `pm_compat_host::pump()`
every few milliseconds to run GLib/WebKit work. `tests/linux_webkit.rs` proves
pixels, captures, clicks, typing and Store origin under Xvfb
(`PM_COMPAT_PAGE_JS=<built page.js> xvfb-run -a cargo test -p pm-compat-host --test linux_webkit`).

### Linux runtime interface

| Concern | Contract |
|---|---|
| Runtime libraries | `libwebkit2gtk-4.1-0` (≥ 2.40), GTK 3; a display (X11, Xwayland or Wayland). |
| Sandbox | WebKit's bubblewrap sandbox when `bwrap --unshare-all` works and `xdg-dbus-proxy` is on `PATH`; probed once per process. `PM_WEBKIT_SANDBOX=1` forces it, `=0` turns it off (e.g. containers without user namespaces). |
| Scale | Page points × backing scale = device pixels. GDK's window scale (`GDK_SCALE`) is divided out of the zoom, so a page renders once at the backing scale. After `set_backing_scale` the app calls `present` again. |
| Channel | `pmcompat://host/<token>/{call,events,canvas,font}?q=…`, GET only. A request is served only for the `WebView` (or one of its sheets) that owns the token; anything else fails with no response body. |
| Page settings | No local storage, Web SQL, page cache, DNS prefetch, encrypted media, file-URL access, data-URL top navigation, WebAudio or media capture; media needs a gesture. Dialogs answer at once, permissions are refused, no context menu; Store pages and their sheets get no file chooser. |
| Captures | A capture waits (≤ 60 frames) for a snapshot at the page's current size, so one taken across a resize or scale change has the new size. A page whose process ended refuses captures. |
| Input | A key release goes to the page that took its press, or stays with the app. Holds on a page that went (crashed, retired) end on the next input; `release_input` ends every press, hover and keyboard hold. |
| Web process end | Crash, memory limit, `terminate` or a process unresponsive for 10 s (ended by the host): `HostEvent::ProcessTerminated` once, the frame and pending poll are dropped and `process_ended()` is true. The app makes a new host (≤ 3 per minute); a panel renderer whose process ended is made again from the document on the next service. |

Run the test with `PM_WEBKIT_SANDBOX=0` and `GDK_SCALE=2` as well; its
`probe_*` methods are test hooks, not app interface.

## Placement decision and rule

**Default: one shared rendering page per trusted window**, with a logical root
per panel. Create it on demand. Store extensions each get a separate host and a
separate `WKWebsiteDataStore`; they never join a trusted page or another Store
extension's page. `StoreDataStores` is an app-owned, main-thread registry. Its
nonpersistent data stores survive host replacement while the registry lives;
durable extension storage remains kernel-owned.

**Rule:** share a page only where its panels form one below-band composition and
accessibility group. Clip the shared page to the union of visible panel clips
or the shell's regions. If the shell needs a GPUI/native accessibility anchor
between two DOM groups, instantiate separate hosts for those groups, still
connected to the same V8 realm. Do not flatten the required reading order to
save memory. S5c's roughly 47 MB WebContent measurement favors sharing; it does
not certify the provisional 120 MB compat-page/40 MB Store-view or whole-family
budgets. Measure the actual host count and corpus before freezing those budgets.

The implemented slot geometry is window-content points, top-left origin,
translation and rectangular clips. `present` takes the full window viewport at
origin (0, 0); nonzero viewport offsets are rejected. Nonrectangular/affine slots need a compositor
adapter; the API does not accept or silently approximate those transforms.
Panel bodies stay solid; the host adds no glass to work surfaces.

## Library and shell contract

Every host is one dedicated WebKit document running the production
`PMRemoteDOM.PageApplier` bundle plus `REMOTE_DOM_SHELL`. `new_remote_dom`
builds a trusted or legacy-Store page; `new_store_remote_dom` derives trust and
the profile-scoped data store from an admitted `StoreSession`. A document owns
one native panel, which contains its realm's contribution roots.

`DomPanelHost` exposes `generation`, `create`, `attach`, `detach`, `destroy`,
`apply` and `focus`. Detaching hides the document; destroying drops its applier
and node registry. Mutation sends are bounded admissions, not paint
acknowledgements. Unknown panels, invalid geometry and stale generations are
rejected.

The shell integration points are:

1. Construct `MacDomHost` on AppKit's main thread. A missing WindowServer session
   returns `compat_gui_session_unavailable`; the V8/CLI lane remains independent.
   `install_below(container, gpui_view)` installs its native wrapper below GPUI.
2. Stage the `PanelSlot` and any `set_regions` while publishing the shell layout.
   Call `present` from the vendor P-LAYER present callback, inside the same
   CATransaction as GPUI. It applies the wrapper frame, WKWebView frame, union
   layer mask and the identical native hit mask. It never calls or waits for
   page JavaScript. `composition_dirty` reports geometry the next present owes.
3. Publish `accessibility_view()` once per document in the shell's reading order.
   It retains the real native root and WebKit remote subtree.
4. Host callbacks must enqueue work, never re-enter a borrowed host.

## Channels and Store policy

Page→app messages use synchronous XHR through `WKURLSchemeHandler`, the channel
selected by S5's 0.10–0.12 ms p95 evidence. Each host gets a fresh 256-bit
OS-random capability. Only the exact scheme/authority/path is accepted;
capabilities are never printed or included in Debug output. Messages are limited
to 1 MiB. The outbound queue is capped at 256 entries/8 MiB with explicit
`Backpressure`, never eviction.

`call?q=<encoded JSON>` carries `{generation,panel,kind,payload}` with kinds
`ready` (`{origin}`), `remote_dom` feedback, `canvas_applied`, `fonts_loaded`
and `failure`; replies are `{ok,value}` or `{ok:false,error}`.
`events?q=<last applied seq>` is the one held asynchronous poll. Responses carry
`{generation, seq, events}` with `create`, `slot` (null means detached),
`destroy`, `batch`, `canvas`, `fonts` and `focus`. The next poll acknowledges
only after the page applied the previous batch; unacknowledged data is replayed.
`canvas?q=<id>` and `font?q=<key>` serve native bitmap and face bytes. There is
no hot-path `evaluateJavaScript`, HTTP listener or WebSocket server.

`SyncHandler` runs on the main thread: `event` records host events and
`remote_dom` is a bounded nonblocking mailbox send to the routing worker.

Store rendering documents are loaded with an opaque origin, checked at startup.
They cannot access origin storage. CSP permits only the nonce-bearing bundled
applier to execute. Network permission is derived from the host-owned manifest:
rendered images/styles/fonts/media may use HTTPS only when `network` is granted;
ungranted Store views remain local data/blob only. JS fetch/WebSocket live in
V8 and use permission-enforced kernel calls; page connect-src allows only the
host scheme and local data/blob. Every external/file/data document navigation,
iframe, download, file upload, browser media/motion permission and JavaScript
alert/confirm is blocked. A revision or grant change must retire the rendering
host and re-admit its session, so passive-resource CSP never outlives the grant
snapshot.

Trusted pages present `ui.modal` roots as sheets: the page opens
`about:blank#pm-modal=<frame>` and the host makes a native sheet around that
child web view, at most eight per document, closed on drop. Store pages open no
child windows. Unexpected WebContent termination is reported as
`ProcessTerminated`; crash policy is the app's.

## Headless effect definitions

MCP hosts and captures of projects without an editor window start the same
`ExtensionHost` used by windows. It scans only the native profile's extension
roots, applies the saved enable state, activates trusted code in V8 and admits
Store extensions through their isolated helpers. It needs no WebKit page.
Worker jobs wait for activation and pin the resulting definition snapshot for
the entire capture or export; an open window's snapshot takes precedence.
A timed-out startup fails the job rather than pinning partially initialized
registrations.

## Background work

`begin_background_job(park)`/`end_background_job` are nestable. They save and
restore `inactiveSchedulingPolicy`, selecting `None` only for the job. When an
editor is unavailable, `park=true` moves the wrapper into an AppKit-visible 1×1
offscreen host with `canHide=false`; ending the final job restores its parent,
sibling order and frame, and closes that host. A later nested job may request
parking. Drop releases any remaining protection. No global settings, permanent
activity assertion or silent-media trick is installed.

## Routing worker

Own `RemoteDomPanel` on the routing worker. Its `enqueue` validates a production
batch through `pm-remote-dom::Router` before admitting an `AdmittedDomBatch` to a
bounded UI queue. AppKit calls `present` on the admitted value and retains it at
the queue front on `Backpressure`. The routing worker calls `receive` to
validate page feedback and admit it to the realm-owner queue. Queue admission is
not a paint acknowledgement. A stopped generation requires a new router and
document.

## Validation

From the repository root:

```sh
apps/native/crates/compat-host/scripts/check.sh test
```

It runs the unit tests, builds the page bundle and runs `examples/offscreen-probe`
against it: opaque origin and storage denial, distinct Store data stores and
content processes, CSP script rejection, navigation and popup denial,
detach/reattach/destroy, and nested background parking. It needs a logged-in
WindowServer session (a locked one works) and claims nothing on screen.
`examples/remote-dom-smoke` renders and inspects a production batch in a window;
`compat-runner`'s `webkit_join` test runs a realm's panels, events, canvases,
modal sheets and a Store page through real WebKit.
