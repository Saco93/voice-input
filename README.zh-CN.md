# Voice Input

> 面向 Omarchy、Hyprland 与 Wayland 的低延迟、Agent-aware 语音输入服务。

[![CI](https://github.com/Saco93/voice-input/actions/workflows/ci.yml/badge.svg)](https://github.com/Saco93/voice-input/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Rust 2024](https://img.shields.io/badge/Rust-2024-orange.svg)](https://www.rust-lang.org/)
[![Wayland](https://img.shields.io/badge/Wayland-native-6b7280.svg)](https://wayland.freedesktop.org/)

[English](README.md) · **简体中文** · [Documentation](https://github.com/Saco93/voice-input/wiki) · [中文文档](https://github.com/Saco93/voice-input/wiki/Home.zh-CN)

Voice Input 是一个常驻听写服务，使用 Qwen Message 实时转写并内置文本整理，在原生动态 HUD 上显示结果，还可使用听写开始时聚焦的 Pi 或 Codex 会话中的术语。独立 Local CLI 识别仍可使用，并可选用 LLM 整理。

Android 版使用系统输入法面板进行听写。构建 APK、安装和配置模型的方法见 [Android 使用说明](android/README.md)。

## 实现原理

### Qwen Message

Message 是唯一的 Qwen 识别路径，默认模型为 `qwen-audio-3.1-asr-flash-message`。程序通过 WebSocket 发送 16 kHz 单声道 PCM16，在同一任务中接收中间预览和整理后的逐句终稿。停录且任务成功完成后，程序仅按 `sentence_id` 顺序拼接终稿，再在本地处理术语拼写、简繁转换和聊天标点。预览不会被粘贴，没有终稿就不粘贴。失败时不会降级到其他模型、Native 识别、独立 LLM 或 Local CLI。

```mermaid
flowchart LR
    Mic[麦克风<br/>16 kHz 单声道 PCM16] --> Message[Qwen Message WebSocket<br/>识别与内置整理]
    Message -. 中间预览 .-> HUD[Quickshell HUD]
    Message --> Final[任务完成<br/>按 sentence_id 拼接终稿]
    Final --> Text[本地术语处理<br/>简繁转换与聊天标点]
    Text --> Out[Wayland / XWayland 输出]
    Agent[开始时聚焦的 Pi / Codex] -. 术语快照 .-> Message
```

1. 常驻 PipeWire capture service 保留一小段 pre-roll，避免快捷键按下后最开始的语音被截掉。录音达到配置的时长上限后会自动停止并进入最终处理；默认上限为五分钟。
2. Qwen Message 通过容量受限的非阻塞 queue 和公平的双向 WebSocket 处理，把中间文本发送到 HUD。如果在发送 `finish-task` 前发生一次可恢复的传输中断，worker 会创建一个新任务，并从头重放保留的全部原始 PCM packet，同时继续录音。
3. 停录后，Voice Input 发送 `finish-task`，等任务成功完成后才按 `sentence_id` 拼接终稿。缺少终稿时不会用中间文本代替。该路径没有独立 Native 处理、LLM 整理或本地备用识别。
4. 如果开始听写时聚焦的是 Pi 或 Codex，并且用户启用了会话术语，Voice Input 会读取最近最多五轮对话，为本次操作保留一份不可变快照。程序在本地分别对每条完整用户消息和已完成的助手回复脱敏、分词、去重，并按低频优先排序。Message 按时间顺序接收保留 `user`／`assistant` 角色、以换行分隔的词表消息，不发送对话原文。程序从两种角色的候选词中交替选词，每轮合计最多 400 个字符，包含换行符；只保留完整词条，不按该预算截断原文。重连后的任务接收完全相同的上下文。本地处理会将仅存在 ASCII 大小写或分隔符差异的高置信度技术词变体恢复为快照中的拼写，并完成简繁转换。如果停录时聚焦的是已安装的原生即时通讯客户端（WeChat、飞书/Lark、Signal 和 Telegram Desktop），本地聊天标点处理会去掉末尾句号，同时保留问号、感叹号和有意使用的省略号。
5. 所有文本都通过剪贴板粘贴，并在结束后自动恢复原剪贴板。原生 Wayland 投递会把临时 transcript 和恢复的内容都标记为敏感，使兼容的剪贴板管理器不会保存或重新排序这些内容。Wayland 使用 Hyprland 的 `sendshortcut` dispatcher 发送粘贴快捷键，XWayland 使用 `xdotool`；Voice Input 不再创建 `wtype` 字符 keymap。

Message 任务完成但没有终稿时会回到空闲状态，不执行粘贴；独立 Local CLI 确认没有转写文本时也会回到空闲状态。音频采集、ASR、HUD、状态持久化和文本输出彼此隔离，缓慢的界面或剪贴板客户端不会阻塞识别。

## 快速安装

### 依赖

- 使用 Hyprland 与 Wayland 的 Arch Linux / Omarchy
- Rust toolchain、PipeWire（`pw-record`）和 `wl-clipboard` 2.3 或更高版本（用于敏感剪贴板标记）
- HUD 和 Settings 使用 [Quickshell](https://quickshell.org/)
- 安装时使用 Qt Shader Tools 6.7 或更高版本（Arch 软件包为 `qt6-shadertools`）编译 HUD 光晕；非标准 Qt 安装可通过 `QSB=/path/to/qsb` 指定工具
- 可选：独立 Local CLI 识别使用 `/usr/bin/voxtype`；XWayland 使用 `xclip` + `xdotool`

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

Qwen-Audio-3 是默认的 ASR provider，仅使用 Message 路径。首次配置时，请保留**业务空间专属**端点模式，选择**北京**或**新加坡**，并从 Alibaba 控制台复制真实的 **Workspace ID**，不要填写完整 URL。请填写与区域、业务空间匹配且具有 Message 模型权限的 Alibaba API key。Rust 后端会生成 Message WebSocket 地址，无需手动编辑 URL。会话术语和动态词表可按需启用；Message 内置文本整理，不调用独立 LLM 或本地备用识别。如需独立本地识别，请明确选择 **Local CLI**，该模式可选用 LLM 整理。凭据仍通过标准的 systemd 用户 credential store 加密保存。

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

仅在使用独立 **Local CLI** 时，Settings 的文本整理选项提供 **GPT OSS 120B（OpenRouter）**、**Qwen3.8 27B（阿里云北京）**和**自定义**。选择 Alibaba Qwen 预设后，`llm.endpoint_mode` 会设为 `alibaba-workspace`，并共用 Audio3 的区域、Workspace ID 和加密 Alibaba 凭据。Rust 后端会生成 OpenAI-compatible HTTP 基础地址，不会修改未生效的自定义 `api_base_url`。OpenRouter 使用独立的 `custom` 端点模式。选择自定义模型会保留当前端点模式；如需编辑独立 URL，请将端点模式切换为自定义。公开示例仍默认关闭 LLM，并使用 `endpoint_mode = "custom"`；现有 LLM 配置会保留原模型、端点和凭据，直到用户明确选择其他预设或路由。

Local CLI 的可选 LLM 根据停录时聚焦的窗口选择整理风格：Pi/Codex 使用紧凑的 Markdown，将明确顺序转为有序列表、无序列举转为项目列表，并用单个换行分隔，不插入空行；已安装的原生即时通讯客户端使用自然聊天标点，保留有表达作用的语气词，去掉末尾句号，同时保留问号、感叹号和有意使用的省略号；其他窗口采用轻度书面化风格。已启用的会话术语会合并并忽略大小写去重，不再按 96 条／1,500 字符截断；本地术语拼写处理在整理前后执行。超时默认为 15 秒，最多 30 秒；带上下文且预算至少 10 秒的请求会预留 5 秒用于纯转写文本重试，最终失败时保留 ASR 文本。Message 不执行这些独立 LLM 步骤。

## 临时转写历史

按 **Ctrl+F9**，或运行 `voice-input history`，打开历史列表。如需自定义快捷键，修改 Hyprland 中执行 `voice-input history` 的绑定即可。使用鼠标选择记录、查看全文，再点击“粘贴”。列表始终不获取键盘焦点，文字会发送到那一刻当前聚焦的应用，不记录或恢复任何窗口或 tab。粘贴失败后，记录仍然保留，可以再次尝试。

每次完成非空转写后，程序会先保存记录，再尝试自动粘贴，无论粘贴是否成功都保留结果。历史只保存最终文本和完成时间，位于仅当前用户可访问的 `$XDG_RUNTIME_DIR/voice-input/history.json`。重启 Voice Input 服务不会清空历史；运行时目录被清理时，通常是退出登录或重启电脑时，历史随之清空。浏览记录不使用剪贴板；重新粘贴沿用现有的临时剪贴板写入和恢复流程，不会再次调用 ASR 或 LLM。`voice-input history list` 按时间倒序输出 JSON；`voice-input history paste <id>` 重新粘贴指定记录，但不删除记录。这些命令会暴露转写内容，不应用于支持诊断报告。

## 安全的支持诊断信息

提交支持报告时，请使用 `voice-input diagnostics [--format text|json]` 作为标准诊断输出。Schema 5 只提供当前 session 或最近完成的 session，并使用固定字段记录各阶段状态和失败类别、流式投递与结果的汇总耗时和计数（ready、partial、非空 partial、segment-final、音频包及已发送音频时长、队列延迟、finish、任务完成或失败以及 finalization）、有明确数量上限的 Audio3 时间戳汇总数据（包含时间戳的结果数、接受的计时单元数、因超过上限而截断的单元数、时间戳元数据被拒绝的结果数，以及最近一个事件报告的有效音频相对结束毫秒数）、Audio3 原生最终处理的模式/决定/原因，以及安全的配置摘要。Schema 5 保留这些原诊断字段；Message 的旧 Native、独立 LLM 和本地备用识别阶段始终关闭，语义标点状态也始终为关闭。如果一个普通结果的时间戳块包含任何无效标量、关系、`words` 结构或已处理单元，该结果最多使“时间戳元数据被拒绝的结果数”增加 1；仅发生截断时不会增加该计数。如果后续事件提供有效结束时间，诊断信息会直接覆盖此前的值，不假设不同事件之间单调递增。时间戳诊断信息不会包含句子 ID、计时单元文本或标点、transcript 或提供商消息。安全摘要说明 Audio3 的端点模式和区域、语言提示和 heartbeat 是否启用、解析预设后生效的最大句末静音时长和语义标点状态，以及动态词汇表的词条数量。它不会包含路由标识、端点或主机值、模型、key 或词条内容。提供商任务失败时，诊断信息可能包含一个可选且长度和字符范围受到严格限制的提供商错误标识符。完成后的摘要会保留到下一次录音开始，并在新录音开始时重置。输出不包含音频、凭据、端点、模型名称、提供商消息、窗口或应用信息、prompt context、tooltip、session 历史记录，也不包含正常的识别或整理后 transcript 文本。

请勿把 `voice-input status` 的输出粘贴到报告中，无论是否使用 `--extended`。状态输出用于本地 UI 集成，可能包含当前或最近一次 transcript 和 tooltip 文本。

## Qwen-Audio-3

Qwen-Audio-3 是默认的远程 provider，Message 是其唯一识别路径。Local CLI 仍是需要明确选择的独立 provider，可选用 LLM 整理；它不属于 Message，也不会在远程识别失败时自动启用。请在 Settings 中配置加密的 Alibaba 凭据和 Audio3 选项。详细流程和选项参考请查看 Wiki 的[架构](https://github.com/Saco93/voice-input/wiki/Architecture.zh-CN)与[配置参考](https://github.com/Saco93/voice-input/wiki/Configuration.zh-CN)。

新配置的**端点模式**默认使用**业务空间专属**（`workspace`），默认区域为**北京**（`beijing`），`workspace_id` 初始为空，也可以选择**新加坡**（`singapore`）。这两个区域是 Voice Input 当前为 Audio3 提供的选项，不代表整个阿里云百炼只提供两个区域。填写控制台中的 Workspace ID 后，Rust 后端会根据区域和 ID 生成业务空间专属的 Message WebSocket URL。**区域路由**（`regional`）使用所选区域的共享域名 WebSocket 路由。**自定义**（`custom`）原样使用配置中的 `endpoint`，包括路径、端口和 query 字节。业务空间专属和区域路由模式均保留未生效的自定义 `endpoint`；Message 不使用 Native 端点。

首次启动时，程序可以加载 Workspace ID 为空的模板，让用户打开 Settings 完成配置。保存正在使用的业务空间专属配置前，必须填写有效 ID；Settings 会拒绝无效 ID，以及误填到 ID 字段中的完整 URL。运行时缺少有效 ID 就不会向业务空间专属域名发送请求。使用该域名的 Alibaba 文本整理也遵循相同要求。

读取配置时，旧模型 ID `qwen-audio-3.0-asr-flash-streaming` 和 `qwen-audio-3.0-asr-flash` 会自动迁移为 `qwen-audio-3.1-asr-flash-message`。自定义 Message 模型 ID、路由、凭据、词表和会话术语设置均保留。下一次正常保存会移除旧 Audio3 `native_*` 字段（包括 `native_endpoint`）、`semantic_punctuation_enabled`、`multi_threshold_mode_enabled` 和 `asr.fallback_to_local`。

移除废弃字段前，路由迁移仍使用旧 `endpoint`／`native_endpoint` 组合判定路由。缺少 `endpoint_mode` 时，只有与北京或新加坡标准组合完全一致的两个 URL 才会选择对应区域路由。混合组合、非标准主机、回环端点、代理，以及自定义路径、端口或 query 均选择自定义模式，并逐字节保留 Message 使用的 `endpoint`。明确配置的端点模式具有优先级；已配置的区域保持不变，缺少区域字段时默认使用北京。除非用户明确选择业务空间专属模式并填写 ID，否则现有路由不会自动切换。

旧的 `alibaba-qwen-realtime` 选择会迁移为 Qwen-Audio-3 Message。标准北京和新加坡实时端点会保留原区域；自定义路由会继续使用同一 origin，并在自定义模式下把 WebSocket 路径从 `/realtime` 改为 `/inference`，请在 Settings 中确认代理专用路径。普通配置写入不会丢弃明文 Alibaba key；打开 Settings 并保存一次即可将它迁移到加密凭据存储。

Alibaba API key 必须与所选区域和业务空间匹配，并具有所选模型的权限。更改区域或业务空间后，用户可能需要替换加密的 Alibaba 凭据。Voice Input 绝不会探测其他区域，也不会自动迁移 key。支持选择新加坡区域并不表示已经实现完整功能一致性；每个模型、控制项组合以及语言或词汇表场景仍需完成经过授权的在线验证。本次业务空间专属域名变更未进行真实 API 测试。

### Message 流式识别

Message 支持会话术语、动态词表、语言提示、心跳和一次重连。识别与内置整理共用一个传输 16 kHz 单声道 PCM16 的 WebSocket 任务。用户启用 Session 术语，并且听写开始时聚焦的是经过验证的 Pi 或 Codex session 时，`run-task` 还会接收最近最多五轮的本地脱敏术语，保留用户和助手的角色，每轮最多 400 个字符；程序不会发送 `continue-task`。如果在发送 `finish-task` 前发生一次可恢复的传输中断，Voice Input 会创建新的 Audio3 task，使旧 task 的 transcript 失效，并且以 4 倍实时速度从头重放保留的 PCM，同时继续录音。保留的 PCM 必须包含完整前缀，其上限取配置的最大录音时长、300 秒和 10 MiB PCM 三者中的最小值；超过上限会停用重连，不会改为保留或重放不完整的前缀。第二次中断或发送 `finish-task` 后的中断会使任务失败，不会调用 Native、独立 LLM 或本地识别恢复。**语言提示**和**流式 heartbeat** 是两个相互独立的选用设置，默认均为关闭。启用语言提示后，程序会把现有语言选项发送给 Audio3：英语使用 `en`；简体中文和繁体中文使用 `zh,en`；日语使用 `ja,en`；韩语使用 `ko,en`。中文、日语和韩语的额外英语提示用于保留英语混合识别；关闭该开关会保留服务商的自动检测行为。启用流式 heartbeat 后，只要程序继续发送格式正确的音频帧，它就能使长时间静音的按键说话 session 保持连接。

**识别预设**仅调整最大句末静音时长：**标准**（默认）使用 `800` 毫秒，**低延迟听写**使用 `400` 毫秒，**长篇语音**使用 `1300` 毫秒。这三个预设不会启用语义标点或多阈值模式，也不发送语音/噪声阈值。**自定义**可设置静音时长，并可选填 `-1` 到 `1` 之间的有限语音/噪声阈值；Alibaba 未公布默认值，因此省略该字段可以保留服务商行为。Settings 会显示自定义请求可能发送的每一个值。

用户可以配置可选的全局**动态词汇表**。程序只在配置不为空时，才会把词条发送给 Message 请求。Settings 会用每行一个 JSON 对象的方式显示所有将发送到远程服务的词条，例如 `{"term":"Voice Input","weight":5}`。权重可以是 `1`–`5` 或 `50`；本地验证会检查服务商规定的词条、重复项、数量和权重限制。常规支持诊断信息不会包含动态词条。

### 用录音测试所选模型

请使用 16 kHz、单声道、PCM16 WAV。以下命令不会启动守护进程，也不会把识别文本输入其他应用：

```bash
voice-input asr stream-test --file sample.wav  # Message WebSocket 任务
voice-input asr test --file sample.wav         # 同一 Message WebSocket 路径
```

两个命令都要求当前配置已经选择 Qwen-Audio-3。远程测试会把指定音频发送到解析后的业务空间专属地址、区域路由或完全按原值使用的自定义 Alibaba 端点，并且可能产生 API 费用。

## 主要能力

- Qwen Message 听写，支持混合语言提示、中间预览和内置整理；任务完成后仅粘贴逐句终稿
- 与 ASR packet cadence 解耦的 62.5 FPS 中心对称 PCM 波形
- 发送 `finish-task` 前可重连一次并重放完整缓冲音频；失败不切换模型或本地识别
- 保留本地术语、简繁转换和聊天标点处理；仅独立 Local CLI 可选用按目标窗口调整风格的 LLM，支持 Pi/Codex Markdown、聊天风格、延迟限制和纯转写文本重试
- Pi/Codex 术语上下文：进程验证、脱敏、截断与 prompt-injection 隔离
- Wayland/XWayland 统一使用剪贴板输入并自动恢复原内容；原生 Wayland payload 使用敏感剪贴板标记，避免进入兼容的历史记录管理器；不再通过 `wtype` 注入字符
- systemd 加密凭据：配置、argv、日志和 UI 中不保存密钥
- 跟随 Omarchy 主题、焦点显示器且不抢焦点的 Quickshell HUD，并在内部显示阶段和有效录音计时
- 内置采用 SIL Open Font License 的 Noto Sans SC 可变 UI 字体，同时保留 Qt 的系统字体 fallback
- 原生 Quickshell Settings，由 Rust 负责配置验证、持久化和加密凭据
- 独立 Local CLI provider 明确使用 `/usr/bin/voxtype`，不再与主程序同名混淆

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

Qwen Message 会将 16 kHz 单声道 PCM16 音频发送到所选的业务空间专属地址、区域路由或完全按原值使用的自定义 Alibaba WebSocket 端点。识别和整理在同一任务中完成；Message 不发送独立 Native 或 LLM 请求，也不会调用本地备用识别。Local CLI 是独立路径；其可选 LLM 整理会把转写文本和粗粒度的目标风格（coding agent 结构化 Markdown、`instant-messaging` 或默认风格）通过 system prompt 发送到配置的 provider。

只有明确启用会话术语时，Voice Input 才会捕获听写开始时聚焦的 Pi 或 Codex session 中最近最多五轮的用户与助手消息。Pi 扩展发布活动分支的对话；Codex 将用户消息与最终回复配对，并处理对话回退事件。尚未获得助手回复的用户消息会保留；工具输出、思考内容和非最终助手消息会被排除。程序在本地对每条完整消息脱敏、使用 Jieba 分词、去重，并按低频优先排序；每轮合计最多选取 400 个字符，包含换行符，只保留完整词条。Message 接收同一快照中保留角色且限制长度的词表消息；Local CLI 的可选 LLM 仅使用合并去重后的词表作为会话上下文。这些请求都不会包含对话原文、频次数据、窗口标题、进程 ID 或原始桌面元数据。公开示例默认关闭独立 LLM 和会话术语，不影响 Message 的内置整理。Voice Input 不收集遥测或分析数据。

## 项目状态

Voice Input 针对作者的 Omarchy 工作流进行了优化，但 ASR 与 OpenAI-compatible refinement 都采用可替换 adapter。欢迎贡献和改进跨发行版兼容性。

这是一个独立社区项目，与 Omarchy、Alibaba、OpenAI、OpenRouter、Pi、Codex 或 Voxtype 没有官方隶属或背书关系。

## License

[MIT](LICENSE) © 2026 Saco Song
