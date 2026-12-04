# Powermove accesskit_unix 0.22.1

Upstream: https://github.com/AccessKit/accesskit, crate release 0.22.1 as
published on crates.io (the version GPUI-CE resolves). License: MIT OR
Apache-2.0; source files carry the upstream copyright and license notice.

## Patch: seed AT-SPI's initial state

`src/context.rs` only. Upstream waits for `org.a11y.Status.IsEnabled` to
change before connecting to the AT-SPI bus. When assistive technology is
already enabled before the application starts—the normal case when a screen
reader or AT-SPI client is running at login—there is no later change, so the
application never registers its accessibility tree.

The patch reads the property once when the event loop starts and connects to
the bus immediately when it is already enabled, while still listening for
later changes.

`src/atspi/bus.rs` also wraps cache signal bodies in the one-element tuple
the AT-SPI Cache interface expects; without it, at-spi2 clients log unknown
`AddAccessible`/`RemoveAccessible` signatures and do not apply live cache
updates. This part is taken from newer upstream accesskit_unix releases.

Drop this folder when GPUI-CE uses an accesskit_unix release with equivalent
initial-state handling.
