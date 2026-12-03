# screenshots 0.8.10, patched

This is the published `screenshots` 0.8.10 from crates.io (sha256 `038df8746dbf7d8b70715d638470db956794e0f3d08608e4197f4053c2da1620`), unchanged except for one edit.

`src/linux/wayland_screenshot.rs` calls `proxy.method_call(...)?` twice and ignores the reply, so nothing pins the call's return type `R`. Rust used to infer `()` there. Since Rust 1.100 it infers `!`, which does not implement `dbus::arg::ReadAll`, and the crate fails to build on Linux (rust-lang/rust#148922). Both calls now say `method_call::<(), _, _, _>`, the type older compilers chose, so the behaviour is unchanged.

The crate has no newer release (its successor is `xcap`). Drop this copy and the `[patch.crates-io]` entry in the root `Cargo.toml` when Capture moves off `screenshots`.
