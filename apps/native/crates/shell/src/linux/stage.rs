//! Linux stage shim: the first-run native stage is macOS-only; snapshot state remains shared.
pub fn snapshot_build(revision: u64) -> crate::native_control::BuildSnapshot {
    crate::native_control::BuildSnapshot {
        revision: Some(revision),
        ready: Some(0.),
        filter: None,
    }
}
