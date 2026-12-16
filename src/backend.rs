#[cfg(feature = "desktop")]
#[path = "backend/local_cli.rs"]
mod local_cli;
#[path = "backend/qwen_audio3/mod.rs"]
pub(crate) mod qwen_audio3;
#[path = "backend/text.rs"]
mod text;

use std::{
    sync::{
        Arc,
        atomic::AtomicBool,
        mpsc::{Receiver, SyncSender},
    },
    thread::JoinHandle,
    time::Instant,
};

use anyhow::Result;

use crate::{
    config::Config,
    diagnostics::{FailureKind, ProviderErrorCode},
};

#[cfg(feature = "desktop")]
use crate::{agent_context::AgentTerminologyCapture, config::AsrProvider};
#[cfg(feature = "desktop")]
use std::path::Path;

pub struct Audio3SessionContext {
    pub messages: Vec<serde_json::Value>,
}
pub use text::{apply_script_conversion, normalize_transcript};

#[derive(Debug, Clone, Copy)]
pub struct AudioSpec {
    pub sample_rate_hz: u32,
}

pub struct AsrSessionOptions {
    pub audio: AudioSpec,
    #[cfg(feature = "desktop")]
    pub agent_terminology: Option<AgentTerminologyCapture>,
}

// At the 16 kHz capture rate, 128 packets bound queued PCM to roughly 16
// seconds (512 KiB) and still accommodate the maximum 10-second pre-roll.
pub const ASR_CONTROL_QUEUE_CAPACITY: usize = 128;

#[derive(Debug)]
pub enum AsrControl {
    AppendPcm16 {
        samples: Vec<i16>,
        enqueued_at: Instant,
    },
    Finish,
}

impl AsrControl {
    pub fn append_pcm16(samples: Vec<i16>) -> Self {
        Self::AppendPcm16 {
            samples,
            enqueued_at: Instant::now(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TimestampDiagnosticsDelta {
    pub timestamp_bearing_result_count: u64,
    pub accepted_timed_unit_count: u64,
    pub result_with_rejected_timestamp_metadata_count: u64,
    pub truncated_timed_unit_count: u64,
    pub latest_valid_audio_end_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub enum AsrEvent {
    Ready,
    /// Confirms that a nonempty terminology context was included in a
    /// successfully written Audio3 run-task request. Contains no term text.
    SessionContextSent,
    RealtimeRestarting,
    RealtimeRestarted,
    /// Atomically invalidates every transcript derived from the previous
    /// authoritative streaming attempt.
    TranscriptReset,
    AudioDeliveryCompleted {
        packet_count: u64,
        sample_count: u64,
        max_queue_delay_ms: u64,
        last_queue_delay_ms: u64,
    },
    TimestampDiagnostics {
        delta: TimestampDiagnosticsDelta,
    },
    StreamingReconnect {
        attempted: u64,
        succeeded: u64,
        replay_packet_count: u64,
        replay_sample_count: u64,
        terminal_failure_kind: Option<FailureKind>,
    },
    Partial {
        committed: String,
        unstable: String,
    },
    SegmentFinal {
        text: String,
    },
    Final {
        text: String,
    },
    Finished,
    Error {
        kind: FailureKind,
    },
    TaskFailed {
        kind: FailureKind,
        provider_error_code: Option<ProviderErrorCode>,
    },
}

pub struct AsrSessionHandle {
    pub control_tx: SyncSender<AsrControl>,
    pub abort_flag: Arc<AtomicBool>,
    pub event_rx: Receiver<AsrEvent>,
    pub join: JoinHandle<Result<()>>,
}

pub trait AsrBackend: Send + Sync {
    fn spawn_session(
        &self,
        config: &Config,
        options: AsrSessionOptions,
    ) -> Result<AsrSessionHandle>;
}

#[cfg(feature = "desktop")]
pub fn build(config: &Config) -> Box<dyn AsrBackend> {
    match config.asr.provider {
        AsrProvider::LocalCli => Box::new(local_cli::LocalCliBackend::new()),
        AsrProvider::AlibabaQwenAudio3 => Box::new(qwen_audio3::QwenAudio3Backend::new()),
    }
}

#[cfg(feature = "desktop")]
pub fn transcribe(config: &Config, wav_path: &Path) -> Result<String> {
    anyhow::ensure!(
        config.asr.provider == AsrProvider::LocalCli,
        "file transcription requires the local CLI provider"
    );
    local_cli::transcribe_file(config, wav_path)
}

#[cfg(feature = "desktop")]
pub fn is_empty_transcript_error(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| cause.is::<local_cli::EmptyTranscriptError>())
}
