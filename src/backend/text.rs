#[cfg(feature = "desktop")]
use anyhow::Context;
use anyhow::Result;
#[cfg(feature = "desktop")]
use std::process::Command;

use crate::config::Language;

/// Local formatting shared by Message dictation and desktop text cleanup.
pub fn normalize_transcript(text: &str, chat: bool) -> String {
    let mut collapsed = String::with_capacity(text.len());

    for raw_line in text.lines() {
        let line = raw_line.trim_end();
        let trimmed_start = line.trim_start();
        if trimmed_start.is_empty() {
            continue;
        }

        let is_unordered_list = trimmed_start
            .strip_prefix(['-', '*', '+'])
            .is_some_and(|rest| rest.starts_with([' ', '\t']));
        let digit_count = trimmed_start.bytes().take_while(u8::is_ascii_digit).count();
        let is_ordered_list = digit_count > 0
            && trimmed_start[digit_count..]
                .strip_prefix(['.', ')'])
                .is_some_and(|rest| rest.starts_with([' ', '\t']));
        let is_list_line = is_unordered_list || is_ordered_list;

        if !collapsed.is_empty() {
            collapsed.push('\n');
        }
        if is_list_line {
            collapsed.push_str(line);
        } else {
            collapsed.push_str(trimmed_start);
        }
    }

    if !chat {
        return collapsed;
    }
    if let Some(without_period) = collapsed.strip_suffix('。') {
        return without_period.trim_end().to_string();
    }
    if collapsed.ends_with('.') && !collapsed.ends_with("..") {
        return collapsed[..collapsed.len() - 1].trim_end().to_string();
    }
    collapsed
}

pub fn extract_transcript(stdout: &str) -> String {
    let cleaned = strip_ansi(stdout);
    let mut candidates = Vec::new();

    for raw_line in cleaned.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }

        if let Some(transcript) = transcript_from_line(line) {
            return transcript;
        }

        if is_backend_noise(line) {
            continue;
        }

        candidates.push(line.to_string());
    }

    candidates.pop().unwrap_or_default()
}

#[cfg(feature = "desktop")]
pub fn apply_script_conversion(language: Language, transcript: &str) -> Result<String> {
    let Some(profile) = language.opencc_profile() else {
        return Ok(transcript.to_string());
    };

    let output = Command::new("opencc")
        .arg("-c")
        .arg(profile)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            if let Some(stdin) = child.stdin.as_mut() {
                stdin.write_all(transcript.as_bytes())?;
            }
            child.wait_with_output()
        })
        .context("failed to run opencc for script conversion")?;

    if !output.status.success() {
        return Ok(transcript.to_string());
    }

    let converted = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if converted.is_empty() {
        Ok(transcript.to_string())
    } else {
        Ok(converted)
    }
}

/// Mobile conversion uses embedded dictionaries, never a command or a data file.
#[cfg(not(feature = "desktop"))]
pub fn apply_script_conversion(language: Language, transcript: &str) -> Result<String> {
    use std::sync::OnceLock;
    static CONVERTER: OnceLock<opencc_fmmseg::OpenCC> = OnceLock::new();
    let Some(profile) = language.opencc_profile() else {
        return Ok(transcript.to_owned());
    };
    Ok(CONVERTER
        .get_or_init(opencc_fmmseg::OpenCC::new)
        .convert(transcript, profile, false))
}

fn transcript_from_line(line: &str) -> Option<String> {
    if let Some((_, suffix)) = line.rsplit_once("Transcribed:") {
        let suffix = suffix.trim();
        return Some(extract_quoted(suffix).unwrap_or_else(|| suffix.to_string()));
    }

    if line.contains("Transcription completed")
        && let Some(transcript) = extract_quoted(line)
    {
        return Some(transcript);
    }

    None
}

fn is_backend_noise(line: &str) -> bool {
    line.starts_with("Loading audio file:")
        || line.starts_with("Audio format:")
        || line.starts_with("Processing ")
        || line.starts_with("Model ")
        || line.starts_with("Using ")
        || line.starts_with("whisper_")
        || line.starts_with("main: ")
        || looks_like_timestamped_log(line)
}

fn looks_like_timestamped_log(line: &str) -> bool {
    let mut chars = line.chars();
    let starts_with_date =
        chars.by_ref().take(4).all(|ch| ch.is_ascii_digit()) && line.get(4..5) == Some("-");

    starts_with_date
        && (line.contains(" INFO ")
            || line.contains(" DEBUG ")
            || line.contains(" WARN ")
            || line.contains(" ERROR "))
}

fn extract_quoted(line: &str) -> Option<String> {
    let start = line.find('"')?;
    let end = line.rfind('"')?;
    if end > start {
        Some(line[start + 1..end].to_string())
    } else {
        None
    }
}

fn strip_ansi(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' && matches!(chars.peek(), Some('[')) {
            chars.next();
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
            continue;
        }
        output.push(ch);
    }

    output
}

#[cfg(test)]
mod tests {
    use super::extract_transcript;

    #[test]
    fn extracts_transcript_from_transcribed_prefix() {
        let stdout = r#"
Loading audio file: "/tmp/demo.wav"
Audio format: 16000 Hz, 1 channel(s), Int
2026-04-08T05:22:21.308511Z INFO Using backend whisper
Transcribed: "you"
"#;

        assert_eq!(extract_transcript(stdout), "you");
    }

    #[test]
    fn extracts_last_non_noise_line_when_backend_emits_plain_text() {
        let stdout = r#"
Loading audio file: "/tmp/demo.wav"
Processing 22528 samples (1.41s)...
hello world
"#;

        assert_eq!(extract_transcript(stdout), "hello world");
    }

    #[test]
    fn extracts_transcript_from_timestamped_completion_log() {
        let stdout = r#"
Loading audio file: "/tmp/tmpDvxvRi"
Audio format: 16000 Hz, 1 channel(s), Int
Processing 57344 samples (3.58s)...
2026-04-08T07:24:04.273641Z INFO Using local whisper transcription
2026-04-08T07:24:04.273653Z INFO Loading whisper model from /home/example/.local/share/voxtype/models/ggml-base.en.bin
2026-04-08T07:24:04.321945Z INFO Model loaded in 0.05s
2026-04-08T07:24:05.036914Z INFO Transcription completed in 0.71s: "hello from voice-input"
"#;

        assert_eq!(extract_transcript(stdout), "hello from voice-input");
    }

    #[test]
    fn never_returns_noise_blob_when_stdout_only_contains_backend_logs() {
        let stdout = r#"
Loading audio file: "/tmp/tmpDvxvRi"
Audio format: 16000 Hz, 1 channel(s), Int
Processing 57344 samples (3.58s)...
2026-04-08T07:24:04.273641Z INFO Using local whisper transcription
"#;

        assert_eq!(extract_transcript(stdout), "");
    }
}
