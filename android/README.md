# Voice Input for Android

Voice Input 是可切换的 Android 语音输入法。它将 16 kHz 单声道音频发送到所选阿里云业务空间，由 Qwen-Audio 3.1 Message 实时转写并整理口语。输入法面板显示预览，停止录音后只将成功完成的识别任务返回的终稿写入输入框。不会再上传整段录音做第二次识别，也不会调用其他 LLM 润色。简繁转换和聊天末尾句号处理在手机上完成。Android 版不调用桌面守护进程，不提供离线备用识别，不读取 Pi 或 Codex 会话。

## 构建并安装

在 Linux 或 macOS 上安装 JDK 17、稳定版 Rust 和 Android SDK。将 `JAVA_HOME` 和 `ANDROID_HOME` 分别指向 JDK 和 SDK，并确保 `cargo`、`rustc`、`sdkmanager`、`adb` 在 `PATH` 中。在 `android/` 目录执行：

```sh
sdkmanager 'platforms;android-35' 'build-tools;35.0.0' 'ndk;27.2.12479018' 'platform-tools'
rustup target add aarch64-linux-android x86_64-linux-android
./gradlew :app:assembleDebug
adb install -r app/build/outputs/apk/debug/app-debug.apk
```

同一个 APK 包含 ARM64 和 x86-64 两种识别库，最低系统版本为 Android 8（API 26）。每次 Gradle 构建都会检查共享 Rust 源码是否变化。无需另行安装识别服务或将密钥写进源码。

## 使用

1. 打开 **Voice Input**，选择阿里云区域，填写业务空间 ID 和有模型调用权限的 API Key，保存设置。API Key 使用 Android Keystore 管理的密钥加密，保存在应用私有存储中。
2. 默认模型为 `qwen-audio-3.1-asr-flash-message`。旧版内置的 3.0 模型会自动切换为该模型，自定义模型 ID 需兼容 Message 协议。可按需设置语言提示、识别预设和热词。
3. 授予麦克风权限，在系统输入法设置里启用 Voice Input，再通过输入法选择器切换到它。在支持输入法的文本框点开始，说完后点停止；取消不会写入文字。使用系统输入法选择器可切回原键盘。

## 验证

`cargo test --locked --manifest-path native/Cargo.toml` 可在开发机上运行共享识别逻辑的测试，不需要真实 API Key。连接测试设备或启动模拟器后，`./gradlew :app:connectedDebugAndroidTest` 可验证输入法注册、凭据加密和原生识别库加载。用真机验证转录表现时，先比较实时预览和最终文本，再确认取消、切换输入框、静音或识别失败时不会误写预览文本。模拟器的界面测试不能替代真机麦克风和真实服务的延迟、准确率测试。
