# Powermove accesskit_atspi_common 0.19.1

Upstream: https://github.com/AccessKit/accesskit (`platforms/atspi-common`),
release 0.19.1 as published on crates.io (the version `accesskit_unix` 0.22.1
uses). License: MIT OR Apache-2.0, as declared in Cargo.toml. Only `src/`,
Cargo.toml and README.md are kept.

## Patch: text offsets past the end clamp

`src/util.rs` `text_range_from_offsets` only. Upstream fails `GetText(start,
end)` with "Index is too big" when an offset is past the last character. ATK
clamps, and Orca relies on it: when a field gains focus it reads the character
at the caret with `GetText(caret, caret + 1)`, so with the caret at the end of
the text (or in an empty field) Orca's speech generation failed and it said
nothing for the field. Offsets past the end now clamp to the end; negative
offsets other than `-1` (to the end) still fail.

## Patch: disabled controls are not enabled

`src/node.rs` `NodeWrapper::state` only. Upstream reports `Enabled` and
`Sensitive` for every node whose role has no read-only state, so a disabled
button (a sheet's Create before its fields are valid) was announced as
available. A disabled node without a read-only state now reports neither, as
GTK does; read-only-capable roles keep upstream's `ReadOnly` mapping.
