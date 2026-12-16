use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::config::{
    AsrProvider, Audio3EndpointMode, Audio3RecognitionPreset, Audio3Region, Audio3VocabularyTerm,
    Config, Language, message_model,
};

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    asr: AsrSettings,
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct AsrSettings {
    language: Language,
    alibaba_audio3: Audio3Settings,
}

impl Default for AsrSettings {
    fn default() -> Self {
        Self {
            language: Config::default().asr.language,
            alibaba_audio3: Audio3Settings::default(),
        }
    }
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Audio3Settings {
    endpoint_mode: Audio3EndpointMode,
    region: Audio3Region,
    workspace_id: String,
    model: String,
    recognition_preset: Audio3RecognitionPreset,
    language_hints_enabled: bool,
    vocabulary: Vec<Audio3VocabularyTerm>,
}

impl Default for Audio3Settings {
    fn default() -> Self {
        let defaults = Config::default().asr.alibaba_audio3;
        Self {
            endpoint_mode: Audio3EndpointMode::Workspace,
            region: defaults.region,
            workspace_id: defaults.workspace_id,
            model: defaults.model,
            recognition_preset: defaults.recognition_preset,
            language_hints_enabled: defaults.language_hints_enabled,
            vocabulary: defaults.vocabulary,
        }
    }
}

/// Only this allowlisted JSON shape can reach the shared Config. Never load a
/// config file, environment credential, local executable, or client ASR URL.
pub(super) fn parse(config_json: &str, alibaba_key: &str) -> Result<Config> {
    let settings: Settings = serde_json::from_str(config_json)
        .map_err(|_| anyhow::anyhow!("invalid Android session settings"))?;
    let mut config = Config {
        state_file: "disabled".into(),
        ..Config::default()
    };
    config.hud.enabled = false;
    config.ime.manage_fcitx5 = false;
    config.ime.force_ascii_before_output = false;
    config.asr.provider = AsrProvider::AlibabaQwenAudio3;
    config.asr.backend_command.clear();
    config.asr.engine.clear();
    config.asr.model.clear();
    config.asr.language = settings.asr.language;
    let input = settings.asr.alibaba_audio3;
    if input.endpoint_mode != Audio3EndpointMode::Workspace {
        bail!("Android ASR supports only workspace routing");
    }
    let audio3 = &mut config.asr.alibaba_audio3;
    audio3.endpoint_mode = Audio3EndpointMode::Workspace;
    audio3.region = input.region;
    audio3.workspace_id = input.workspace_id;
    // Dormant custom routes must not carry client values either.
    audio3.endpoint.clear();
    audio3.api_key = credential(alibaba_key)?;
    audio3.model = message_model(input.model);
    audio3.recognition_preset = input.recognition_preset;
    audio3.language_hints_enabled = input.language_hints_enabled;
    audio3.vocabulary = input.vocabulary;

    config.llm.agent_context_enabled = false;
    config
        .validate()
        .context("invalid Android session configuration")?;
    config
        .validate_workspace_selection()
        .context("invalid Alibaba workspace selection")?;
    Ok(config)
}

fn credential(value: &str) -> Result<String> {
    if value.trim().is_empty() || value.chars().any(char::is_control) {
        bail!("a nonempty credential without control characters is required");
    }
    Ok(value.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AUDIO3_MESSAGE_MODEL;
    use serde_json::json;

    pub(super) fn settings() -> serde_json::Value {
        json!({"asr":{"language":"simplified-chinese","alibaba_audio3":{"endpoint_mode":"workspace","workspace_id":"test-workspace"}}})
    }

    #[test]
    fn remote_only_config_and_workspace_credential_injection() {
        let config = parse(&settings().to_string(), "test-alibaba").unwrap();
        assert_eq!(config.asr.provider, AsrProvider::AlibabaQwenAudio3);
        assert!(config.asr.backend_command.is_empty());
        assert!(!config.llm.agent_context_enabled);
        assert!(!config.llm_refinement_enabled());
        let audio3 = &config.asr.alibaba_audio3;
        assert_eq!(audio3.model, AUDIO3_MESSAGE_MODEL);
        assert_eq!(audio3.api_key, "test-alibaba");
        assert_eq!(
            audio3.streaming_endpoint().unwrap(),
            "wss://test-workspace.cn-beijing.maas.aliyuncs.com/api-ws/v1/inference"
        );
        assert!(
            !serde_json::to_string(&config)
                .unwrap()
                .contains("test-alibaba")
        );
    }

    #[test]
    fn migrates_shipped_models_and_preserves_workspace_and_vocabulary() {
        for (model, expected) in [
            ("qwen-audio-3.0-asr-flash-streaming", AUDIO3_MESSAGE_MODEL),
            ("qwen-audio-3.0-asr-flash", AUDIO3_MESSAGE_MODEL),
            ("custom-message", "custom-message"),
        ] {
            let mut input = settings();
            let audio3 = &mut input["asr"]["alibaba_audio3"];
            audio3["region"] = json!("singapore");
            audio3["model"] = json!(model);
            audio3["recognition_preset"] = json!("long-form");
            audio3["language_hints_enabled"] = json!(true);
            audio3["vocabulary"] = json!([{"term":"Voice Input","weight":5}]);
            let config = parse(&input.to_string(), "test-alibaba").unwrap();
            let parsed = &config.asr.alibaba_audio3;
            assert_eq!(parsed.model, expected);
            assert_eq!(parsed.recognition_preset, Audio3RecognitionPreset::LongForm);
            assert!(parsed.language_hints_enabled);
            assert_eq!(parsed.vocabulary[0].term, "Voice Input");
            assert_eq!(parsed.vocabulary[0].weight, 5);
            assert_eq!(
                parsed.streaming_endpoint().unwrap(),
                "wss://test-workspace.ap-southeast-1.maas.aliyuncs.com/api-ws/v1/inference"
            );
        }
    }

    #[test]
    fn rejects_client_routes_local_backends_and_embedded_keys() {
        for (path, value) in [
            (
                "/asr/alibaba_audio3/endpoint",
                json!("wss://example.invalid"),
            ),
            (
                "/asr/alibaba_audio3/native_endpoint",
                json!("https://example.invalid"),
            ),
            ("/asr/alibaba_audio3/native_model", json!("other-model")),
            (
                "/asr/alibaba_audio3/native_final_pass_mode",
                json!("always"),
            ),
            ("/asr/alibaba_audio3/endpoint_mode", json!("custom")),
            ("/asr/alibaba_audio3/endpoint_mode", json!("regional")),
            ("/asr/alibaba_audio3/api_key", json!("embedded-key")),
            ("/asr/provider", json!("local-cli")),
            ("/asr/fallback_to_local", json!(true)),
            ("/asr/backend_command", json!("command")),
            ("/llm", json!({"enabled":true})),
            ("/llm", json!({"api_key":"embedded-key"})),
        ] {
            let mut input = settings();
            let (parent, key) = path.rsplit_once('/').unwrap();
            input.pointer_mut(parent).unwrap()[key] = value;
            assert!(parse(&input.to_string(), "test-alibaba").is_err(), "{path}");
        }
    }

    #[test]
    fn optional_endpoint_mode_defaults_to_workspace() {
        let mut input = settings();
        input["asr"]["alibaba_audio3"]
            .as_object_mut()
            .unwrap()
            .remove("endpoint_mode");
        let config = parse(&input.to_string(), "test-alibaba").unwrap();
        assert_eq!(
            config.asr.alibaba_audio3.endpoint_mode,
            Audio3EndpointMode::Workspace
        );
    }

    #[test]
    fn rejects_missing_workspace_invalid_vocabulary_and_keys_without_network() {
        assert!(parse("{}", "test-alibaba").is_err());
        assert!(parse(&settings().to_string(), "").is_err());
        assert!(parse(&settings().to_string(), "key\r\ninjected").is_err());
        let mut input = settings();
        input["asr"]["alibaba_audio3"]["workspace_id"] = json!("example.invalid/path");
        assert!(parse(&input.to_string(), "test-alibaba").is_err());
        input = settings();
        input["asr"]["alibaba_audio3"]["vocabulary"] = json!([{"term":"", "weight":0}]);
        assert!(parse(&input.to_string(), "test-alibaba").is_err());
    }
}
