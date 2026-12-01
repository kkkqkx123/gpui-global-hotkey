# global-hotkey 通用内核 + 宿主适配层改造设计

> 状态：已实施（`global-hotkey-core` / `global-hotkey-host-gpui` 拆分完成，纯净性脚本见 `scripts/check-core-purity.sh`）
> 日期：2026-12-01
> 参照基线：`crates/compograph/docs/plan/compograph-host-portable-core-design.md`；
> 先行验证：`crates/autostart` 已按同一模式完成 `autostart-core` / `autostart-host-gpui` 拆分（含 `scripts/check-core-purity.sh` 与虚拟 workspace 布局），本设计复用其结论与步骤形状
> 约束：不做向后兼容，不保留 legacy shim；只按职责拆分，不建 v2 替代模块；改造期间不升级任何版本号与 GPUI 快照 pin

---

## 1. 结论

能改，难度介于 autostart 与 tray 之间。

有利条件是底层 `global-hotkey` crate 本身已框架无关（跨平台抓键、X11/Wayland 兼容、空实现回退），真正的 GPUI 耦合只集中在两处：`hotkey.rs` 的 `Modifiers`/`Keystroke`/`SharedString` 类型借用，以及 `lib.rs` 的进程级服务（`OnceLock` 单例、`cx.spawn` 桥接任务、`AsyncApp::update` 加 `dispatch_action` 分发）。改造即把按键描述与注册语义沉入内核，把执行器与分发留在 host，与 autostart 的拆分形状基本一致，只是多出一道“按键类型抽象”接缝。

---

## 2. 现状依赖审计

| 位置 | GPUI 足迹 | 性质 |
|---|---|---|
| `hotkey.rs`（`HotKey` 解析、格式化、`From<Keystroke>`、`hotkey!` 宏） | `Modifiers`、`Keystroke`、`SharedString` | 语法与语义框架无关，类型借用耦合；抽象后进内核 |
| `event.rs`（`HotkeyEvent`） | 仅通过 `HotKey` 间接引用 GPUI（`HotKeyState` 重导出自 `global-hotkey`，已纯净） | 随 `HotKey` 自动解耦 |
| `backend.rs`（`HotkeyBackend` trait、`Manager` 包装、X11 探测） | 仅通过 `HotKey` 间接引用；`unsafe impl Send/Sync` 的正确性论证绑定 GPUI 主线程 | trait 与探测进内核，线程论证改写为 host 约束 |
| `platform.rs` | 类型别名，无实质依赖 | 随 backend 搬迁 |
| `lib.rs`（`GlobalHotkeyService` 单例、桥接任务、动作分发、回调执行、`HotkeyRegistration`） | `App`、`AsyncApp`、`Action`、执行器 `spawn`、`dispatch_action` | 宿主层，整体移入 host；`flume` 通道是框架无关的可保留在内核侧 |

---

## 3. 目标架构

单内核加单宿主：

```text
crates/global-hotkey/
├── Cargo.toml              # 虚拟 workspace 清单；gpui 后端 pin 留在
│                           # [workspace.dependencies]（见 §6）
├── crates/
│   ├── core/               # hotkey-core：零 UI 框架依赖（见 §4）
│   └── host-gpui/          # hotkey-host-gpui：单例、桥接、分发（见 §5）
├── examples/*              # 改调 host-gpui，行为不变
└── docs/plan/              # 本目录
```

依赖方向严格单向：`core ← host-gpui ← examples`。`global-hotkey` 与 `x11rb`（Linux 探测）是框架无关依赖，随后端留在内核。纯净性脚本照抄 autostart 的 `check-core-purity.sh`。

---

## 4. 内核的归属

- 按键类型：`hotkey.rs` 搬入，`Modifiers` 改为内核自有四布尔结构（控制、alt、shift、platform），`key` 改为 `String`；解析规则（修饰键前缀、单主键、大小写别名）与展示格式保持不变。`hotkey!` 宏随之搬入并指向内核路径。
- 事件与后端：`HotkeyEvent`（`hotkey` 字段类型换为内核 `HotKey`）、`HotkeyBackend` trait、`Manager` 包装、`x11_available` 探测整体搬入；`Manager` 的线程安全性论证改写为“仅由 host 在其 UI 线程访问”，不再点名 GPUI。
- 注册表与通道：进程级注册表（id 到按键的映射）与 `flume` 事件通道搬入内核，OS 回调（`set_event_handler` 的进程全局一次性安装）由内核负责把原生事件送入通道；通道的消费端交 host 泵送。注册与注销的 OS 调用保持同步语义，失败直接返回错误（现状 Wayland 下 fail-fast 行为不变）。

---

## 5. 宿主适配层的归属

`host-gpui` 只做三件事，禁止容纳按键解析与平台抓键逻辑：

- 单例与桥接：`OnceLock` 进程级服务的持有、`cx.spawn` 桥接任务、通道消费循环移入 host；分发时沿用现状“锁内只取快照、用户代码在锁外执行”的顺序，避免回调重入注册表时死锁。
- 分发与回调：`Action` 分发（经 `App::dispatch_action`，未聚焦时走应用级监听）与 `FnMut(&mut App, HotkeyEvent)` 回调的持有与执行留在 host；`on_hotkey` / `on_hotkey_with` / `register` 的公开签名不变，内部把 GPUI `Action`/`Keystroke` 译为内核类型后调用内核。
- 转换与宏：`From<Keystroke> for HotKey`、`HotKey::from(Keystroke)` 方向的转换函数放在 host；`hotkey!` 若用户更习惯从 host 导入，由 host 重导出内核宏。双风味 feature 开关与别名原样保留在 host。现状文档中提到但实际不存在的 `gpui` / `gpui-ce` flavor 描述随本次改造一并订正为 `gpui-kit` / `gpui-fast`。

---

## 6. 实施步骤与验收

| 步骤 | 内容 | 验收 |
|---|---|---|
| M1 | 建 workspace 与 `core` 骨架：搬入按键解析、事件、后端 trait 与探测，`Modifiers`/`SharedString` 替换为内核类型，加纯净性脚本 | 解析与格式化单测在无 GPUI 下全绿 |
| M2 | 注册表与通道内核化：OS 回调送入通道，注销走通道转交；线程论证改写 | Wayland 下 fail-fast、重复注册报错等行为不变 |
| M3 | host 重建单例、桥接泵送、分发与转换；examples 改调；废弃 flavor 文档订正 | demo 与 probe 行为不变 |
| M4 | 文档与收尾：README（core 直用与 host 用法）、锁文件刷新、pin 与主仓一致性确认 | `cargo clippy --all-targets`、`cargo test` 通过 |

根 manifest 转虚拟 workspace 时，把 `gpui-kit-backend` / `gpui-fast-backend` 的 pin 保留在 `[workspace.dependencies]`（autostart 已验证该写法可被 `script/check-submodule-pins.py` 正常检出），否则 host 的 pin 检查会误报缺失。

---

## 7. 风险与开放点

- 进程全局回调只能安装一次：内核负责安装、host 负责消费的分工必须在文档中写死；同一进程混用 core 直用与 host 时通道消费权归属需明确（建议：谁先创建服务谁拥有泵送权，后创建者共享句柄，与现状 `get_or_init` 语义一致）。
- 按键命名兼容：内核解析器复用 `global-hotkey` 自身的字符串解析（现状做法），展示格式（`Ctrl+Shift+…`）由内核统一生成，host 不再拼接，避免菜单与快捷键文本两处 diverge。
- Release 事件：X11 下同时投递按下与释放，现状桥接对两种状态分别处理，改造时该分支原样迁入 host，不合并、不省略。
- 后台线程约束：`Manager` 的跨线程共享论证依赖“访问恒在同一 UI 线程”，host 需在构造处以线程检查固定该约束（与 `autostart-host-gpui` 的做法一致）。
