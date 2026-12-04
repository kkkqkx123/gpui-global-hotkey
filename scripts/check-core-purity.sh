#!/usr/bin/env bash
# Verify that the global-hotkey core stays free of UI-framework dependencies
# and that each host adapter only depends on its own framework.
#
# The host-portable core design
# (docs/plan/global-hotkey-host-portable-core-design.md) forbids
# `global-hotkey-core` from depending on any UI framework; host-specific code
# lives in `crates/host-gpui` (and future host adapters) and the application
# layer. Each host in turn must not pull in another framework:
# `host-gpui` must not depend on cpui/egui, `host-cpui` must not depend on
# gpui/egui, and `host-egui` must not depend on gpui/cpui.
#
# Usage: scripts/check-core-purity.sh   (run from the global-hotkey workspace root)

set -euo pipefail

fail=0

check_tree() {
    local target="$1"
    local pattern="$2"
    local label="$3"
    local hits
    if hits=$(cargo tree -e normal --prefix depth -p "$target" 2>&1 | awk '{print $2}' | rg -i "$pattern"); then
        echo "FAIL: '$target' depends on a foreign UI framework ($label):"
        echo "$hits" | sed 's/^/    /'
        fail=1
    else
        echo "ok: $target ($label clean)"
    fi
}

# Core must not see any UI framework at all.
check_tree "global-hotkey-core" '^(gpui|cpui|egui|eframe|epaint|emath|ecolor|tao|winit|slint|tauri)([-_]|$)' "core"
echo
# Hosts may see their own framework but must not see the other two families.
check_tree "global-hotkey-host-gpui" '^(cpui|egui|eframe|epaint|emath|ecolor|slint|tauri)([-_]|$)' "host-gpui"
check_tree "global-hotkey-host-cpui" '^(gpui|egui|eframe|epaint|emath|ecolor|slint|tauri)([-_]|$)' "host-cpui"
check_tree "global-hotkey-host-egui" '^(gpui|cpui|eframe|epaint|emath|ecolor|slint|tauri)([-_]|$)' "host-egui"

echo
if [ "$fail" -ne 0 ]; then
    exit 1
fi
echo "global-hotkey-core is UI-framework free; hosts only depend on their own framework."
