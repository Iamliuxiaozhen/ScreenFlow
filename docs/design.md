# ScreenFlow 设计文档

ScreenFlow 在 KDE Plasma 6（Wayland）上按窗口所在的显示器，把**单个应用**的音频流路由到该显示器对应的音频输出，不改系统默认输出。

## 1. 决策

| 项 | 结论 |
|---|---|
| 语言 / 结构 | 全 Rust，Cargo workspace：`screenflow-core`、`screenflow-daemon`、`screenflow-cli`、`screenflow-ui` |
| 窗口追踪 | KWin JS 脚本（只上报）→ D-Bus → 守护进程；防抖和仲裁在守护进程侧 |
| 音频后端 v1 | `pactl` 子进程，封装在 `AudioRouter` trait 之后 |
| 仲裁策略 | `focus`（最近聚焦）与 `priority`（屏幕优先级）都实现，设置里选；全局默认 + 按应用覆盖 |
| `focus` 迟滞 | 默认 400 ms，可配置 |
| `priority` 参与规则 | 仅配置了具体输出设备的屏参与竞争 |
| UI | Slint，独立二进制，由守护进程按需拉起 |
| 托盘 | 守护进程用 `ksni` |
| 配置 | `~/.config/screenflow/config.toml` |
| 打包 | `.deb`（`debian/`），v1 不做离线构建，不切声卡 profile |
| 许可证 | 源码 MIT；UI 使用 Slint Royalty-Free 2.0 |

粒度说明：PipeWire 的流上只有进程 PID，没有窗口标识。所以这是"由窗口位置驱动的应用级路由"。同一进程的多个窗口只有一条流，由仲裁策略决定跟随哪个窗口。

## 2. M0 实测结果（2026-12-20，Plasma 6.6.x / PipeWire 1.6.2 / WirePlumber 0.5 / `pactl` 17.0）

### 2.1 具名 KWin 脚本的加载与卸载：成立

- `org.kde.KWin /Scripting loadScript(path, name)` 返回脚本 id，再调用 `/Scripting/Script<id>` 的 `run` 启动。
- `unloadScript(name)` 按名卸载；`isScriptLoaded(name)` 可查询。
- **重复加载同名脚本返回 `-1`**，守护进程启动时必须先卸载同名脚本再加载。
- 整个过程不写 `kwinrc`。
- 脚本里 `workspace.windowList()`、`w.internalId`、`w.pid`、`w.resourceClass`、`w.desktopFileName`、`w.normalWindow`、`w.minimized`、`w.output.{name,model,manufacturer,serialNumber}`、`callDBus` 均可用。
- 脚本能把全量窗口快照推给会话总线上的服务。
- `normalWindow` 能过滤掉 plasmashell 的面板和小部件窗口。

### 2.2 WirePlumber 会记住被挪过的流：成立，会与我们抢

- 状态文件：`~/.local/state/wireplumber/stream-properties`，条目形如 `Output/Audio:application.name:<应用名>={"target": "<sink 名>", ...}`。
- 把一条流挪到某个 sink 后，同名应用的新流会直接落在那个 sink 上。
- `pactl move-sink-input` 会在流节点上写 `target.node` 与 `target.object` 元数据。
- 删除 `target.object` 元数据**不会**让流回去，此办法无效。
- **把流挪到"当前默认 sink"会把目标重置为 `-1`（跟随默认）**，之后同名应用重开会落在默认输出。因此"系统默认输出"语义可以直接用 `move-sink-input <流> <默认 sink>` 实现，不会留下固定记忆。

对设计的影响：
- 应用重开时，新流可能先落在上次的 sink 上，守护进程再纠正，中间会有一小段声音走错位置。v1 接受这一点并在文档里说明。
- 守护进程对每条新流都要做一次路由判断，不能只在窗口变化时路由。

### 2.3 流 PID 回溯到窗口 PID：成立

真实 Chrome（窗口 PID 23048，主进程）播放音频时：

```
stream=2873 app='Google Chrome' binary='chrome' pid=24100
链: 24100 -> 23048 | 命中窗口 PID: 23048
流进程: /opt/google/chrome/chrome --type=utility --utility-sub-type=audio.mojom.AudioService ...
```

流上记录的是 `AudioService` 子进程 24100，不是窗口 PID，沿 `/proc/<pid>/stat` 的 PPID 链向上一步命中窗口 PID。**PPID 回溯是必须的，不是兜底。** 仍保留 `application.process.binary` 与窗口 `desktopFileName`/`resourceClass` 的名称匹配作为兜底，用于 Flatpak 等 PID 不在同一命名空间的情况（本轮未测）。

### 2.4 其他实测事实

- 显示器信息（KWin `output.*`）：

  | 连接器 | model | manufacturer | serial |
  |---|---|---|---|
  | `eDP-1` | `eDP-1` | California Institute of Technology | 空 |
  | `HDMI-A-3` | `HDMI TO USB` | HJW | `1` |
  | `DP-6` | `Mi Monitor` | Xiaomi Corporation | `6732100024978` |

  采集卡的序列号是 `1`，可能不唯一；内置屏序列号为空，型号等于连接器名。屏幕标识用"制造商 | 型号 | 序列号"，序列号为空时退回连接器名。
- 屏幕与音频设备的对应：`pactl -f json list cards` 里声卡端口的 `properties["device.product.name"]`（`HDMI TO USB`、`Mi Monitor`）与 KWin 的 `output.model` 一致。
- 声卡 `alsa_card.pci-0000_01_00.1` 当前 profile 为 `output:hdmi-stereo`（采集卡）。该 profile 下红米没有 sink，这与"红米不出声"的需求一致。v1 不切 profile。
- `pactl -f json` 在中文环境下会往标准错误输出 `Invalid non-ASCII character`，JSON 本身不受影响。守护进程调用 `pactl` 时要设 `LC_ALL=C.UTF-8` 并忽略标准错误中的这类噪声。
- 流的 `application.process.id` 在没有 PID 命名空间隔离时与真实进程一致。

## 3. 架构

```mermaid
flowchart LR
  KS["KWin 脚本<br/>(只上报)"] -- "D-Bus: WindowChanged / Resync" --> D
  subgraph D["screenflowd"]
    direction TB
    E["引擎: 防抖 / 迟滞 / 静默期"] --> A["仲裁: focus | priority"]
    A --> R["AudioRouter (pactl)"]
    T["托盘 ksni"]
  end
  R -- "move-sink-input" --> PW["PipeWire"]
  UI["screenflow-ui (Slint)"] <-- "D-Bus: GetState / SetConfig" --> D
  CLI["screenflow (CLI)"] <-- "D-Bus" --> D
```

详细的配置 schema、D-Bus 接口、仲裁算法和里程碑见实施计划，落地时同步更新到本文。

## 4. 里程碑

| 里程碑 | 内容 | 状态 |
|---|---|---|
| M0 | 验证三项假设，抓取真实样本 | 完成 |
| M1 | `screenflow-core` 与单元测试 | 待做 |
| M2 | `screenflowd`：KWin 桥、`pactl` 后端、托盘 | 待做 |
| M3 | `screenflow` CLI：`status` / `discover` / `doctor` | 待做 |
| M4 | Slint UI | 待做 |
| M5 | `debian/` 打包与文档 | 待做 |
