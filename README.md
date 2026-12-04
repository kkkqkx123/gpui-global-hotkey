# global-hotkey

System-wide **global hotkeys** for applications, split into a framework-free
core and thin host adapters: keyboard shortcuts that fire even when your app
is in the background or has no focused window.

- `global-hotkey-core`: no UI framework dependency. It owns the hotkey model
  (`HotKey` parsing, formatting and conversion) and the OS-level registration
  through the cross-platform `global-hotkey` crate (Windows / macOS /
  Linux(X11) support plus a no-op fallback).
- `global-hotkey-host-gpui`: the GPUI adapter. OS key events are bridged back
  to the GPUI main thread and dispatched either as a GPUI [`Action`] or
  through a plain callback, so background shortcuts behave like the
  application menu and keybinding paths already in GPUI.
- When the platform cannot provide hotkeys, `is_available()` is `false` and
  every registration call returns an error instead of hanging, so your app
  still starts.

## How it works

```
  GPUI main thread                         OS callback thread (non-GPUI)
  ─────────────────                         ──────────────────────────
  GlobalHotkey::new(cx)
    • backend (global-hotkey-core)
    • flume channel + bridge task            Windows  WM_HOTKEY
    • registry id → Registration            macOS    Carbon event
  register / on_hotkey / unregister          Linux    x11rb XGrabKey
  dispatch via cx.spawn + AsyncApp::update
    → App::dispatch_action / callback
```

The native platform threads only ever `send` events; all GPUI state access
(`dispatch_action`, callbacks) happens on the main thread via a `flume`
bridge, exactly like `tray-host-gpui`.

## Usage

```toml
[dependencies]
gpui-kit = "0.8"
global-hotkey-host-gpui = { version = "0.1", default-features = false, features = ["gpui-kit"] }
```

```rust,ignore
use global_hotkey_host_gpui::{GlobalHotkey, HotKey};
use gpui_kit::*;

actions!(demo, [ShowWindow, Quit]);

fn main() {
    gpui_kit::application().run(|cx| {
        gpui_kit::init(cx);
        let hk = GlobalHotkey::new(cx).expect("global hotkey");

        // Action form: reaches `App::on_action` even when unfocused.
        let _r1 = hk.on_hotkey(HotKey::from_str("ctrl+alt+g").unwrap(), ShowWindow);

        // Callback form, aware of Pressed / Released.
        let _r2 = hk.on_hotkey_with(HotKey::from_str("ctrl+alt+q").unwrap(), |cx, ev| {
            if ev.state == global_hotkey_host_gpui::HotkeyState::Pressed { cx.quit(); }
        });
    });
}
```

`HotKey` parses accelerators (`"ctrl+shift+space"`, `"cmdorctrl+g"`),
converts from a GPUI `Keystroke` (via `hotkey_from_keystroke`), and renders
via `Display`. The `hotkey!` macro builds one from flags:
`hotkey!(control | alt => "g")`.

Framework-free programs use `global-hotkey-core` directly: build the backend
with [`GlobalHotkeyBackend::new`](https://docs.rs/global-hotkey-core), register
`HotKey`s, and read OS events out of their own pump.

## Framework integration

All three hosts share one process-wide service per process (backend plus
registry plus bridge channel) because the OS handler installs once; use
either the core or a single host family per process, otherwise the second
stack would miss events. The GPUI host pumps through a bridge task and needs
no explicit pump, dispatching as actions or callbacks; the egui host pumps
once per update and requests a repaint on arrival; the CPUI host pumps once
per frame at the top of the UI callback and can also trigger actions. Key
conversion stays per framework, with `from_str` as the escape hatch for
Super and unnamed keys, and the `hotkey!` macro is re-exported from every
host. Registry queries cover pre-checks, `clear` plus drop covers release, and
releasing before exit is only needed when grabs must go away early.

## GPUI flavors (host crate only)

Select exactly one flavor, and select the one the application itself builds
against — the host takes that flavor's `gpui::App` and dispatches that
flavor's `Action`. `global-hotkey-core` has no flavor: it depends on no UI
framework at all.

| Feature     | GPUI it binds to                 |
| ----------- | -------------------------------- |
| `gpui-kit`  | GPUI Kit's snapshot (`gpui-pre`) — default |
| `gpui-fast` | GPUI Fast (`gpui-fast`)          |

```toml
global-hotkey-host-gpui = { version = "0.1", default-features = false, features = ["gpui-fast"] }
```

## Platform notes

- **Linux**: X11 first, Wayland portal fallback. The backend probes X11
  connectivity up front; without XWayland it falls back to the XDG desktop
  portal GlobalShortcuts interface. Portal registration opens a session
  lazily and binds the whole set at once, which may show a system
  confirmation dialog, and only supports triggers the shortcuts spec can
  express. X11 delivers **both** `Pressed` and `Released`; its grabs persist
  across sleep and lock while the X server lives.
- **macOS**: Carbon `RegisterEventHotKey` — no Accessibility permission needed.
  The platform modifier displays as `Cmd`.
- **Windows**: `RegisterHotKey` on the main thread's message loop. The platform
  modifier displays as `Super` (as on Linux).
- The cross-platform alias (`cmdorctrl` and siblings) lands on the platform
  modifier on macOS and on control elsewhere. Explicit `meta`/`cmd`/`super`
  always means the platform modifier.
- Availability is reconciled without resident listeners: after an unavailable
  start (no XWayland yet, or a manager creation failure) the backend re-probes
  lazily on availability queries and registration attempts, rebuilds the OS
  manager when the display service came back, and the bridge loop re-grabs the
  hotkeys it still tracks.
- Registration failures carry conflict attribution: the system-reported details
  (the Windows error code, the macOS status) plus an occupancy hint. A settings
  page can pre-check conflicts with `is_registered` / `len` and attribute the
  error without a new error type.
- Native Wayland details live in
  `docs/plan/global-hotkey-wayland-native-shortcuts.md`: the portal route
  above is the supported fallback; the KDE global-accel bus and
  per-compositor extensions remain future work.
- Thread affinity: create the backend and register/unregister on the same thread
  (normally the GPUI main thread). Off-thread use returns an error instead of
  touching native handles. Dropping a registration on the creating thread
  releases the OS grab synchronously, so an immediate re-register observes it.
- Every `GlobalHotkey` handle in a process shares **one** process-wide service
  (backend + registry + bridge task). The service is created on the first `new`
  call and is resident for the process lifetime, because the underlying event
  handler is a process-global `OnceCell` that cannot be reset.

## Examples

`hotkey_demo` registers a system-wide shortcut (`Ctrl+Alt+G`) that shows the
window from the background:

```bash
cargo run -p hotkey-gpui-examples --bin hotkey_demo
```

`hotkey_probe` is a windowless verification probe (register / unregister /
conflict / list / stress / recheck / availability) with exit codes for scripted checks:

```bash
cargo run -p hotkey-gpui-examples --bin hotkey_probe -- --probe
cargo run -p hotkey-gpui-examples --bin hotkey_probe -- --register
cargo run -p hotkey-gpui-examples --bin hotkey_probe -- --list
cargo run -p hotkey-gpui-examples --bin hotkey_probe -- --stress --count 4
cargo run -p hotkey-gpui-examples --bin hotkey_probe -- --recheck
```

## License

Apache-2.0
