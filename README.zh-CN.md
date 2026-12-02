# Voice Input

> 面向 Omarchy、Hyprland 与 Wayland 的低延迟、Agent-aware 语音输入服务。

[![CI](https://github.com/Saco93/voice-input/actions/workflows/ci.yml/badge.svg)](https://github.com/Saco93/voice-input/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Rust 2024](https://img.shields.io/badge/Rust-2024-orange.svg)](https://www.rust-lang.org/)
[![Wayland](https://img.shields.io/badge/Wayland-native-6b7280.svg)](https://wayland.freedesktop.org/)

[English](README.md) · **简体中文** · [Documentation](https://github.com/Saco93/voice-input/wiki) · [中文文档](https://github.com/Saco93/voice-input/wiki/Home.zh-CN)

Voice Input 是一个常驻式 dictation 服务，提供实时转写、原生动态 HUD、全音频最终识别、保守的 LLM 整理，以及来自 dictation 开始时聚焦的 Pi 或 Codex 会话的可选术语上下文。

## 实现原理

```mermaid
flowchart LR
    Mic[麦克风<br/>16 kHz PCM] --> A3[Qwen-Audio-3 Streaming]
    A3 --> Final[可选的 Audio3 Native 最终处理]
    Final --> LLM[LLM refinement<br/>默认预算 15 秒]
    A3 -. 流式结果 .-> LLM
    LLM --> Out[Wayland / XWayland 输出]
    A3 -. 实时文本 .-> HUD[Quickshell HUD]
    Local[本地 CLI fallback] -. 远程识别恢复 .-> LLM
    Agent[开始时聚焦的 Pi / Codex] -. 术语快照 .-> A3
    Agent -. 同一快照 .-> Final
    Agent -. 合并后的词汇表 .-> LLM
```

1. 常驻 PipeWire capture service 保留一小段 pre-roll，避免快捷键按下后最开始的语音被截掉。录音达到配置的时长上限后会自动停止并进入最终处理；默认上限为五分钟。
2. Qwen-Audio-3 Streaming 通过容量受限的非阻塞 queue 和公平的双向 WebSocket 处理，把 partial transcript 发送到 HUD。如果在发送 `finish-task` 前发生一次可恢复的传输中断，worker 会创建一个 replacement task，并从头重放保留的全部原始 PCM packet，同时继续录音。
3. Toggle off 后，流式任务会提供主要的最终 transcript。用户可以通过 Adaptive 或 Always 模式，让可选的 Qwen-Audio-3 Native 最终处理再次识别完整录音。如果流式恢复失败、远程音频传输落后，或者已选择的 Native 最终处理失败且没有可用的流式结果，Voice Input 会使用已配置的本地 fallback。
4. 如果开始听写时聚焦的是 Pi 或 Codex，并且用户启用了 Session 术语，Voice Input 会读取最近最多五轮对话，在本地分别对用户消息和已完成的助手回复脱敏、分词，并为本次操作保留一份不可变快照。Audio3 Streaming 和 Native 按时间顺序接收保留 `user`／`assistant` 角色的词汇表消息，不发送对话原文。每轮的两种角色合计最多 400 个字符，包含换行符；程序从各角色按低频优先排列的候选词中交替选词。重连后的任务接收完全相同的上下文。Refine 只接收所有已选词汇合并并忽略大小写去重后的单一词汇表，不再按 96 条／1,500 字符再次截断。配置中的字符预算由各条消息的词表共享：先对每条已取得的完整消息脱敏、分词并按词频排序，再保留各自预算内的完整词条前缀，包含换行符；该预算不再截断原文。程序会在 Refine 前后将仅存在 ASCII 大小写或分隔符差异的高置信度技术词变体恢复为快照中的拼写。Adaptive 模式下，如果 Streaming 确实发送了 Session Context，并且正常完成且结果可用，程序不会仅因录音超过 30 秒而使用 Native 识别覆盖该结果；所有异常恢复条件和明确选择的 Always 模式保持不变。OpenAI-compatible LLM 对文本做轻量整理。Toggle off 时聚焦的窗口仍然决定 refinement 风格：Pi 和 Codex 使用紧凑的 Markdown，将明确的顺序转换为有序列表，将没有顺序的多项列举转换为无序列表，并使用单个换行符（不含空行）分隔不同部分；系统中已安装的原生即时通讯客户端（WeChat、飞书/Lark、Signal 和 Telegram Desktop）使用自然的聊天标点，保留具有表达作用的口语语气词，并去掉消息末尾的句号，同时保留问号、感叹号和有意使用的省略号；其他窗口继续采用轻度书面化的默认风格。Refinement 使用配置的 timeout（默认 15 秒，最多 30 秒）；预算达到 10 秒时，包含 coding agent 上下文的请求会为纯 transcript 清理重试预留 5 秒，最终失败时使用 Final ASR。
5. 所有文本都通过剪贴板粘贴，并在结束后自动恢复原剪贴板。原生 Wayland 投递会把临时 transcript 和恢复的内容都标记为敏感，使兼容的剪贴板管理器不会保存或重新排序这些内容。Wayland 使用 Hyprland 的 `sendshortcut` dispatcher 发送粘贴快捷键，XWayland 使用 `xdotool`；Voice Input 不再创建 `wtype` 字符 keymap。

Streaming、Native 或本地 ASR 确认没有 transcript 后，无语音 session 会直接回到 idle。音频采集、ASR、HUD、状态持久化和文本输出彼此隔离，缓慢的界面或剪贴板客户端不会阻塞识别。

## 快速安装

### 依赖

- 使用 Hyprland 与 Wayland 的 Arch Linux / Omarchy
- Rust toolchain、PipeWire（`pw-record`）和 `wl-clipboard` 2.3 或更高版本（用于敏感剪贴板标记）
- HUD 和 Settings 使用 [Quickshell](https://quickshell.org/)
- 安装时使用 Qt Shader Tools 6.7 或更高版本（Arch 软件包为 `qt6-shadertools`）编译 HUD 光晕；非标准 Qt 安装可通过 `QSB=/path/to/qsb` 指定工具
- 可选：本地 fallback 使用 `/usr/bin/voxtype`；XWayland 使用 `xclip` + `xdotool`

### 安装

```bash
git clone https://github.com/Saco93/voice-input.git
cd voice-input
make enable-service
```

如果要更新现有的源码安装版本，请运行：

```bash
git pull --ff-only && make enable-service
```

该命令会覆盖已安装的二进制文件、服务定义和内置桌面资产，但会保留用户配置和加密凭据。更新后，请重新打开 Settings、重新加载 Pi，并重新加载 Hyprland 配置。五轮上下文需要新版 Pi 扩展；重新加载 Pi 之前，Voice Input 会省略 Pi 上下文，不会改读可能属于非活动分支的 JSONL 文件末尾。如果你复制了 Waybar snippet，而不是引用已安装的 snippet，还需要把当前版本的 snippet 重新合并到 Waybar 配置中。

然后打开设置：

```bash
voice-input settings
```

Qwen-Audio-3 是默认的 ASR provider。首次配置时，请保留**业务空间专属**端点模式，选择**北京**或**新加坡**，并从 Alibaba 控制台复制真实的 **Workspace ID**，不要填写完整 URL。请填写与区域、业务空间匹配且具有所选模型权限的 Alibaba API key。Rust 后端会生成 Streaming、Native 和 Alibaba Qwen 文本整理所需的三个 API 地址，无需手动编辑 URL。请按需保留或关闭本地 fallback，并按需启用 LLM 或 Agent context。凭据仍通过标准的 systemd 用户 credential store 加密保存。

加载 Hyprland 快捷键：

```ini
source = ~/.local/share/voice-input/omarchy-hyprland-snippet.conf
```

默认控制：

```text
F8                 取消当前 dictation
F9                 开始/结束 dictation
F10                丢弃并重新开始正在录制的 dictation（idle 时忽略）
Ctrl+F9            打开或关闭转写历史
Super+Ctrl+Alt+…   移动或重置 HUD
```

对应的录音命令如下：

```bash
voice-input record toggle
voice-input record restart   # 丢弃并重新开始；idle 时忽略
voice-input record cancel
```

检查服务：

```bash
voice-input status
systemctl --user status voice-input.service voice-input-hud.service
```

Settings 的文本整理选项提供 **GPT OSS 120B（OpenRouter）**、**Qwen3.8 27B（阿里云北京）**和**自定义**。选择 Alibaba Qwen 预设后，`llm.endpoint_mode` 会设为 `alibaba-workspace`，并共用 Audio3 的区域、Workspace ID 和加密 Alibaba 凭据。Rust 后端会生成 OpenAI-compatible HTTP 基础地址，不会修改未生效的自定义 `api_base_url`。OpenRouter 使用独立的 `custom` 端点模式。选择自定义模型会保留当前端点模式；如需编辑独立 URL，请将端点模式切换为自定义。公开示例仍默认关闭 LLM，并使用 `endpoint_mode = "custom"`；现有配置会保留原模型、端点和凭据，直到用户明确选择其他预设或路由。

## 临时转写历史

按 **Ctrl+F9**，或运行 `voice-input history`，打开历史列表。如需自定义快捷键，修改 Hyprland 中执行 `voice-input history` 的绑定即可。使用鼠标选择记录、查看全文，再点击“粘贴”。列表始终不获取键盘焦点，文字会发送到那一刻当前聚焦的应用，不记录或恢复任何窗口或 tab。粘贴失败后，记录仍然保留，可以再次尝试。

每次完成非空转写后，程序会先保存记录，再尝试自动粘贴，无论粘贴是否成功都保留结果。历史只保存最终文本和完成时间，位于仅当前用户可访问的 `$XDG_RUNTIME_DIR/voice-input/history.json`。重启 Voice Input 服务不会清空历史；运行时目录被清理时，通常是退出登录或重启电脑时，历史随之清空。浏览记录不使用剪贴板；重新粘贴沿用现有的临时剪贴板写入和恢复流程，不会再次调用 ASR 或 LLM。`voice-input history list` 按时间倒序输出 JSON；`voice-input history paste <id>` 重新粘贴指定记录，但不删除记录。这些命令会暴露转写内容，不应用于支持诊断报告。

## 安全的支持诊断信息

提交支持报告时，请使用 `voice-input diagnostics [--format text|json]` 作为标准诊断输出。Schema 5 只提供当前 session 或最近完成的 session，并使用固定字段记录各阶段状态和失败类别、流式投递与结果的汇总耗时和计数（ready、partial、非空 partial、segment-final、音频包及已发送音频时长、队列延迟、finish、任务完成或失败以及 finalization）、有明确数量上限的 Audio3 时间戳汇总数据（包含时间戳的结果数、接受的计时单元数、因超过上限而截断的单元数、时间戳元数据被拒绝的结果数，以及最近一个事件报告的有效音频相对结束毫秒数）、Audio3 原生最终处理的模式/决定/原因，以及安全的配置摘要。如果一个普通结果的时间戳块包含任何无效标量、关系、`words` 结构或已处理单元，该结果最多使“时间戳元数据被拒绝的结果数”增加 1；仅发生截断时不会增加该计数。如果后续事件提供有效结束时间，诊断信息会直接覆盖此前的值，不假设不同事件之间单调递增。时间戳诊断信息不会包含句子 ID、计时单元文本或标点、transcript 或提供商消息。安全摘要说明 Audio3 的端点模式和区域、语言提示和 heartbeat 是否启用、解析预设后生效的最大句末静音时长和语义标点状态，以及动态词汇表的词条数量。它不会包含路由标识、端点或主机值、模型、key 或词条内容。提供商任务失败时，诊断信息可能包含一个可选且长度和字符范围受到严格限制的提供商错误标识符。完成后的摘要会保留到下一次录音开始，并在新录音开始时重置。输出不包含音频、凭据、端点、模型名称、提供商消息、窗口或应用信息、prompt context、tooltip、session 历史记录，也不包含正常的识别或整理后 transcript 文本。

请勿把 `voice-input status` 的输出粘贴到报告中，无论是否使用 `--extended`。状态输出用于本地 UI 集成，可能包含当前或最近一次 transcript 和 tooltip 文本。

## Qwen-Audio-3

Qwen-Audio-3 是默认的远程 provider，也是主要的识别路径。本地 CLI 仍可由用户明确选择，并且可以在远程识别失败后提供备用识别。请在 Settings 中配置加密的 Alibaba 凭据和 Audio3 选项。详细流程和选项参考请查看 Wiki 的[架构](https://github.com/Saco93/voice-input/wiki/Architecture.zh-CN)与[配置参考](https://github.com/Saco93/voice-input/wiki/Configuration.zh-CN)。

新配置的**端点模式**默认使用**业务空间专属**（`workspace`），默认区域为**北京**（`beijing`），`workspace_id` 初始为空，也可以选择**新加坡**（`singapore`）。这两个区域是 Voice Input 当前为 Audio3 提供的选项，不代表整个阿里云百炼只提供两个区域。填写控制台中的 Workspace ID 后，Rust 后端会根据区域和 ID 生成使用业务空间专属域名的流式 URL 和原生 URL。**区域路由**（`regional`）保留所选区域的旧版共享域名组合。**自定义**（`custom`）会原样使用已配置的流式 URL 和原生 URL，包括路径、端口和 query 字节。业务空间专属和区域路由模式均保留未生效的 `endpoint` 和 `native_endpoint` 字符串。

首次启动时，程序可以加载 Workspace ID 为空的模板，让用户打开 Settings 完成配置。保存正在使用的业务空间专属配置前，必须填写有效 ID；Settings 会拒绝无效 ID，以及误填到 ID 字段中的完整 URL。运行时缺少有效 ID 就不会向业务空间专属域名发送请求。使用该域名的 Alibaba 文本整理也遵循相同要求。

现有配置文件会保留原有路由，直到用户明确切换到业务空间专属模式并填写 ID。迁移过程会区分字段是否存在。未包含 `endpoint_mode` 的配置只有在两个旧 URL 与北京标准组合完全相同时，才会迁移到北京区域路由；只有在两个 URL 与新加坡标准组合完全相同时，才会迁移到新加坡区域路由。混合组合、非标准主机、回环端点、代理，以及带有自定义路径、端口或 query 的配置都会迁移到自定义模式，并逐字节保留两个 URL 字符串。明确配置的端点模式具有优先级；明确配置的区域也具有优先级，缺少区域字段时默认使用北京。程序还会保留处于非活动状态的原始 URL。

旧的 `alibaba-qwen-realtime` 选择会迁移为 Qwen-Audio-3。标准北京和新加坡实时端点会保留原区域；自定义路由会继续使用同一 origin，并在自定义模式下把流式路径从 `/realtime` 改为 `/inference`，同时在同一 origin 上推导 Native 路径，请在 Settings 中确认代理专用路径。普通配置写入不会丢弃明文 Alibaba key；打开 Settings 并保存一次即可将它迁移到加密凭据存储。

Alibaba API key 必须与所选区域和业务空间匹配，并具有所选模型的权限。更改区域或业务空间后，用户可能需要替换加密的 Alibaba 凭据。Voice Input 绝不会探测其他区域，也不会自动迁移 key。支持选择新加坡区域并不表示已经实现完整功能一致性；每个模型、控制项组合以及语言或词汇表场景仍需完成经过授权的在线验证。本次业务空间专属域名变更未进行真实 API 测试。

流式模型负责提供实时文本。用户启用 Session 术语，并且听写开始时聚焦的是经过验证的 Pi 或 Codex session 时，`run-task` 还会接收最近最多五轮的本地脱敏术语，保留用户和助手的角色，每轮最多 400 个字符；程序不会发送 `continue-task`。如果在发送 `finish-task` 前发生一次可恢复的传输中断，Voice Input 会创建新的 Audio3 task，使旧 task 的 transcript 失效，并且以 4 倍实时速度从头重放保留的 PCM，同时继续录音。保留的 PCM 必须包含完整前缀，其上限取配置的最大录音时长、300 秒和 10 MiB PCM 三者中的最小值；超过上限会停用重连，不会改为保留或重放不完整的前缀。第二次中断或发送 `finish-task` 后的中断会使用现有的 Native 或本地完整音频恢复。**语言提示**和**流式 heartbeat** 是两个相互独立的选用设置，默认均为关闭。启用语言提示后，程序会把现有语言选项发送给 Audio3：英语使用 `en`；简体中文和繁体中文使用 `zh,en`；日语使用 `ja,en`；韩语使用 `ko,en`。中文、日语和韩语的额外英语提示用于保留英语混合识别；关闭该开关会保留服务商的自动检测行为。启用流式 heartbeat 后，只要程序继续发送格式正确的音频帧，它就能使长时间静音的按键说话 session 保持连接。

**识别预设**默认使用**标准**。该预设保留现有行为：最大句末静音时长为 `800` 毫秒，语义标点和多阈值模式均关闭，并且不发送语音/噪声阈值。**低延迟听写**使用 `400` 毫秒并启用多阈值模式；**长篇语音**使用 `1300` 毫秒并启用语义标点。经过授权的单说话人评估确认服务端接受这两个映射；在插入了 250–2200 毫秒数字静音的测试矩阵中，两者都保留了静音前后的内容。声学语音边界仍取决于本地 RMS 裁剪。有限样本无法形成通用的准确率或延迟建议，因此标准预设仍为默认值。详见 [`docs/qwen-audio3-milestone2-evaluation.md`](docs/qwen-audio3-milestone2-evaluation.md)。**自定义**会显示全部原始控制项；语义标点与多阈值模式不能同时启用。可选的语音/噪声阈值必须是 `-1` 到 `1` 之间的有限数值；Alibaba 未公布默认值，因此省略该字段可以保留服务商行为。Settings 会显示自定义请求可能发送的每一个值。

用户可以配置可选的全局**动态词汇表**。程序只在配置不为空时，才会把词条发送给 Audio3 的流式请求和原生请求。Settings 会用每行一个 JSON 对象的方式显示所有将发送到远程服务的词条，例如 `{"term":"Voice Input","weight":5}`。权重可以是 `1`–`5` 或 `50`；本地验证会检查服务商规定的词条、重复项、数量和权重限制。常规支持诊断信息不会包含动态词条。

**原生最终处理**提供三种模式。默认的**仅流式识别**不会发送完整录音。**自适应**模式会在实时音频传输过载、后端或事件 worker 中断、流式识别为空/失败/降级、服务端未发送明确的 `Finished` 完成事件，或者录音通常达到 30 秒时运行原生识别。可用、未过载且明确完成的流式识别在短于 30 秒时会跳过原生识别；如果它确实发送了 Session Context，即使录音更长也同样会跳过。所有异常恢复条件仍然生效。**始终运行**是明确请求最高准确度的选项，会对每段未取消且非空的录音运行原生识别。旧配置中的 boolean 为 `true` 时会迁移到**始终运行**，为 `false` 时会迁移到**仅流式识别**。

运行原生识别时，程序会把本次完整录音发送给 `qwen-audio-3.0-asr-flash`，并在音频消息之前附带与 Streaming 相同的录音开始时词汇表消息（如果存在）。程序不会重新发送历史录音。成功的原生 transcript 优先级最高。如果原生服务返回无词结果，并且没有可用的流式 transcript，该结果具有最终效力；如果已有可用的流式 transcript，程序会保留它。原生请求失败或超时时，程序会保留可用的流式文本；仍无可用文本时，才会使用已配置的本地备用识别。取消操作不会启动原生识别。原生请求最多接受 10 MiB 的原始 WAV 音频。

开发者可以使用预先录制的 16 kHz、单声道、PCM16 WAV 分别测试两个 API。以下命令不会启动守护进程，也不会把识别文本输入其他应用：

```bash
voice-input asr stream-test --file sample.wav  # WebSocket 流式识别
voice-input asr test --file sample.wav         # 原生完整音频识别
```

两个命令都要求当前配置已经选择 Qwen-Audio-3。远程测试会把指定音频发送到解析后的业务空间专属地址、区域路由或完全按原值使用的自定义 Alibaba 端点，并且可能产生 API 费用。

## 主要能力

- Qwen-Audio-3 流式听写，支持混合语言提示和实时 partial transcript
- 与 ASR packet cadence 解耦的 62.5 FPS 中心对称 PCM 波形
- 一次受控的实时会话重建与完整缓冲音频重放；重建失败后使用完整音频进行最终恢复
- 根据目标窗口选择风格的 LLM refinement，包括 Pi/Codex 的结构化 Markdown 和所有已安装原生即时通讯客户端共用的口语化整理，并保留延迟限制和纯 transcript fallback
- Pi/Codex 术语上下文：进程验证、脱敏、截断与 prompt-injection 隔离
- Wayland/XWayland 统一使用剪贴板输入并自动恢复原内容；原生 Wayland payload 使用敏感剪贴板标记，避免进入兼容的历史记录管理器；不再通过 `wtype` 注入字符
- systemd 加密凭据：配置、argv、日志和 UI 中不保存密钥
- 跟随 Omarchy 主题、焦点显示器且不抢焦点的 Quickshell HUD，并在内部显示阶段和有效录音计时
- 内置采用 SIL Open Font License 的 Noto Sans SC 可变 UI 字体，同时保留 Qt 的系统字体 fallback
- 原生 Quickshell Settings，由 Rust 负责配置验证、持久化和加密凭据
- 明确使用 `/usr/bin/voxtype` 作为本地 fallback，不再与主程序同名混淆

## 文档

| 主题 | English | 简体中文 |
|---|---|---|
| 项目概览 | [Wiki Home](https://github.com/Saco93/voice-input/wiki) | [中文首页](https://github.com/Saco93/voice-input/wiki/Home.zh-CN) |
| 实现原理 | [Architecture](https://github.com/Saco93/voice-input/wiki/Architecture) | [实现原理](https://github.com/Saco93/voice-input/wiki/Architecture.zh-CN) |
| 安装 | [Installation](https://github.com/Saco93/voice-input/wiki/Installation) | [安装指南](https://github.com/Saco93/voice-input/wiki/Installation.zh-CN) |
| 配置 | [Configuration](https://github.com/Saco93/voice-input/wiki/Configuration) | [配置参考](https://github.com/Saco93/voice-input/wiki/Configuration.zh-CN) |
| Agent 上下文 | [Agent Context](https://github.com/Saco93/voice-input/wiki/Agent-Context) | [Agent 上下文](https://github.com/Saco93/voice-input/wiki/Agent-Context.zh-CN) |
| 桌面集成 | [Desktop Integration](https://github.com/Saco93/voice-input/wiki/Desktop-Integration) | [桌面集成](https://github.com/Saco93/voice-input/wiki/Desktop-Integration.zh-CN) |
| 安全与隐私 | [Security and Privacy](https://github.com/Saco93/voice-input/wiki/Security-and-Privacy) | [安全与隐私](https://github.com/Saco93/voice-input/wiki/Security-and-Privacy.zh-CN) |
| 故障排查 | [Troubleshooting](https://github.com/Saco93/voice-input/wiki/Troubleshooting) | [故障排查](https://github.com/Saco93/voice-input/wiki/Troubleshooting.zh-CN) |
| 开发指南 | [Development](https://github.com/Saco93/voice-input/wiki/Development) | [开发指南](https://github.com/Saco93/voice-input/wiki/Development.zh-CN) |
| 开发与贡献 | [Contributing](CONTRIBUTING.md) | [贡献指南](CONTRIBUTING.zh-CN.md) |

## 隐私

远程 Qwen-Audio-3 识别会把音频发送到所选的业务空间专属地址、区域路由或完全按原值使用的自定义 Alibaba 端点。LLM refinement 会把 transcript 和粗粒度的目标风格（coding agent 结构化 Markdown、`instant-messaging` 或默认风格）通过 system prompt 发送到配置的 provider。只有在用户明确启用 Session 术语时，Voice Input 才会捕获听写开始时聚焦的 Pi 或 Codex session 中最近最多五轮的用户与助手消息。Pi 扩展发布活动分支的对话；Codex 将用户消息与最终回复配对，并处理对话回退事件。尚未获得助手回复的用户消息会保留；工具输出、思考内容和非最终助手消息会被排除。程序在本地对每条已取得的完整消息脱敏、使用 Jieba 分词、去重并按词频排序，然后在共享预算内按完整词条截断词表。Audio3 Streaming 和 Native 接收同一快照中保留角色且限制长度的词汇表消息；Refine 只接收合并去重后的词汇表。这些请求都不会包含对话原文、频次数据、窗口标题、进程 ID 或原始桌面元数据。公开示例配置默认关闭远程 refinement 和 Session 术语。Voice Input 不收集遥测或分析数据。

## 项目状态

Voice Input 针对作者的 Omarchy 工作流进行了优化，但 ASR 与 OpenAI-compatible refinement 都采用可替换 adapter。欢迎贡献和改进跨发行版兼容性。

这是一个独立社区项目，与 Omarchy、Alibaba、OpenAI、OpenRouter、Pi、Codex 或 Voxtype 没有官方隶属或背书关系。

## License

[MIT](LICENSE) © 2026 Saco Song
