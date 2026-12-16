# Voice Input

> Low-latency, agent-aware voice dictation for Omarchy, Hyprland, and Wayland.

[![CI](https://github.com/Saco93/voice-input/actions/workflows/ci.yml/badge.svg)](https://github.com/Saco93/voice-input/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Rust 2024](https://img.shields.io/badge/Rust-2024-orange.svg)](https://www.rust-lang.org/)
[![Wayland](https://img.shields.io/badge/Wayland-native-6b7280.svg)](https://wayland.freedesktop.org/)

**English** · [简体中文](README.zh-CN.md) · [Documentation](https://github.com/Saco93/voice-input/wiki) · [中文文档](https://github.com/Saco93/voice-input/wiki/Home.zh-CN)

Voice Input is a resident dictation service using Qwen Message for live transcription and built-in cleanup, with a native animated HUD and optional terminology from the Pi or Codex session focused when dictation starts. Standalone Local CLI recognition remains available with optional LLM refinement.

For the Android input method, see the [Android build and setup guide](android/README.md).

## How it works

### Qwen Message

Message is the only Qwen recognition path, using `qwen-audio-3.1-asr-flash-message` by default. It sends 16 kHz mono PCM16 over WebSocket and returns intermediate previews and polished sentences in the same task. After recording stops and the task completes successfully, Voice Input joins only final sentences in `sentence_id` order, then applies local terminology, Chinese script conversion, and chat punctuation rules. Previews are never pasted; without final text, nothing is pasted. Failures never fall back to another model, Native recognition, a separate LLM, or Local CLI.

```mermaid
flowchart LR
    Mic[Microphone<br/>16 kHz mono PCM16] --> Message[Qwen Message WebSocket<br/>Recognition and built-in cleanup]
    Message -. intermediate previews .-> HUD[Quickshell HUD]
    Message --> Final[Task completed<br/>Final sentences by sentence_id]
    Final --> Text[Local terminology<br/>Chinese script and chat punctuation]
    Text --> Out[Wayland / XWayland output]
    Agent[Pi / Codex focused at start] -. terminology snapshot .-> Message
```

1. A persistent PipeWire capture service keeps a short pre-roll buffer, so speech immediately after the hotkey is not lost. Sessions stop and finalize automatically at the configured duration limit (five minutes by default).
2. Qwen Message sends partial text to the HUD through a bounded, nonblocking queue and fair bidirectional WebSocket processing. After one recoverable transport interruption before `finish-task`, the worker creates one replacement task and replays every retained raw PCM packet from the beginning while recording continues.
3. On toggle-off, Voice Input sends `finish-task` and waits for successful task completion before assembling final sentences by `sentence_id`. Intermediate text cannot substitute for a missing final transcript. There is no separate Native pass, LLM cleanup, or local fallback in this path.
4. If Pi or Codex is focused when dictation starts and session terminology is enabled, Voice Input captures up to five recent conversation turns and retains one immutable snapshot. Each complete user and completed assistant message is locally redacted, segmented, deduplicated, and ranked low-frequency-first. Message receives chronological `user`/`assistant` messages containing newline-separated terminology, never the original dialogue. Selection alternates between both roles' candidates within a shared 400-character budget per turn, including newlines, retaining only complete terms without truncating source messages. A reconnect replacement receives the identical context. Local processing restores high-confidence technical variants differing only in ASCII case or separators to the snapshot spelling and applies Chinese script conversion. For installed native messaging clients (WeChat, Feishu/Lark, Signal, and Telegram Desktop) focused at toggle-off, local chat punctuation removes a final full stop while retaining question marks, exclamation marks, and intentional ellipses.
5. All text is delivered through clipboard paste with automatic restoration. Native Wayland delivery marks both the transient transcript and restored content as sensitive so compatible clipboard managers do not retain or reorder them. Wayland paste shortcuts use Hyprland's `sendshortcut` dispatcher, while XWayland uses `xdotool`; Voice Input never creates a `wtype` character keymap.

Message tasks that complete without final text return to idle without pasting; standalone Local CLI sessions likewise return to idle when no transcript exists. Audio capture, ASR, HUD rendering, persistence, and output are isolated so a slow visual or clipboard client cannot block recognition.

## Quick setup

### Requirements

- Arch Linux / Omarchy with Hyprland and Wayland
- Rust toolchain, PipeWire (`pw-record`), and `wl-clipboard` 2.3 or newer (for sensitive clipboard hints)
- [Quickshell](https://quickshell.org/) for the HUD and Settings
- Qt Shader Tools 6.7 or newer (`qt6-shadertools` on Arch) to compile the HUD halo during installation; set `QSB=/path/to/qsb` for a nonstandard Qt installation
- Optional: `/usr/bin/voxtype` for standalone Local CLI recognition; `xclip` + `xdotool` for XWayland

### Install

```bash
git clone https://github.com/Saco93/voice-input.git
cd voice-input
make enable-service
```

To update an existing source installation:

```bash
git pull --ff-only && make enable-service
```

This overwrites the installed binary, service definitions, and bundled desktop assets while preserving your user configuration and encrypted credentials. After an update, reopen Settings, reload Pi, and reload Hyprland. The five-turn context requires the updated Pi extension: until Pi is reloaded, Voice Input omits Pi context rather than reading a potentially inactive JSONL branch. If you copied a Waybar snippet instead of referencing the installed snippet, merge the current snippet into your Waybar configuration again.

Then open Settings:

```bash
voice-input settings
```

Qwen-Audio-3 is the default ASR provider and uses Message only. For a new setup, keep **Workspace** endpoint mode, select **Beijing** or **Singapore**, and copy your real **Workspace ID** from the Alibaba console; do not paste a full URL. Add an Alibaba API key authorized for that region, workspace, and the Message model. The Rust backend derives the Message WebSocket address, so no URL editing is needed. Session terminology and dynamic vocabulary are optional; cleanup is built into Message, with no separate LLM or local fallback. Select **Local CLI** explicitly for independent local recognition with optional LLM refinement. Credentials remain encrypted through the standard per-user systemd credential store.

Add the generated Hyprland bindings:

```ini
source = ~/.local/share/voice-input/omarchy-hyprland-snippet.conf
```

The default controls are:

```text
F8                 Cancel the current dictation
F9                 Toggle dictation
F10                Discard and restart active dictation (ignored while idle)
Ctrl+F9            Open/close transcription history
Super+Ctrl+Alt+…   Move/reset the HUD
```

The corresponding recording commands are:

```bash
voice-input record toggle
voice-input record restart   # discard and restart; ignored while idle
voice-input record cancel
```

Verify the service:

```bash
voice-input status
systemctl --user status voice-input.service voice-input-hud.service
```

For standalone **Local CLI** only, Settings → **Refinement** offers **GPT OSS 120B (OpenRouter)**, **Qwen3.8 27B (Alibaba Beijing)**, and **Custom** model choices. The Alibaba Qwen preset sets `llm.endpoint_mode = "alibaba-workspace"` and uses Audio3's region, Workspace ID, and encrypted Alibaba credential. The Rust backend derives its OpenAI-compatible HTTP base without modifying the dormant custom `api_base_url`. OpenRouter uses the independent `custom` endpoint mode. Selecting a Custom model preserves the current endpoint mode; choose Custom endpoint mode to edit an independent URL. LLM remains disabled with `endpoint_mode = "custom"` in the public example. The Reasoning level selector offers Off/Low/Medium/XHigh for Qwen and Low/Medium/High for GPT OSS; GPT OSS requires reasoning. Existing configurations retain Qwen Off and GPT OSS Medium. Unknown custom models use their provider default. Custom retains editable model, endpoint, and credential selection. **Test LLM** tests the draft without saving; **Save** applies the selection. Existing LLM configurations retain their current model, endpoint, and credential until a different preset or route is explicitly selected.

Local CLI's optional LLM uses the window focused at toggle-off to select its style: Pi/Codex receive compact Markdown with ordered sequences, unordered bullet lists, and single newlines without blank lines; installed native messaging clients receive conversational punctuation, meaningful spoken particles, and no final full stop, while retaining question marks, exclamation marks, and intentional ellipses; other destinations use lightly formal cleanup. Enabled session terminology is merged into a case-insensitively deduplicated list without another 96-term/1,500-character limit, with local spelling normalization before and after refinement. The timeout defaults to 15 seconds and is capped at 30; contextual requests with at least 10 seconds reserve five seconds for a transcript-only retry, then retain the ASR transcript on failure. None of these separate LLM steps runs for Message.

## Temporary transcription history

Press **Ctrl+F9**, or run `voice-input history`, to open the history panel. To customize the shortcut, edit the Hyprland binding that runs `voice-input history`. Select a record with the mouse, review its full text, and click **Paste**. The panel never takes keyboard focus: delivery uses the application focused at that moment, without remembering or restoring any window or tab. A failed paste keeps the record available for another attempt.

Every nonempty completed transcription is saved before automatic paste, independently of paste success. Only final text and completion time are retained, in the private `$XDG_RUNTIME_DIR/voice-input/history.json` file. History survives a Voice Input service restart, but is removed with the runtime directory, normally at logout or reboot. Browsing history does not touch the clipboard; replay uses the existing temporary clipboard paste and restoration. No additional ASR or LLM request is made. `voice-input history list` prints newest-first JSON; `voice-input history paste <id>` replays one entry without deleting it. These commands expose transcript text and are not support-diagnostics output.

## Safe support diagnostics

Use `voice-input diagnostics [--format text|json]` as the canonical output for support reports. Schema 5 contains a safe summary of the current configuration and, when available, one active or most recently completed session. The session summary uses bounded stage statuses and failure categories; aggregate streaming delivery/result timings and counts (ready, partial, nonempty partial, segment-final, audio packets and sent duration, queue delays, finish, task completion/failure, and finalization); bounded Audio3 timestamp aggregates (timestamp-bearing results, accepted timed units, truncated units, results with rejected timestamp metadata, and the latest event-reported valid numeric audio-relative end in milliseconds); and the Audio3 native-pass mode/decision/reason. Schema 5 retains these existing diagnostic fields; for Message, the legacy Native, separate LLM, and local-fallback stages always remain disabled, and semantic punctuation is always off. Each normal result contributes at most one rejected-timestamp-metadata count when its timestamp block contains any invalid scalar, relationship, words shape, or processed unit; truncation alone contributes zero. The latest valid end is overwritten by a later event that supplies one, with no cross-event monotonicity assumption. Timestamp diagnostics never include sentence IDs, timed-unit text or punctuation, transcripts, or provider messages. The safe summary reports the Audio3 endpoint mode and region, whether language hints and heartbeat are enabled, the effective maximum sentence silence and semantic-punctuation state after preset resolution, and the dynamic-vocabulary entry count. It never includes route identifiers, endpoint/host values, model, key, or vocabulary terms. A failed provider task may include an optional strictly bounded provider error identifier. That session summary remains available after completion and is reset when the next recording starts. It contains no audio, credentials, endpoints, model names, provider messages, window/application data, prompt context, tooltips, session history, or normal recognized/refined transcript text.

Do not paste `voice-input status` output into reports, with or without `--extended`. Status output is intended for local UI integration and can include the current or most recent transcript and tooltip text.

## Qwen-Audio-3

Qwen-Audio-3 is the default remote provider, with Message as its only recognition path. Local CLI remains an independent, explicitly selected provider with optional LLM refinement; it is neither Message nor a remote-failure fallback. Configure the encrypted Alibaba credential and Audio3 options in Settings. See the Wiki [Architecture](https://github.com/Saco93/voice-input/wiki/Architecture) and [Configuration](https://github.com/Saco93/voice-input/wiki/Configuration) pages for the detailed flow and option reference.

**Endpoint mode** defaults to **Workspace** (`workspace`) for new configurations, with **Beijing** (`beijing`) as the default region and an empty `workspace_id`. **Singapore** (`singapore`) is also selectable. These are the regions Voice Input offers for current Audio3 support, not a claim that all Alibaba Model Studio services have only two regions. Supply the console Workspace ID; the Rust backend derives the workspace-domain Message WebSocket URL from that ID and region. **Regional** (`regional`) uses the shared-domain WebSocket route for the selected region. **Custom** (`custom`) uses the configured `endpoint` exactly, including path, port, and query bytes. Workspace and Regional modes preserve the dormant custom `endpoint`; Message never uses a Native endpoint.

A first-run template with a blank Workspace ID can load so Settings can open. Saving an active workspace route requires a valid ID; Settings rejects invalid IDs and full URLs entered as IDs. Runtime sends no request through a workspace route without a valid ID. The same requirement applies to Alibaba workspace refinement.

On configuration load, the legacy IDs `qwen-audio-3.0-asr-flash-streaming` and `qwen-audio-3.0-asr-flash` automatically migrate to `qwen-audio-3.1-asr-flash-message`. Custom Message model IDs, routes, credentials, vocabulary, and session terminology settings are preserved. The next normal save removes the old Audio3 `native_*` fields (including `native_endpoint`), `semantic_punctuation_enabled`, `multi_threshold_mode_enabled`, and `asr.fallback_to_local`.

Route migration still examines the old `endpoint`/`native_endpoint` pair before removing obsolete fields. Without `endpoint_mode`, only an exact canonical Beijing or Singapore pair selects that Regional route. Mixed pairs, noncanonical hosts, loopback endpoints, proxies, and custom paths, ports, or queries select Custom, preserving the Message `endpoint` byte-for-byte. An explicit endpoint mode takes precedence; an explicit region is retained, with Beijing as the missing-field default. Existing routes do not switch to Workspace unless the user explicitly selects it and supplies an ID.

A legacy `alibaba-qwen-realtime` selection migrates to Qwen-Audio-3 Message. Canonical Beijing and Singapore realtime endpoints retain their region. A custom realtime route remains on the same origin in Custom mode while its WebSocket path changes from `/realtime` to `/inference`; verify proxy-specific paths in Settings. A plaintext Alibaba key is never discarded by a generic config rewrite: open and save Settings once to move it into the encrypted credential store.

The Alibaba API key must match the selected region and workspace and have grants for the selected models. Changing the region or workspace may require replacing the encrypted Alibaba credential. Voice Input never probes another region and never migrates a key automatically. Singapore availability does not establish feature parity: each model, control combination, and language/vocabulary scenario still requires authorized live validation. No live API test was run for the workspace-routing change.

### Message streaming

Message supports session terminology, dynamic vocabulary, language hints, heartbeat, and one reconnect. Recognition and built-in cleanup share a single 16 kHz mono PCM16 WebSocket task. When session terminology is enabled and dictation starts in a validated Pi or Codex session, its `run-task` also receives locally redacted terminology from up to five recent turns, preserving user/assistant roles with at most 400 characters per turn; no `continue-task` event is used. On one recoverable transport interruption before `finish-task`, Voice Input creates a new Audio3 task, discards the old task's transcript, and replays retained PCM from the beginning at 4× realtime while recording continues. Retention is prefix-complete and limited by the configured recording duration, 300 seconds, and 10 MiB of PCM; exceeding the limit disables reconnect instead of retaining or replaying an incomplete prefix. A second interruption or a post-finish interruption fails the task without Native, separate LLM, or local recovery. **Language hints** and **streaming heartbeat** are independent opt-in settings and are disabled by default. Enabling language hints sends the existing language selection to Audio3: English uses `en`; Simplified and Traditional Chinese use `zh,en`; Japanese uses `ja,en`; and Korean uses `ko,en`. The extra English hint retains mixed-English recognition for Chinese, Japanese, and Korean; leaving the switch disabled preserves the provider's automatic detection. Enabling streaming heartbeat keeps long silent push-to-talk sessions alive while correctly formatted audio frames continue.

**Recognition presets** change only maximum sentence silence: **Standard** (default) uses `800` ms, **Low-latency dictation** uses `400` ms, and **Long-form** uses `1300` ms. They do not enable semantic punctuation or multi-threshold mode, or send a speech/noise threshold. **Custom** allows a silence value and an optional finite speech/noise threshold between `-1` and `1`; omission preserves provider behavior because Alibaba publishes no default. Settings displays every value that a custom request can send.

Optional **Dynamic vocabulary** entries are global to Audio3 and are sent to Message requests only when configured. Settings displays every remotely sent entry as one JSON object per line, for example `{"term":"Voice Input","weight":5}`. Terms use weights `1`–`5` or `50`; the local validator enforces the provider's term, duplicate, count, and weight limits. Dynamic terms are deliberately absent from routine support diagnostics.

### Test the selected model with a recording

Use a prerecorded 16 kHz mono PCM16 WAV. Neither command starts the daemon or delivers text to another application:

```bash
voice-input asr stream-test --file sample.wav  # Message WebSocket task
voice-input asr test --file sample.wav         # Same Message WebSocket path
```

Both commands require Qwen-Audio-3 to be selected in the active configuration. Remote tests send the supplied audio to the resolved Workspace or Regional route, or the exact Custom endpoint, and may incur API charges.

## Highlights

- Qwen Message dictation with mixed-language hints, live previews, and built-in cleanup; only final sentences are pasted after task completion
- Center-symmetric 62.5 FPS PCM waveform, independent of ASR packet cadence
- One controlled reconnect before `finish-task` with complete buffered-audio replay; no model or local fallback on failure
- Local terminology, Chinese script conversion, and chat punctuation; optional destination-aware LLM refinement only for standalone Local CLI, including Pi/Codex Markdown, conversational style, bounded latency, and transcript-only retry
- Pi/Codex terminology context with validation, redaction, truncation, and prompt-injection isolation
- Clipboard-only text delivery with automatic restoration across Wayland/XWayland; native Wayland payloads use sensitive clipboard hints to stay out of compatible history managers, with no `wtype` character injection
- Encrypted systemd credentials; no secrets in config, argv, logs, or UI
- Theme-aware, monitor-aware, click-through Quickshell HUD with an integrated stage and effective recording timer
- Bundled Noto Sans SC variable UI font under the SIL Open Font License, with Qt's system-font fallback retained
- Native Quickshell Settings with validated Rust persistence and encrypted credentials
- Explicit `/usr/bin/voxtype` standalone Local CLI provider without binary-name ambiguity

## Documentation

| Topic | English | 简体中文 |
|---|---|---|
| Overview | [Wiki Home](https://github.com/Saco93/voice-input/wiki) | [中文首页](https://github.com/Saco93/voice-input/wiki/Home.zh-CN) |
| Architecture | [Architecture](https://github.com/Saco93/voice-input/wiki/Architecture) | [实现原理](https://github.com/Saco93/voice-input/wiki/Architecture.zh-CN) |
| Installation | [Installation](https://github.com/Saco93/voice-input/wiki/Installation) | [安装指南](https://github.com/Saco93/voice-input/wiki/Installation.zh-CN) |
| Configuration | [Configuration](https://github.com/Saco93/voice-input/wiki/Configuration) | [配置参考](https://github.com/Saco93/voice-input/wiki/Configuration.zh-CN) |
| Agent Context | [Agent Context](https://github.com/Saco93/voice-input/wiki/Agent-Context) | [Agent 上下文](https://github.com/Saco93/voice-input/wiki/Agent-Context.zh-CN) |
| Desktop Integration | [Desktop Integration](https://github.com/Saco93/voice-input/wiki/Desktop-Integration) | [桌面集成](https://github.com/Saco93/voice-input/wiki/Desktop-Integration.zh-CN) |
| Security and Privacy | [Security and Privacy](https://github.com/Saco93/voice-input/wiki/Security-and-Privacy) | [安全与隐私](https://github.com/Saco93/voice-input/wiki/Security-and-Privacy.zh-CN) |
| Troubleshooting | [Troubleshooting](https://github.com/Saco93/voice-input/wiki/Troubleshooting) | [故障排查](https://github.com/Saco93/voice-input/wiki/Troubleshooting.zh-CN) |
| Development | [Development](https://github.com/Saco93/voice-input/wiki/Development) | [开发指南](https://github.com/Saco93/voice-input/wiki/Development.zh-CN) |
| Contributing | [Contributing](CONTRIBUTING.md) | [贡献指南](CONTRIBUTING.zh-CN.md) |

## Privacy

Qwen Message sends 16 kHz mono PCM16 audio to the selected Workspace or Regional route, or the exact Custom Alibaba WebSocket endpoint. Recognition and cleanup occur in that task; Message never sends a separate Native or LLM request and never invokes local fallback. Standalone Local CLI is independent; its optional LLM refinement sends the transcript and a coarse destination style through its system prompt (structured coding-agent Markdown, `instant-messaging`, or the default style) to the configured provider.

When session terminology is explicitly enabled, Voice Input captures up to five recent user/assistant turns from the Pi or Codex session focused at dictation start. Pi publishes its active branch; Codex groups genuine user messages with final answers and respects rollback events. A pending user-only turn is retained; tool output, thinking, and non-final assistant messages are excluded. Each complete captured message is locally redacted, segmented with Jieba, deduplicated, and ranked low-frequency-first; complete terms are selected within a shared 400-character budget per turn, including newlines. Message receives bounded, role-preserving terminology messages from that immutable snapshot. Local CLI's optional LLM receives only the merged, deduplicated vocabulary as session context. Original dialogue, frequencies, window titles, process IDs, and raw desktop metadata are not included in these requests. The public sample disables the separate LLM and session terminology, not Message's built-in cleanup. Voice Input performs no telemetry or analytics collection.

## Project status

Voice Input is optimized for the author's Omarchy workflow but designed around replaceable ASR and OpenAI-compatible refinement adapters. Contributions and portability improvements are welcome.

This is an independent community project and is not affiliated with or endorsed by Omarchy, Alibaba, OpenAI, OpenRouter, Pi, Codex, or Voxtype.

## License

[MIT](LICENSE) © 2026 Saco Song
