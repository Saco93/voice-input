import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

SettingsPage {
    id: root

    required property SettingsController controller
    property alias advancedExpanded: speechAdvanced.expanded
    readonly property bool alibabaAsr: controller.audio3MessageMode
    readonly property string endpointMode: controller.value("asr.alibaba_audio3.endpoint_mode", "workspace")
    readonly property bool workspaceRouting: (alibabaAsr && endpointMode === "workspace") || (!controller.audio3MessageMode && controller.value("llm.enabled", false) && controller.value("llm.endpoint_mode", "custom") === "alibaba-workspace")

    title: "Speech"
    description: "Configure audio capture and speech recognition."

    SettingsGrid {
        id: speechGrid

        SectionCard {
            theme: root.theme
            title: "Audio capture"
            description: "Recording source and capture window."

            SettingTextField {
                theme: root.theme
                label: "Device"
                value: root.controller.value("audio.device", "default")
                error: root.controller.errorFor("audio.device")
                enabled: !root.controller.busy
                onEdited: (value) => {
                    return root.controller.setValue("audio.device", value);
                }
            }

            SettingTextField {
                theme: root.theme
                label: "Maximum duration"
                value: root.controller.value("audio.max_duration_secs", 300)
                help: "Recording finishes automatically at this limit, in seconds."
                error: root.controller.errorFor("audio.max_duration_secs")
                enabled: !root.controller.busy
                onEdited: (value) => {
                    return root.controller.setValue("audio.max_duration_secs", value);
                }
            }

            SettingSwitch {
                theme: root.theme
                label: "Enable pre-roll"
                checked: root.controller.value("audio.pre_roll_enabled", false)
                help: "Keep a short capture buffer so the first syllable is preserved."
                enabled: !root.controller.busy
                onToggled: (checked) => {
                    return root.controller.setValue("audio.pre_roll_enabled", checked);
                }
            }

        }

        SectionCard {
            theme: root.theme
            title: "Recognition"
            description: "Recognition provider and language."

            SettingCombo {
                theme: root.theme
                label: "Provider"
                value: root.controller.value("asr.provider", "alibaba-qwen-audio3")
                labels: ["Qwen-Audio Message", "Local CLI"]
                values: ["alibaba-qwen-audio3", "local-cli"]
                error: root.controller.errorFor("asr.provider")
                enabled: !root.controller.busy
                onSelected: (value) => {
                    return root.controller.setValue("asr.provider", value);
                }
            }

            SettingCombo {
                theme: root.theme
                label: "Language"
                value: root.controller.value("asr.language", "simplified-chinese")
                labels: ["English", "Simplified Chinese", "Traditional Chinese", "Japanese", "Korean"]
                values: ["english", "simplified-chinese", "traditional-chinese", "japanese", "korean"]
                help: "When Audio3 language hints are enabled, this selection guides recognition; Chinese, Japanese, and Korean also retain English mixing."
                error: root.controller.errorFor("asr.language")
                enabled: !root.controller.busy
                onSelected: (value) => {
                    return root.controller.setValue("asr.language", value);
                }
            }

        }

        SectionCard {
            visible: root.controller.value("asr.provider", "alibaba-qwen-audio3") === "local-cli"
            theme: root.theme
            title: "Local recognition"
            description: "Local CLI speech recognition backend."

            SettingTextField {
                theme: root.theme
                label: "Backend command"
                value: root.controller.value("asr.backend_command", "")
                help: "Executable used by local recognition."
                error: root.controller.errorFor("asr.backend_command")
                enabled: !root.controller.busy
                onEdited: (value) => {
                    return root.controller.setValue("asr.backend_command", value);
                }
            }

            SettingTextField {
                theme: root.theme
                label: "Local engine"
                value: root.controller.value("asr.engine", "")
                error: root.controller.errorFor("asr.engine")
                enabled: !root.controller.busy
                onEdited: (value) => {
                    return root.controller.setValue("asr.engine", value);
                }
            }

            SettingTextField {
                theme: root.theme
                label: "Local model"
                value: root.controller.value("asr.model", "")
                placeholderText: "Backend default"
                error: root.controller.errorFor("asr.model")
                enabled: !root.controller.busy
                onEdited: (value) => {
                    return root.controller.setValue("asr.model", value);
                }
            }

        }

        SectionCard {
            visible: root.alibabaAsr || root.workspaceRouting || root.controller.errorFor("credentials.alibaba-api-key").length > 0
            theme: root.theme
            title: "Alibaba credential"
            description: "Shared by Message recognition and optional Alibaba refinement for Local CLI."

            SettingTextField {
                theme: root.theme
                label: "Replace Alibaba API key"
                value: root.controller.alibabaCredential
                help: root.controller.credentialLabel("alibaba-api-key") + ". Blank keeps it unchanged. API keys are region-scoped; Voice Input never probes another region or migrates a key automatically."
                password: true
                placeholderText: "Enter a new credential"
                error: root.controller.errorFor("credentials.alibaba-api-key")
                enabled: !root.controller.busy
                onEdited: (value) => {
                    root.controller.alibabaCredential = value;
                    root.controller.clearFieldError("credentials.alibaba-api-key");
                    root.controller.statusMessage = "";
                }
            }

        }

        SectionCard {
            visible: root.workspaceRouting || (root.alibabaAsr && root.endpointMode === "regional") || (!root.controller.audio3MessageMode && (root.controller.errorFor("asr.alibaba_audio3.region").length > 0 || root.controller.errorFor("asr.alibaba_audio3.workspace_id").length > 0))
            theme: root.theme
            title: "Alibaba routing"
            description: root.controller.audio3MessageMode ? "Region and Workspace ID for speech recognition." : "Region and Workspace ID are shared by workspace speech recognition and Alibaba refinement."

            SettingCombo {
                theme: root.theme
                label: "Region"
                value: root.controller.value("asr.alibaba_audio3.region", "beijing")
                labels: ["Beijing", "Singapore"]
                values: ["beijing", "singapore"]
                help: root.controller.audio3MessageMode && !root.workspaceRouting ? "The API key must belong to this region. Voice Input never switches regions automatically. Check model availability in the selected region." : "The API key and workspace must belong to this region. A region/key mismatch causes authentication failures; Voice Input never switches regions automatically. Check model availability in the selected region."
                error: root.controller.errorFor("asr.alibaba_audio3.region")
                enabled: !root.controller.busy
                onSelected: (value) => {
                    return root.controller.setValue("asr.alibaba_audio3.region", value);
                }
            }

            SettingTextField {
                visible: root.workspaceRouting || (!root.controller.audio3MessageMode && root.controller.errorFor("asr.alibaba_audio3.workspace_id").length > 0)
                theme: root.theme
                label: "Workspace ID"
                value: root.controller.value("asr.alibaba_audio3.workspace_id", "")
                help: "Required for workspace routing. Copy the Workspace ID from Alibaba Model Studio in the selected region, not a URL, hostname, or API key."
                error: root.controller.errorFor("asr.alibaba_audio3.workspace_id")
                enabled: !root.controller.busy
                onEdited: (value) => {
                    return root.controller.setValue("asr.alibaba_audio3.workspace_id", value);
                }
            }

        }

        SectionCard {
            visible: root.controller.value("asr.provider", "alibaba-qwen-audio3") === "alibaba-qwen-audio3" || root.controller.hasErrorPrefix("asr.alibaba_audio3.") || root.controller.audio3VocabularyDirty
            theme: root.theme
            title: "Qwen-Audio Message"
            description: "Message provides live preview and built-in text refinement in one recognition session."

            SettingCombo {
                theme: root.theme
                label: "Endpoint mode"
                value: root.endpointMode
                labels: ["Workspace (default)", "Regional", "Custom"]
                values: ["workspace", "regional", "custom"]
                help: "Workspace uses Region and Workspace ID. Regional uses shared regional hosts. Custom uses the Message endpoint in Advanced."
                error: root.controller.errorFor("asr.alibaba_audio3.endpoint_mode")
                enabled: !root.controller.busy
                onSelected: (value) => {
                    return root.controller.setValue("asr.alibaba_audio3.endpoint_mode", value);
                }
            }

            SettingSwitch {
                theme: root.theme
                label: "Enable language hints"
                checked: root.controller.value("asr.alibaba_audio3.language_hints_enabled", false)
                help: "Opt in to sending the selected language as an Audio3 recognition hint."
                error: root.controller.errorFor("asr.alibaba_audio3.language_hints_enabled")
                enabled: !root.controller.busy
                onToggled: (checked) => {
                    return root.controller.setValue("asr.alibaba_audio3.language_hints_enabled", checked);
                }
            }

            SettingSwitch {
                theme: root.theme
                label: "Enable streaming heartbeat"
                checked: root.controller.value("asr.alibaba_audio3.heartbeat_enabled", false)
                help: "Opt in to keeping long silent push-to-talk sessions alive while audio frames continue."
                error: root.controller.errorFor("asr.alibaba_audio3.heartbeat_enabled")
                enabled: !root.controller.busy
                onToggled: (checked) => {
                    return root.controller.setValue("asr.alibaba_audio3.heartbeat_enabled", checked);
                }
            }

            SettingCombo {
                theme: root.theme
                label: "Recognition preset"
                value: root.controller.value("asr.alibaba_audio3.recognition_preset", "standard")
                labels: ["Standard", "Low-latency dictation", "Long-form", "Custom"]
                values: ["standard", "low-latency-dictation", "long-form", "custom"]
                help: "Message presets adjust sentence silence. Custom lets you set silence duration and an optional speech/noise threshold."
                error: root.controller.errorFor("asr.alibaba_audio3.recognition_preset")
                enabled: !root.controller.busy
                onSelected: (value) => {
                    return root.controller.setValue("asr.alibaba_audio3.recognition_preset", value);
                }
            }

            SettingTextArea {
                theme: root.theme
                label: "Dynamic vocabulary"
                value: root.controller.audio3VocabularyText
                help: "Optional global Audio3 terms. Enter one JSON object per line with term and weight; weights are 1–5 or 50. Every listed term is sent remotely."
                placeholderText: "{\"term\":\"Voice Input\",\"weight\":5}"
                error: root.controller.errorFor("asr.alibaba_audio3.vocabulary")
                enabled: !root.controller.busy
                onEdited: (value) => {
                    return root.controller.setAudio3VocabularyText(value);
                }
            }

        }

    }

    AdvancedSection {
        id: speechAdvanced

        theme: root.theme
        description: root.controller.audio3MessageMode ? "Capture, timeouts, and Message recognition tuning." : "Capture cadence, timeouts, and provider tuning."

        SettingsGrid {
            SectionCard {
                theme: root.theme
                title: "Audio tuning"

                SettingTextField {
                    theme: root.theme
                    label: "Sample rate"
                    value: root.controller.value("audio.sample_rate", 16000)
                    help: root.controller.audio3MessageMode ? "Message requires 16000 Hz (16 kHz)." : "Samples per second (Hz)."
                    error: root.controller.errorFor("audio.sample_rate")
                    enabled: !root.controller.busy
                    onEdited: (value) => {
                        return root.controller.setValue("audio.sample_rate", value);
                    }
                }

                SettingTextField {
                    visible: !root.controller.audio3MessageMode
                    theme: root.theme
                    label: "Partial interval"
                    value: root.controller.value("audio.partial_interval_ms", 1500)
                    help: "Milliseconds between partial updates."
                    error: root.controller.errorFor("audio.partial_interval_ms")
                    enabled: !root.controller.busy
                    onEdited: (value) => {
                        return root.controller.setValue("audio.partial_interval_ms", value);
                    }
                }

                SettingTextField {
                    theme: root.theme
                    label: "Pre-roll window"
                    value: root.controller.value("audio.pre_roll_ms", 500)
                    help: "Milliseconds retained before activation."
                    error: root.controller.errorFor("audio.pre_roll_ms")
                    enabled: !root.controller.busy
                    onEdited: (value) => {
                        return root.controller.setValue("audio.pre_roll_ms", value);
                    }
                }

            }

            SectionCard {
                theme: root.theme
                title: "Recognition timeouts"
                showDivider: audio3MessageCard.visible

                SettingTextField {
                    theme: root.theme
                    label: "Connect timeout"
                    value: root.controller.value("asr.connect_timeout_ms", 5000)
                    help: "Milliseconds."
                    error: root.controller.errorFor("asr.connect_timeout_ms")
                    enabled: !root.controller.busy
                    onEdited: (value) => {
                        return root.controller.setValue("asr.connect_timeout_ms", value);
                    }
                }

                SettingTextField {
                    theme: root.theme
                    label: "Finalize timeout"
                    value: root.controller.value("asr.finalize_timeout_ms", 8000)
                    help: "Milliseconds."
                    error: root.controller.errorFor("asr.finalize_timeout_ms")
                    enabled: !root.controller.busy
                    onEdited: (value) => {
                        return root.controller.setValue("asr.finalize_timeout_ms", value);
                    }
                }

            }

            SectionCard {
                id: audio3MessageCard

                visible: root.alibabaAsr || root.controller.hasErrorPrefix("asr.alibaba_audio3.endpoint") || root.controller.hasErrorPrefix("asr.alibaba_audio3.model") || root.controller.hasErrorPrefix("asr.alibaba_audio3.max_sentence_silence_ms") || root.controller.hasErrorPrefix("asr.alibaba_audio3.speech_noise_threshold")
                theme: root.theme
                title: "Qwen-Audio Message"
                showDivider: false

                SettingTextField {
                    visible: root.endpointMode === "custom"
                    theme: root.theme
                    label: "Message endpoint"
                    value: root.controller.value("asr.alibaba_audio3.endpoint", "")
                    error: root.controller.errorFor("asr.alibaba_audio3.endpoint")
                    enabled: !root.controller.busy
                    onEdited: (value) => {
                        return root.controller.setValue("asr.alibaba_audio3.endpoint", value);
                    }
                }

                SettingTextField {
                    theme: root.theme
                    label: "Model"
                    value: root.controller.value("asr.alibaba_audio3.model", "")
                    help: "Use a Message-compatible model ID."
                    error: root.controller.errorFor("asr.alibaba_audio3.model")
                    enabled: !root.controller.busy
                    onEdited: (value) => {
                        return root.controller.setValue("asr.alibaba_audio3.model", value);
                    }
                }

                SettingTextField {
                    visible: root.controller.value("asr.alibaba_audio3.recognition_preset", "standard") === "custom" || root.controller.errorFor("asr.alibaba_audio3.max_sentence_silence_ms").length > 0
                    theme: root.theme
                    label: "Maximum sentence silence"
                    value: root.controller.value("asr.alibaba_audio3.max_sentence_silence_ms", 800)
                    help: "Milliseconds from 200 to 6000. Lower values finalize speech segments sooner."
                    error: root.controller.errorFor("asr.alibaba_audio3.max_sentence_silence_ms")
                    enabled: !root.controller.busy
                    onEdited: (value) => {
                        return root.controller.setValue("asr.alibaba_audio3.max_sentence_silence_ms", value);
                    }
                }

                SettingSwitch {
                    visible: root.controller.value("asr.alibaba_audio3.recognition_preset", "standard") === "custom" || root.controller.errorFor("asr.alibaba_audio3.speech_noise_threshold").length > 0
                    theme: root.theme
                    label: "Override speech/noise threshold"
                    checked: root.controller.value("asr.alibaba_audio3.speech_noise_threshold", null) !== null
                    help: "Send an optional threshold from -1 to 1. Lower values classify more noise as speech; Alibaba publishes no default."
                    error: root.controller.errorFor("asr.alibaba_audio3.speech_noise_threshold")
                    enabled: !root.controller.busy
                    onToggled: (checked) => {
                        if (checked && root.controller.value("asr.alibaba_audio3.speech_noise_threshold", null) === null)
                            return root.controller.setValue("asr.alibaba_audio3.speech_noise_threshold", 0);

                        if (!checked)
                            return root.controller.setValue("asr.alibaba_audio3.speech_noise_threshold", null);

                        return true;
                    }
                }

                SettingTextField {
                    visible: (root.controller.value("asr.alibaba_audio3.recognition_preset", "standard") === "custom" && root.controller.value("asr.alibaba_audio3.speech_noise_threshold", null) !== null) || root.controller.errorFor("asr.alibaba_audio3.speech_noise_threshold").length > 0
                    theme: root.theme
                    label: "Speech/noise threshold"
                    value: root.controller.value("asr.alibaba_audio3.speech_noise_threshold", "")
                    help: "Finite value from -1 to 1. This value is sent remotely only while the override is enabled."
                    error: root.controller.errorFor("asr.alibaba_audio3.speech_noise_threshold")
                    enabled: !root.controller.busy && root.controller.value("asr.alibaba_audio3.speech_noise_threshold", null) !== null
                    onEdited: (value) => {
                        return root.controller.setValue("asr.alibaba_audio3.speech_noise_threshold", value);
                    }
                }

            }

        }

    }

}
