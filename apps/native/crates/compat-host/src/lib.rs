//! Rendering hosts for V8-owned DOM panels (WKWebView on macOS, WebKitGTK on
//! Linux). No extension logic runs here.
//! See docs/native/compat-host.md for the shell and remote-DOM integration contract.
mod canvas;
mod capture;
pub use capture::CaptureTicket;
mod contract;
pub use canvas::CanvasFrame;
mod remote_dom;
mod transport;
pub use contract::*;
pub use remote_dom::*;
pub use transport::*;
mod input;
pub use input::*;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod linux_input;
#[cfg(target_os = "linux")]
pub mod linux_visual;
#[cfg(target_os = "linux")]
pub use linux::{
    LinuxDomHost, LinuxPanelImage, MacDomHost, PageLayer, PanelSnapshotCache, SheetCall,
    SheetGate, StoreDataStores, pump, set_sheet_gate,
};
#[cfg(target_os = "linux")]
pub use linux_visual as visual;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::{
    MacDomHost, PanelSnapshotCache, SheetCall, SheetGate, StoreDataStores, set_sheet_gate,
};
#[cfg(target_os = "macos")]
mod panel_cache;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod panel_document;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod panel_renderers;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use panel_renderers::WARM_PANEL_LIMIT;
#[cfg(target_os = "macos")]
mod panel_slot;
#[cfg(target_os = "macos")]
pub mod visual;

pub mod native_style;

/// `read_contribution`'s script: the panel's text (even off screen) and controls
/// (role, label, value, state, panel-relative bounds), capped.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) const READ_CONTRIBUTION: &str = r#"(()=>{const root=document.querySelector('[data-pm-contribution='+JSON.stringify($ID)+']');if(!root)throw Error('no such panel');const box=root.getBoundingClientRect();const text=(root.textContent||'').replace(/\s+/g,' ').trim().slice(0,20000);const controls=[];for(const el of root.querySelectorAll('button,a[href],input,select,textarea,[role=button],[role=checkbox],[role=switch],[role=slider],[role=tab],[role=menuitem],[contenteditable=""],[contenteditable=true]')){if(controls.length>=200)break;const type=(el.getAttribute('type')||'').toLowerCase();if(type==='password'||type==='file'||type==='hidden')continue;const r=el.getBoundingClientRect();if(r.width===0&&r.height===0)continue;const tag=el.tagName;const role=el.getAttribute('role')||(tag==='A'?'link':tag==='SELECT'?'combobox':tag==='TEXTAREA'?'textbox':tag==='INPUT'?(type==='checkbox'?'checkbox':type==='radio'?'radio':type==='range'?'slider':'textbox'):el.isContentEditable?'textbox':'button');const label=(el.getAttribute('aria-label')||(el.labels&&el.labels[0]&&el.labels[0].textContent)||(tag==='INPUT'||tag==='SELECT'||tag==='TEXTAREA'?'':el.textContent)||el.getAttribute('placeholder')||el.getAttribute('title')||el.getAttribute('name')||'').trim().slice(0,200);const c={role,label};if((tag==='INPUT'||tag==='TEXTAREA'||tag==='SELECT')&&type!=='checkbox'&&type!=='radio')c.value=String(el.value).slice(0,500);if(type==='checkbox'||type==='radio')c.checked=!!el.checked;if(el.disabled||el.getAttribute('aria-disabled')==='true')c.disabled=true;if(tag==='SELECT')c.options=Array.from(el.options).slice(0,100).map(o=>o.text);c.bounds={x:Math.round(r.left-box.left),y:Math.round(r.top-box.top),width:Math.round(r.width),height:Math.round(r.height)};controls.push(c);}return JSON.stringify({text,controls});})()"#;
