//! Windowless verification probe for `global-hotkey-host-gpui`.
//!
//! No window is opened; every mode exits with a status code so scripted checks
//! (xvfb + xdotool on Linux, manual runs elsewhere) can assert on it:
//!
//! ```sh
//! cargo run -p hotkey-gpui-examples --bin hotkey_probe -- --probe
//! cargo run -p hotkey-gpui-examples --bin hotkey_probe -- --register [--hotkey ctrl+alt+g] [--timeout 10]
//! cargo run -p hotkey-gpui-examples --bin hotkey_probe -- --unregister [--hotkey ctrl+alt+g]
//! cargo run -p hotkey-gpui-examples --bin hotkey_probe -- --conflict [--hotkey ctrl+alt+g]
//! cargo run -p hotkey-gpui-examples --bin hotkey_probe -- --list [--hotkey ctrl+alt+g]
//! cargo run -p hotkey-gpui-examples --bin hotkey_probe -- --stress [--count 4]
//! cargo run -p hotkey-gpui-examples --bin hotkey_probe -- --recheck [--hotkey ctrl+alt+g]
//! ```
//!
//! `list` checks the process registry (`is_registered`/`len`/`is_empty`)
//! without waiting for a key press, `stress` bulk-registers a function-key
//! range then proves `clear` released every grab, and `recheck` prints the
//! availability before and after the lazy re-probe plus a register round
//! trip. Unsupported portal triggers (pure modifiers, unmapped keys) fail
//! at registration with the key name, so they surface here as exit 1
//! instead of binding nothing.
//!
//! Exit codes: 0 = the asserted behavior held, 1 = it did not (timeout, a
//! duplicate registration unexpectedly succeeded, …), 2 = bad usage.

use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use global_hotkey_host_gpui::{GlobalHotkey, HotKey};

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let mode = match args.next().as_deref() {
        Some(m) if m.starts_with("--") && m != "--help" && m != "-h" => {
            m.trim_start_matches("--").to_string()
        }
        _ => {
            eprintln!(
                "usage: hotkey_probe --probe | --register | --unregister | --conflict | --list | --stress | --recheck \
                 [--hotkey KEY] [--timeout SECS] [--count N]"
            );
            return ExitCode::from(2);
        }
    };
    if mode == "help" {
        eprintln!(
            "usage: hotkey_probe --probe | --register | --unregister | --conflict | --list | --stress | --recheck \
             [--hotkey KEY] [--timeout SECS] [--count N]"
        );
        return ExitCode::from(2);
    }

    let mut hotkey_spec: Option<String> = None;
    let mut timeout = 10u64;
    let mut count = 4usize;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--hotkey" => match args.next() {
                Some(v) => hotkey_spec = Some(v),
                None => {
                    eprintln!("--hotkey requires a value");
                    return ExitCode::from(2);
                }
            },
            "--timeout" => match args.next().and_then(|v| v.parse().ok()) {
                Some(v) => timeout = v,
                None => {
                    eprintln!("--timeout requires a number");
                    return ExitCode::from(2);
                }
            },
            "--count" => match args.next().and_then(|v| v.parse().ok()) {
                Some(v) => count = v,
                None => {
                    eprintln!("--count requires a number");
                    return ExitCode::from(2);
                }
            },
            other => {
                eprintln!("unknown argument {other:?}");
                return ExitCode::from(2);
            }
        }
    }

    let hotkey_spec = hotkey_spec.unwrap_or_else(|| "ctrl+alt+g".into());

    // Observed outcome, shared with the code running inside the GPUI event
    // loop: `application().run` does not propagate the closure's return value,
    // so the closure stores its exit code here.
    let outcome = Arc::new(AtomicI32::new(0));
    let outcome_in_loop = outcome.clone();
    // Whether the hotkey event arrived (`--register` mode).
    let fired = Arc::new(AtomicBool::new(false));

    let fired_in_loop = fired.clone();
    let spec_in_loop = hotkey_spec.clone();
    let mode_in_loop = mode.clone();
    gpui_kit::application().run(move |cx| {
        let code = run_mode(
            &mode_in_loop,
            &spec_in_loop,
            timeout,
            count,
            &fired_in_loop,
            cx,
        );
        outcome_in_loop.store(code, Ordering::SeqCst);
        if mode_in_loop != "register" || code != 0 {
            // In register mode a zero code means "registered, waiting for the
            // event"; the loop keeps running until the event or the timeout.
            cx.quit();
        }
    });

    let code = outcome.load(Ordering::SeqCst);
    if mode == "register" && code == 0 && !fired.load(Ordering::SeqCst) {
        // The loop ended without an event and without the timeout thread
        // failing first (e.g. something else quit the app): treat as failure.
        eprintln!("event loop ended before any hotkey event arrived");
        return ExitCode::FAILURE;
    }
    ExitCode::from(code.clamp(0, 255) as u8)
}

/// Run one probe mode inside the GPUI event loop; returns the exit code.
fn run_mode(
    mode: &str,
    hotkey_spec: &str,
    timeout: u64,
    count: usize,
    fired: &Arc<AtomicBool>,
    cx: &mut gpui_kit::App,
) -> i32 {
    let hk = match GlobalHotkey::new(cx) {
        Ok(hk) => hk,
        Err(error) => {
            eprintln!("failed to create global hotkey service: {error}");
            return 1;
        }
    };

    let hotkey = match HotKey::from_str(hotkey_spec) {
        Ok(hk) => hk,
        Err(error) => {
            eprintln!("invalid hotkey {hotkey_spec:?}: {error}");
            return 2;
        }
    };

    match mode {
        "probe" => {
            // Session shape first: without X11 the backend falls back to the
            // portal route, so available can mean either grab path. Prove the
            // reported path with a register round trip instead of trusting
            // the flag alone.
            println!(
                "probe session: XDG_SESSION_TYPE={:?} WAYLAND_DISPLAY={:?} DISPLAY={:?}",
                std::env::var("XDG_SESSION_TYPE").ok(),
                std::env::var("WAYLAND_DISPLAY").ok(),
                std::env::var("DISPLAY").ok(),
            );
            let available = hk.is_available();
            println!("global hotkey available: {available} (platform probe mode)");
            if available {
                match hk.register(hotkey) {
                    Ok(reg) => {
                        reg.unregister();
                        println!("probe register round trip ok");
                        0
                    }
                    Err(error) => {
                        eprintln!("registration failed while available: {error}");
                        1
                    }
                }
            } else {
                match hk.register(hotkey) {
                    Ok(_reg) => {
                        eprintln!("registration unexpectedly succeeded while unavailable");
                        1
                    }
                    Err(error) => {
                        println!("unavailable registration failed as expected: {error}");
                        0
                    }
                }
            }
        }
        "register" => {
            if !hk.is_available() {
                eprintln!("backend unavailable; nothing to register against");
                return 1;
            }
            let fired_in_callback = fired.clone();
            let registration = hk.on_hotkey_with(hotkey, move |cx, ev| {
                println!("hotkey event received: state={ev:?}");
                fired_in_callback.store(true, Ordering::SeqCst);
                cx.quit();
            });
            match registration {
                Ok(_reg) => {
                    // Keep the registration alive for the whole run: the
                    // handle unregisters on drop, so forget it instead of
                    // letting it die at the end of this closure.
                    std::mem::forget(_reg);
                    let fired_for_thread = fired.clone();
                    let deadline = Duration::from_secs(timeout);
                    std::thread::spawn(move || {
                        std::thread::sleep(deadline);
                        // Only fail if the loop is still waiting for the
                        // event; if it already fired, the app is exiting.
                        if !fired_for_thread.load(Ordering::SeqCst) {
                            eprintln!("timeout: no hotkey event within {deadline:?}");
                            std::process::exit(1);
                        }
                    });
                    println!("registered {hotkey_spec}; press it within {timeout}s (app is windowless)");
                    0
                }
                Err(error) => {
                    eprintln!("registration failed: {error}");
                    1
                }
            }
        }
        "unregister" => {
            if !hk.is_available() {
                eprintln!("backend unavailable; nothing to register against");
                return 1;
            }
            // register -> unregister -> re-register: the second registration
            // only succeeds if the first grab was actually released.
            let first = hk.on_hotkey_with(hotkey.clone(), |_, _| {});
            match first {
                Ok(reg) => reg.unregister(),
                Err(error) => {
                    eprintln!("initial registration failed: {error}");
                    return 1;
                }
            }
            match hk.register(hotkey) {
                Ok(_reg) => {
                    std::mem::forget(_reg);
                    println!("unregister + re-register of {hotkey_spec} succeeded");
                    0
                }
                Err(error) => {
                    eprintln!("re-register after unregister failed: {error}");
                    1
                }
            }
        }
        "conflict" => {
            if !hk.is_available() {
                eprintln!("backend unavailable; nothing to register against");
                return 1;
            }
            let first = hk.on_hotkey_with(hotkey.clone(), |_, _| {});
            if let Err(error) = first {
                eprintln!("first registration failed: {error}");
                return 1;
            }
            match hk.register(hotkey) {
                Ok(_reg) => {
                    std::mem::forget(_reg);
                    eprintln!("duplicate registration unexpectedly succeeded for {hotkey_spec}");
                    1
                }
                Err(error) => {
                    println!("duplicate registration rejected as expected: {error}");
                    0
                }
            }
        }
        "list" => {
            if !hk.is_available() {
                eprintln!("backend unavailable; nothing to register against");
                return 1;
            }
            let other_spec = if hotkey_spec != "ctrl+alt+h" {
                "ctrl+alt+h"
            } else {
                "ctrl+alt+j"
            };
            let other = match HotKey::from_str(other_spec) {
                Ok(hotkey) => hotkey,
                Err(error) => {
                    eprintln!("invalid hotkey {other_spec:?}: {error}");
                    return 2;
                }
            };
            if !hk.is_empty() || hk.len() != 0 {
                eprintln!("fresh probe should start with an empty registry");
                return 1;
            }
            let first = match hk.on_hotkey_with(hotkey.clone(), |_, _| {}) {
                Ok(reg) => reg,
                Err(error) => {
                    eprintln!("first registration failed: {error}");
                    return 1;
                }
            };
            if !hk.is_registered(&hotkey) || hk.len() != 1 {
                eprintln!("registry did not track the first hotkey");
                return 1;
            }
            let second = match hk.on_hotkey_with(other.clone(), |_, _| {}) {
                Ok(reg) => reg,
                Err(error) => {
                    eprintln!("second registration failed: {error}");
                    return 1;
                }
            };
            if hk.len() != 2 || !hk.is_registered(&other) {
                eprintln!("registry did not track the second hotkey");
                return 1;
            }
            first.unregister();
            if hk.is_registered(&hotkey) || hk.len() != 1 {
                eprintln!("registry did not release the first hotkey");
                return 1;
            }
            second.unregister();
            if !hk.is_empty() {
                eprintln!("registry should be empty after unregistering both");
                return 1;
            }
            println!("list tracking ok: register x2 -> unregister x2");
            0
        }
        "stress" => {
            if !hk.is_available() {
                eprintln!("backend unavailable; nothing to register against");
                return 1;
            }
            let want = count.clamp(1, 12);
            let mut held = Vec::new();
            for index in 1..=want {
                let spec = format!("ctrl+alt+F{index}");
                let key = match HotKey::from_str(&spec) {
                    Ok(key) => key,
                    Err(error) => {
                        eprintln!("invalid hotkey {spec:?}: {error}");
                        return 2;
                    }
                };
                match hk.on_hotkey_with(key, |_, _| {}) {
                    Ok(reg) => held.push(reg),
                    Err(error) => {
                        eprintln!("stress register {spec} failed: {error}");
                        return 1;
                    }
                }
            }
            if hk.len() != held.len() {
                eprintln!("registry length does not match bulk registration");
                return 1;
            }
            println!("stress registered {want}");
            hk.clear();
            drop(held);
            if !hk.is_empty() {
                eprintln!("registry should be empty after clear");
                return 1;
            }
            match hk.register(hotkey) {
                Ok(_reg) => {
                    std::mem::forget(_reg);
                    println!("stress re-register after clear ok");
                    0
                }
                Err(error) => {
                    eprintln!("re-register after clear failed: {error}");
                    1
                }
            }
        }
        "recheck" => {
            let before = hk.is_available();
            println!("recheck before: {before}");
            let after = hk.is_available();
            println!("recheck after: {after}");
            if after {
                match hk.register(hotkey) {
                    Ok(reg) => {
                        reg.unregister();
                        println!("recheck register round trip ok");
                        0
                    }
                    Err(error) => {
                        eprintln!("registration failed after recheck: {error}");
                        1
                    }
                }
            } else {
                match hk.register(hotkey) {
                    Ok(_reg) => {
                        eprintln!("registration unexpectedly succeeded while unavailable");
                        1
                    }
                    Err(error) => {
                        println!("unavailable registration failed as expected: {error}");
                        0
                    }
                }
            }
        }
        other => {
            eprintln!("unknown mode {other:?}");
            2
        }
    }
}
