# global-hotkey Wayland 原生快捷键支持：细化设计方案

状态：实施中
日期：2026-12-01
依据：`docs/plan/submodule-platform-gaps-tray-autostart-hotkey.md`（宿主立项）、`docs/plan/submodule-platform-gaps-implementation.md`（宿主实施案，其阶段一第 5 点将 Wayland 原生"另立方案"）、`docs/plan/global-hotkey-platform-gaps-fix-plan.md`（阶段一~三已落地）
范围：`global-hotkey-core` 与 `global-hotkey-host-gpui` 内就地修改；不新建 crate、不升级任何版本号与 GPUI 快照 pin；不引入输入设备直读与底层钩子

## 1. 背景与目标

Linux 当前唯一抓键路径是上游 `global-hotkey` 0.9 的 X11 后端：`GlobalHotkeyBackend::new` 先用 `x11rb` 做连通性快探，纯 Wayland 会话（无 XWayland）报告不可用并以错误返回。宿主实施案已在文档写明演进方向："桌面门户全局快捷键、KDE 全局加速总线或合成器扩展，另立方案"。本方案就是那个另立方案：为无 XWayland 的 Wayland 会话补一条原生抓键路径。

目标：

- 纯 Wayland 会话下，后端可用、可注册、可注销、可触发，事件经现有桥接管道送达应用；
- X11 路线保持不变，Wayland 原生路径只是 X11 不可用时的回退分支，同一后端类型、同一 `HotkeyBackend` 契约、同一宿主桥接循环；
- 依赖最小化：仅新增 Linux 目标下的 D-Bus 客户端依赖，且版本与宿主锁文件中已有版本对齐。

## 2. 路线选型

三条候选路线按发行版覆盖与集成代价比较：

| 路线 | 覆盖面 | 集成代价 | 结论 |
| --- | --- | --- | --- |
| XDG 桌面门户 `org.freedesktop.portal.GlobalShortcuts` | GNOME 46+、KDE Plasma 6（经 xdg-desktop-portal-kde）、hyprland 等 portal 后端；会话总线即达，沙箱内外同一路 | 一个 D-Bus 接口：CreateSession / BindShortcuts / ListShortcuts + Activated / Deactivated 信号 | **选此** |
| KDE `org.kde.kglobalaccel` 全局加速总线 | 仅 KDE，且该私有接口随 Plasma 大版本变动 | 需逐版本适配 | 不做，留作后续 |
| 合成器扩展协议（hyprland/sway 私有 IPC） | 每合成器各一套 | N 个适配器，无公共契约 | 不做 |

选 portal 的决定性理由：它是唯一有跨桌面公共契约的路线（接口版本 2，规范钉在 shortcuts-spec），GNOME 的 portal 后端内部就落在 `org.gnome.Shell` 的 `GrabAccelerators`，KDE 落在 KGlobalAccel——即 portal 本身就是"桌面原生快捷键"的标准化封装，不存在额外一层翻译损耗。

已知边界（写入文档与错误信息，不隐藏）：

- 会话内无 portal 后端、或后端版本不支持该接口时，仍按不可用降级，与现状一致；
- 绑定可能弹出用户确认对话框（GNOME："允许全局快捷键？"），拒绝则该组合绑定为空且永不触发；
- portal 触发串限制在基础层键位：纯修饰键、左右侧敏感修饰、Fn、鼠标键无法表达，注册即报错（与宿主文档"推迟纯修饰/左右侧"一致）；
- 无 `Released` 语义之外的重放：portal 只报 Activated/Deactivated，等价 Pressed/Released，桥接侧现有边沿去重直接复用。

## 3. D-Bus 接口与会话生命周期

接口钉在 `org.freedesktop.portal.GlobalShortcuts` v2（`/org/freedesktop/portal/desktop`，总线名 `org.freedesktop.portal.Desktop`）：

1. **CreateSession**（`options: a{sv}`，带 `handle_token` / `session_handle_token`）→ 返回 Request 句柄；在同连接上等 `Request::Response` 信号（`u response, a{sv} results`），`response == 0` 时取 `results["session_handle"]`（规范注：误实现为 `s`，向后兼容保持）。
2. **BindShortcuts**（`session_handle: o, shortcuts: a(sa{sv}), parent_window: s, options: a{sv}`）：每个元素为 `(shortcut_id, {"description": s, "preferred_trigger": s})`；规范约定**一个会话只能绑定一次**。响应经 `Request::Response` 返回绑定结果与 `trigger_description`。
   - `shortcut_id` 由本库分配：`ghk-{id}`，`id` 即上游 `HotKey::id()`（u32）——信号到来时按字符串尾部解析回数值 id，映射零成本且无歧义；
   - `preferred_trigger` 按 XDG shortcuts-spec：修饰符 `CTRL`/`ALT`/`SHIFT`/`LOGO`/`NUM` 与 xkbcommon 键名（去 `XKB_KEY_` 前缀）以 `+` 连接，如 `CTRL+ALT+Return`、`ALT+LOGO+d`。
3. **ListShortcuts**：探针与诊断用途，主路径不依赖。
4. **Activated / Deactivated**（`session_handle: o, shortcut_id: s, timestamp: t, options: a{sv}`）→ 映射为 `HotKeyState::Pressed` / `Released`。
5. **关闭会话**即释放全部抓键：注销全部时直接 Close Session；增删单个组合时按"会话只能绑定一次"的约定，**关闭旧会话并新建会话整体重绑**。已允许过同组组合的应用在 GNOME/KDE 后端不会重复弹确认框（允许记录按应用记忆），故重绑是低成本操作。

### 增删组合的重绑策略

`register` 首次调用才创建会话并绑定（惰性，避免无热键的应用弹任何对话框）；之后的每次 register/unregister 把账本快照整体重绑到新会话。注册频率按使用惯例是启动时一批，运行期增删罕见，重绑代价可接受；文档写明"建议启动时一次性注册全部组合"。

### 等待与超时

- CreateSession / 信号握手：5 秒超时——失败即判会话不可用；
- BindShortcuts：60 秒超时——为用户读确认对话框留时间；超时报注册错误而非永久阻塞主线程（注册在创建线程同步执行，与上游 X11 同步注册同型）。

## 4. 触发串转换

新模块 `wayland_trigger.rs`（无 cfg 门，任何目标可编译、可测）：

- `trigger_from_hotkey(&HotKey) -> anyhow::Result<String>`：`HotKeyModifiers` 的 control/alt/shift/platform 分别落 `CTRL`/`ALT`/`SHIFT`/`LOGO`；键名经映射表落到 xkbcommon 键名（`KeyA..KeyZ`→`a..z`、`Digit0..9`→`0..9`、`Enter`→`Return`、`ArrowLeft`→`Left`、`F1..F24`、常用标点与编辑键）；上游 `Code` 不在表内即报错，错误信息带原始键名。
- 无反向解析：信号只携带本库自分配的 `shortcut_id`，回程不需要从触发串还原键值（`ListShortcuts` 诊断输出原样透传）。
- 单测覆盖修饰组合、字母/功能键/方向键/标点映射与不支持键的报错——这些测试在 Windows 开发机上即可运行。

## 5. 核心后端集成（`global-hotkey-core`）

保持单一后端类型 `GlobalHotkeyBackend`，内部按平台分派：

- `Manager`（backend.rs）的 `inner: Option<GlobalHotKeyManager>` 改为 `Option<Grabber>`（cfg(linux)）：
  ```rust
  enum Grabber {
      Upstream(GlobalHotKeyManager), // X11 / Windows / macOS，行为不变
      Portal(PortalManager),         // 仅 Linux，X11 快探失败后尝试
  }
  ```
  register / unregister / clear 在 `Grabber` 上分派，账本（`registered` HashMap）与线程校验对两条路线一致。
- `make_manager`（仅 Linux 分支）顺序：`x11_available()` → 上游路线；否则 `portal::available()`（会话总线连通 + portal 对象 `version` 属性可读）→ portal 路线；两者皆败 → `(None, false)` 不可用。X11 存续时**优先 X11**：它无确认对话框、无会话生命周期，是更强的抓键。
- 新文件 `wayland.rs`（cfg(linux)）承载 `PortalManager`：zbus blocking API 全部在创建线程调用；信号监听在**一个**专用线程（与上游 x11 内部事件线程同型，非宿主文档禁止的"可用性常驻监听"），会话关闭时退出。
- 事件出口：`BackendInner` 增加 `event_handler: Mutex<Option<Arc<dyn Fn(u32, HotKeyState) + Send + Sync>>>`，`GlobalHotkeyBackend::set_event_handler` 设置；portal 监听线程以 `(id, state)` 回调之。上游路线不经过它（仍走 `GlobalHotKeyEvent::set_event_handler` 进程级泵）。
- `recheck` 翻转重探不变：portal 路线同样支持"启动时无会话总线、稍后恢复"的懒重探，翻转后由宿主桥接循环按账本重抓。
- 依赖：`[target.'cfg(target_os = "linux")'.dependencies] zbus = { version = "5", default-features = false, features = ["blocking-api", …] }`——宿主锁文件已锁 zbus 5.19.0（gpui 快照在 Linux 传递依赖引入），对齐 5 系不新增树内副本；zbus 6 已移除 blocking API，不取。

## 6. 宿主桥接接入（`global-hotkey-host-gpui`）

改动收敛在 `GlobalHotkeyService::new`：

- 桥接循环、`BridgeMsg`、注册表、`dispatch_event` 全部不动；
- 事件入桥：现有 `GlobalHotKeyEvent::set_event_handler` 闭包（转发 `BridgeMsg::Event`）之外，同一闭包体也交给 `backend.set_event_handler`——portal 监听线程以 `GlobalHotKeyEvent { id, state }`（上游字段为 pub，直接构造）调用它，与 X11 事件在桥接循环汇合，`dispatch_event` 按 `e.id` 查注册表分发，零分支；
- `is_available()` / `register_internal` 的懒重探与快速失败语义对 portal 路线自动生效，无宿主改动。

## 7. 错误语义

- 无会话总线 / 无 GlobalShortcuts 接口 → 后端不可用（`is_available() == false`），注册报"backend unavailable on this platform/session"，与纯 Wayland 现状文案一致但注明已探测 portal；
- 用户在确认框拒绝 → 注册错误："绑定被用户拒绝（binding denied by the user）"（portal `response != 0`）；
- 触发串不可表达（纯修饰、不支持键）→ 注册错误并带原始键名，提示该组合在 Wayland portal 上不可用；
- 重绑超时 / 会话丢失 → 注册错误，后端保持可用（下次重试重建会话）。

## 8. 验收

- 自动（Windows 开发机）：`cargo test -p global-hotkey-core`（触发串转换、Grabber 账本语义、既有单测全绿）；`cargo check` 宿主两 crate。Linux cfg 代码在本机不参与编译，其正确性以下述人工验收为准——这一点在提交说明中如实标注。
- 自动（Linux 会话主机）：`cargo test -p global-hotkey-core` + 宿主 `cargo check`；`examples/` 探针在 GNOME / KDE Wayland 会话实跑：注册 → 断言确认框出现并允许 → 键入断言 `Activated` 事件到达 → 注销断言抓键释放。
- 人工：portal 拒绝路径报"绑定被用户拒绝"；无 portal 后端的最小会话（如纯 wlroots 无 portal）回落不可用；XWayland 会话仍走 X11 路线。
- 文档同步：README 中英补"Wayland 原生（portal）路线"小节；核心 crate doc 的 Wayland 段落由"刻意推迟"改为"portal 回退路线已实现，KDE 私有总线与合成器扩展留作后续"。
