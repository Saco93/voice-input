use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{RecvTimeoutError, TrySendError},
    },
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow, bail};

use crate::{
    backend::{
        self, AsrBackend, AsrControl, AsrEvent, AsrSessionHandle, AsrSessionOptions, AudioSpec,
    },
    config::Config,
    settings,
};

const SAMPLE_RATE: u32 = 16_000;
const PACKET_SAMPLES: usize = 2_048;
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// One 16 kHz mono signed PCM16 capture. No filesystem or desktop services.
/// append/preview are nonblocking with respect to network I/O; finish blocks.
/// The independently owned abort flag can be set while finish holds &mut Self.
pub(crate) struct Session {
    config: Config,
    chat: bool,
    worker: Option<AsrSessionHandle>,
    cancelled: Arc<AtomicBool>,
    captured_samples: u64,
    pending_pcm: Vec<i16>,
    terminal: bool,
    overloaded: bool,
    stream_error: Option<anyhow::Error>,
    saw_finished: bool,
    final_text: Option<String>,
    preview_text: String,
    last_preview: String,
    preview_dirty: bool,
    reset_pending: bool,
}

impl Session {
    pub(crate) fn start(config_json: &str, alibaba_key: &str, chat: bool) -> Result<Self> {
        let config = settings::parse(config_json, alibaba_key)?;
        let _ = rustls::crypto::ring::default_provider().install_default();
        let worker = backend::qwen_audio3::QwenAudio3Backend::new().spawn_session(
            &config,
            AsrSessionOptions {
                audio: AudioSpec {
                    sample_rate_hz: SAMPLE_RATE,
                },
            },
        )?;
        Ok(Self::with_worker(config, chat, worker))
    }

    fn with_worker(config: Config, chat: bool, worker: AsrSessionHandle) -> Self {
        Self {
            config,
            chat,
            cancelled: Arc::new(AtomicBool::new(false)),
            worker: Some(worker),
            captured_samples: 0,
            pending_pcm: Vec::with_capacity(PACKET_SAMPLES),
            terminal: false,
            overloaded: false,
            stream_error: None,
            saw_finished: false,
            final_text: None,
            preview_text: String::new(),
            last_preview: String::new(),
            preview_dirty: false,
            reset_pending: false,
        }
    }

    pub(crate) fn abort_flag(&self) -> Arc<AtomicBool> {
        self.cancelled.clone()
    }

    pub(crate) fn abort(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.stop_worker();
    }

    fn stop_worker(&self) {
        if let Some(worker) = &self.worker {
            worker.abort_flag.store(true, Ordering::Release);
        }
    }

    fn check_cancelled(&self) -> Result<()> {
        if self.cancelled.load(Ordering::Acquire) {
            self.stop_worker();
            bail!("session cancelled");
        }
        Ok(())
    }

    fn check_recording(&self) -> Result<()> {
        self.check_cancelled()?;
        if self.terminal {
            bail!("session already finished");
        }
        Ok(())
    }

    fn check_stream_health(&self) -> Result<()> {
        if self.overloaded {
            self.stop_worker();
            bail!("realtime audio delivery overloaded");
        }
        if let Some(error) = &self.stream_error {
            self.stop_worker();
            bail!("{error}");
        }
        Ok(())
    }

    /// Accepts at most the configured duration (300 seconds by default). Tiny
    /// capture reads are packetized; only a sample count and one tail are kept.
    pub(crate) fn append(&mut self, pcm: &[i16]) -> Result<()> {
        self.check_recording()?;
        let limit = u64::from(SAMPLE_RATE) * self.config.audio.max_duration_secs;
        if pcm.len() as u64 > limit.saturating_sub(self.captured_samples) {
            bail!("maximum recording duration exceeded");
        }
        self.drain_events();
        self.check_stream_health()?;
        self.captured_samples += pcm.len() as u64;
        let mut remaining = pcm;
        while !remaining.is_empty() {
            let count = (PACKET_SAMPLES - self.pending_pcm.len()).min(remaining.len());
            self.pending_pcm.extend_from_slice(&remaining[..count]);
            remaining = &remaining[count..];
            if self.pending_pcm.len() == PACKET_SAMPLES {
                self.flush_pcm()?;
            }
        }
        Ok(())
    }

    fn flush_pcm(&mut self) -> Result<()> {
        self.check_stream_health()?;
        if self.pending_pcm.is_empty() {
            return Ok(());
        }
        let worker = self
            .worker
            .as_ref()
            .ok_or_else(|| anyhow!("ASR worker unavailable"))?;
        let samples = std::mem::take(&mut self.pending_pcm);
        match worker
            .control_tx
            .try_send(AsrControl::append_pcm16(samples))
        {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => self.overloaded = true,
            Err(TrySendError::Disconnected(_)) => {
                self.stream_error = Some(anyhow!("ASR worker disconnected"));
            }
        }
        self.check_stream_health()
    }

    pub(crate) fn preview(&mut self) -> Option<String> {
        if self.cancelled.load(Ordering::Acquire) {
            self.stop_worker();
            self.preview_dirty |= !self.preview_text.is_empty();
            self.preview_text.clear();
        } else {
            self.drain_events();
        }
        // Deliver an explicit reset even when replacement events were already
        // queued. The next call can then publish the replacement transcript.
        if self.reset_pending {
            self.reset_pending = false;
            self.last_preview.clear();
            return Some(String::new());
        }
        if !self.preview_dirty {
            return None;
        }
        self.preview_dirty = false;
        let text = backend::apply_script_conversion(self.config.asr.language, &self.preview_text)
            .expect("in-process script conversion is infallible");
        if text == self.last_preview {
            None
        } else {
            self.last_preview = text.clone();
            Some(text)
        }
    }

    fn drain_events(&mut self) {
        while let Some(event) = self
            .worker
            .as_ref()
            .and_then(|worker| worker.event_rx.try_recv().ok())
        {
            self.apply_event(event);
        }
    }

    fn update_preview(&mut self, text: String) {
        if self.preview_text != text {
            self.preview_text = text;
            self.preview_dirty = true;
        }
    }

    fn apply_event(&mut self, event: AsrEvent) {
        match event {
            AsrEvent::TranscriptReset => {
                self.final_text = None;
                self.update_preview(String::new());
                self.saw_finished = false;
                self.reset_pending = true;
            }
            AsrEvent::Partial {
                committed,
                unstable,
            } => {
                self.update_preview(format!("{committed}{unstable}"));
            }
            AsrEvent::SegmentFinal { text } => self.update_preview(text),
            AsrEvent::Final { text } => {
                self.update_preview(text.clone());
                self.final_text = Some(text);
            }
            AsrEvent::Finished => self.saw_finished = true,
            AsrEvent::Error { kind } | AsrEvent::TaskFailed { kind, .. } => {
                self.stream_error = Some(anyhow!("realtime ASR failed ({})", kind.as_str()));
                // Explicit provider failures invalidate the attempt, as in daemon.
                self.final_text = None;
            }
            _ => {}
        }
    }

    pub(crate) fn finish(&mut self) -> Result<String> {
        self.check_recording()?;
        self.terminal = true;
        let result = self.finish_inner();
        // Do not join a network-blocked thread on failure/close. The shared flag
        // interrupts its next poll; the thread owns everything it still needs.
        if result.is_err() {
            self.abort();
        }
        self.worker.take();
        self.pending_pcm = Vec::new();
        result
    }

    fn finish_inner(&mut self) -> Result<String> {
        self.check_cancelled()?;
        self.drain_events();
        self.check_stream_health()?;
        if self.captured_samples == 0 {
            self.abort();
            return Ok(String::new());
        }
        self.flush_pcm()?;
        self.wait_for_stream()?;
        self.check_cancelled()?;
        if !self.saw_finished {
            bail!("ASR returned no task completion");
        }
        // Message segments and partials are previews, never a fallback final.
        // A successful task may omit Final entirely when no speech was found.
        let transcript = self.final_text.take().unwrap_or_default();
        if transcript.trim().is_empty() {
            return Ok(String::new());
        }
        let transcript = backend::apply_script_conversion(self.config.asr.language, &transcript)?;
        self.check_cancelled()?;
        let text = backend::normalize_transcript(&transcript, self.chat);
        self.check_cancelled()?;
        Ok(text)
    }

    fn wait_for_stream(&mut self) -> Result<()> {
        let duration_ms = self.captured_samples * 1_000 / u64::from(SAMPLE_RATE);
        let budget = self.config.asr.connect_timeout_ms * 2
            + self.config.asr.finalize_timeout_ms * 2
            + duration_ms / 4
            + 1_000;
        self.wait_for_stream_until(Instant::now() + Duration::from_millis(budget))
    }

    fn wait_for_stream_until(&mut self, deadline: Instant) -> Result<()> {
        let mut finish_sent = false;
        loop {
            self.check_cancelled()?;
            self.drain_events();
            self.check_stream_health()?;
            if Instant::now() >= deadline {
                self.stream_error = Some(anyhow!("ASR worker finalization timed out"));
                return self.check_stream_health();
            }
            let worker = self
                .worker
                .as_ref()
                .ok_or_else(|| anyhow!("ASR worker unavailable"))?;
            if worker.join.is_finished() {
                break;
            }
            if !finish_sent {
                match worker.control_tx.try_send(AsrControl::Finish) {
                    Ok(()) | Err(TrySendError::Disconnected(_)) => finish_sent = true,
                    Err(TrySendError::Full(_)) => {}
                }
            }
            match worker.event_rx.recv_timeout(POLL_INTERVAL) {
                Ok(event) => self.apply_event(event),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => std::thread::sleep(POLL_INTERVAL),
            }
        }
        self.drain_events();
        let worker = self.worker.take().expect("checked worker");
        match worker.join.join() {
            Ok(Ok(())) => {}
            Ok(Err(error)) => self.stream_error = Some(error),
            Err(_) => self.stream_error = Some(anyhow!("ASR worker panicked")),
        }
        self.check_cancelled()?;
        self.check_stream_health()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.abort();
        // Dropping JoinHandle detaches rather than blocking the JNI close path.
    }
}

#[cfg(test)]
mod tests;
