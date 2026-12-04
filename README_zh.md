# global-hotkey

为应用提供**系统级全局快捷键**，拆分为框架无关内核与轻量宿主适配层：即使应用处于后台、没有焦点窗口，组合键也能触发。

- `global-hotkey-core`：不依赖任何 UI 框架。拥有快捷键模型（`HotKey` 解析、格式化与转换）与经由跨平台 `global-hotkey` crate 的 OS 级注册（Windows / macOS / Linux(X11) 支持，外加 no-op 兜底）。
- `global-hotkey-host-gpui`：GPUI 适配层。OS 按键事件被桥接回 GPUI 主线程，以 GPUI [`Action`] 或普通回调的形式派发，因此后台快捷键的行为与应用菜单、快捷键路径一致。
- 当平台无法提供全局快捷键时，`is_available()` 为 `false`，注册调用直接返回错误而非挂起，应用照常启动。

## 工作原理

```
  GPUI 主线程                                 OS 回调线程（非 GPUI）
  ──────────────                             ──────────────────────
  GlobalHotkey::new(cx)
    • 后端（global-hotkey-core）
    • flume 通道 + bridge task                Windows  WM_HOTKEY
    • 注册表 id → Registration                macOS    Carbon 事件
  register / on_hotkey / unregister           Linux    x11rb XGrabKey
  cx.spawn + AsyncApp::update 派发
    → App::dispatch_action / 回调
```

原生平台线程只负责 `send` 事件；所有 GPUI 状态访问（`dispatch_action`、回调）都发生在主线程的 `flume` 桥接中，与 `tray-host-gpui` 完全一致。

## 用法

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

        // Action 形式：无焦点时也能抵达 App::on_action。
        let _r1 = hk.on_hotkey(HotKey::from_str("ctrl+alt+g").unwrap(), ShowWindow);

        // 回调形式，可感知 Pressed / Released。
        let _r2 = hk.on_hotkey_with(HotKey::from_str("ctrl+alt+q").unwrap(), |cx, ev| {
            if ev.state == global_hotkey_host_gpui::HotkeyState::Pressed { cx.quit(); }
        });
    });
}
```

`HotKey` 可解析快捷键字符串（`"ctrl+shift+space"`、`"cmdorctrl+g"`），可经 `hotkey_from_keystroke` 由 GPUI `Keystroke` 转换，并支持 `Display`。`hotkey!` 宏可按标志构造：`hotkey!(control | alt => "g")`。

框架无关程序直接使用 `global-hotkey-core`：用 `GlobalHotkeyBackend::new` 构造后端，注册 `HotKey`，在自己的泵送循环里读取 OS 事件。

## 框架集成

三宿主在进程内共享同一服务（后端加注册表加桥接通道），因为 OS 回调只能安装一次；同进程只用内核或单一宿主系列，否则第二个栈会收不到事件。GPUI 宿主经桥接任务泵送而无需显式泵送，可分发动作或回调；egui 宿主每轮更新泵送一次并在事件到达时请求重绘；CPUI 宿主每帧在 UI 回调顶部泵送一次，还可触发动作。按键转换按框架区分，`from_str` 作为 Super 与未命名键的逃生口，`hotkey!` 宏由每个宿主重导出。注册表查询覆盖预检，`clear` 加丢弃覆盖释放；仅在需要提前释放抓键时才需在退出前释放。

## 选择 GPUI flavor（仅 host crate）

恰好选择一个，且必须与应用自身构建所用的 GPUI 一致——host 接受该 flavor 的 `gpui::App` 并分发该 flavor 的 `Action`。`global-hotkey-core` 没有 flavor：它完全不依赖 UI 框架。

| Feature     | 绑定的 GPUI                          |
| ----------- | ------------------------------------ |
| `gpui-kit`  | GPUI Kit 快照（`gpui-pre`）——默认     |
| `gpui-fast` | GPUI Fast（`gpui-fast`）              |

```toml
global-hotkey-host-gpui = { version = "0.1", default-features = false, features = ["gpui-fast"] }
```

## 平台说明

- **Linux**：X11 优先、Wayland 门户回落。后端先做 X11 连通性探测；无 XWayland 时回落到 XDG 桌面门户 GlobalShortcuts 接口。门户注册按需建会话并一次性绑定全量组合，可能弹出系统确认框，仅支持快捷键规范可表达的触发器。X11 **同时**产生 `Pressed` 与 `Released`；X 服务存续期间抓键在睡眠锁屏后仍在。
- **macOS**：Carbon `RegisterEventHotKey`——无需辅助功能权限。平台修饰键展示为 `Cmd`。
- **Windows**：在主线程消息循环上 `RegisterHotKey`。平台修饰键与 Linux 一样展示为 `Super`。
- 跨平台别名（`cmdorctrl` 及其变体）在 macOS 落到平台修饰键，在其他平台落到控制键。显式的 `meta`/`cmd`/`super` 恒为平台修饰键。
- 可用性对账不引入常驻监听线程：初始不可用（尚无 XWayland，或管理器创建失败）时，后端在可用性查询与注册尝试时懒重探；显示服务回来后重建 OS 管理器，桥接循环随之重抓现存热键。
- 注册失败携带冲突归因：系统上报的细节（Windows 错误码、macOS 状态）加占用提示。设置页可用 `is_registered` / `len` 做预判，无需新增错误类型即可归因。
- Wayland 原生细节见 `docs/plan/global-hotkey-wayland-native-shortcuts.md`：上述门户回落为已支持路径；KDE 全局加速总线与合成器扩展仍是后续工作。
- 线程亲和：后端创建与注册/注销须在同一线程（通常为 GPUI 主线程），跨线程调用直接返回错误。创建线程上丢弃注册句柄会同步释放系统抓键，紧随其后的重注册可观察到释放。
- 进程内所有 `GlobalHotkey` 句柄**共享同一个**进程级服务（后端 + 注册表 + 桥接任务）。该服务在首次 `new` 时创建，并随进程生命周期常驻——因为底层事件处理器是进程级 `OnceCell`，无法被重置。

## 示例

`hotkey_demo` 注册一个系统级快捷键（`Ctrl+Alt+G`），可从后台唤出窗口：

```bash
cargo run -p hotkey-gpui-examples --bin hotkey_demo
```

`hotkey_probe` 是无窗口验证探针（register / unregister / conflict / list / stress / recheck / availability），以退出码供脚本断言：

```bash
cargo run -p hotkey-gpui-examples --bin hotkey_probe -- --probe
cargo run -p hotkey-gpui-examples --bin hotkey_probe -- --register
cargo run -p hotkey-gpui-examples --bin hotkey_probe -- --list
cargo run -p hotkey-gpui-examples --bin hotkey_probe -- --stress --count 4
cargo run -p hotkey-gpui-examples --bin hotkey_probe -- --recheck
```

## 许可证

Apache-2.0
