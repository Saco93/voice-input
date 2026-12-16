use std::{
    borrow::Cow,
    collections::{BTreeMap, VecDeque},
    fmt,
    net::{TcpStream, ToSocketAddrs},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow, bail};
use serde::{
    Deserialize, Deserializer,
    de::{IgnoredAny, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Value, json};
use tungstenite::{
    Message, WebSocket,
    client::IntoClientRequest,
    client_tls_with_config,
    http::{HeaderValue, header::AUTHORIZATION},
    protocol::WebSocketConfig,
    stream::MaybeTlsStream,
};

use crate::{
    backend::Audio3SessionContext,
    backend::{
        ASR_CONTROL_QUEUE_CAPACITY, AsrControl, AsrEvent, AsrSessionHandle, AsrSessionOptions,
        AudioSpec, TimestampDiagnosticsDelta,
    },
    config::{
        AlibabaAudio3Config, Audio3VocabularyTerm, Config, EffectiveAudio3RecognitionControls,
        Language,
    },
    diagnostics::{FailureKind, ProviderErrorCode},
};

#[cfg(feature = "desktop")]
use crate::agent_context::AgentTerminologyCapture;

type Audio3Socket = WebSocket<MaybeTlsStream<TcpStream>>;
type HandshakeResponse = tungstenite::http::Response<Option<Vec<u8>>>;
type Connection = (Audio3Socket, HandshakeResponse);

type SocketResult<T> = std::result::Result<T, Box<tungstenite::Error>>;

trait SocketIo {
    fn send_message(&mut self, message: Message) -> SocketResult<()>;
    fn read_message(&mut self) -> SocketResult<Message>;
    fn close_socket(&mut self) -> SocketResult<()>;
}

impl SocketIo for Audio3Socket {
    fn send_message(&mut self, message: Message) -> SocketResult<()> {
        self.send(message).map_err(Box::new)
    }

    fn read_message(&mut self) -> SocketResult<Message> {
        self.read().map_err(Box::new)
    }

    fn close_socket(&mut self) -> SocketResult<()> {
        self.close(None).map_err(Box::new)
    }
}

trait DeadlineClock {
    type Deadline: Copy;

    fn deadline_after(&self, duration: Duration) -> Self::Deadline;
    fn is_expired(&self, deadline: Self::Deadline) -> bool;
}

#[derive(Clone, Copy)]
struct ProductionClock;

impl DeadlineClock for ProductionClock {
    type Deadline = Instant;

    fn deadline_after(&self, duration: Duration) -> Self::Deadline {
        Instant::now() + duration
    }

    fn is_expired(&self, deadline: Self::Deadline) -> bool {
        Instant::now() > deadline
    }
}

const MAX_CONTROLS_PER_TICK: usize = 8;
const MAX_AUDIO_SENDS_PER_TICK: usize = 8;
const REPLAY_SPEED_MULTIPLIER: f64 = 4.0;
const MAX_REPLAY_SECONDS: u64 = 300;
const MAX_REPLAY_PCM_BYTES: u64 = 10 * 1024 * 1024;
// Complete messages beyond this transport cap are protocol errors. Within the
// cap, timestamp overflow is handled semantically and never drops transcript
// text, so oversized timing arrays can be received and counted as truncated.
const MAX_SERVER_MESSAGE_BYTES: usize = 1024 * 1024;
const MAX_TRANSCRIPT_BYTES: usize = 16 * 1024;
const MAX_TIMED_UNITS_PER_RESULT: usize = 512;
static TASK_SEQUENCE: AtomicU64 = AtomicU64::new(1);

pub(super) fn spawn_session(
    config: &Config,
    options: AsrSessionOptions,
) -> Result<AsrSessionHandle> {
    let (control_tx, control_rx) = mpsc::sync_channel(ASR_CONTROL_QUEUE_CAPACITY);
    let (event_tx, event_rx) = mpsc::channel();
    let abort_flag = Arc::new(AtomicBool::new(false));
    let worker_abort_flag = abort_flag.clone();
    let config = config.clone();

    let join = thread::spawn(move || {
        run_session(
            config,
            options.audio,
            #[cfg(feature = "desktop")]
            options.agent_terminology,
            control_rx,
            worker_abort_flag,
            event_tx,
        )
    });

    Ok(AsrSessionHandle {
        control_tx,
        abort_flag,
        event_rx,
        join,
    })
}

fn run_session(
    config: Config,
    spec: AudioSpec,
    #[cfg(feature = "desktop")] agent_terminology: Option<AgentTerminologyCapture>,
    control_rx: mpsc::Receiver<AsrControl>,
    abort_flag: Arc<AtomicBool>,
    event_tx: mpsc::Sender<AsrEvent>,
) -> Result<()> {
    let audio3 = &config.asr.alibaba_audio3;
    if audio3.api_key.trim().is_empty() {
        bail!("Qwen-Audio-3 ASR requires an API key");
    }

    #[cfg(feature = "desktop")]
    let session_context = {
        let context_wait_budget = Duration::from_millis(config.asr.connect_timeout_ms.min(5_000));
        agent_terminology
            .and_then(|capture| capture.wait_with_abort(&abort_flag, context_wait_budget))
            .and_then(|snapshot| snapshot.select_for_audio3())
    };
    #[cfg(not(feature = "desktop"))]
    let session_context: Option<Audio3SessionContext> = None;

    if abort_flag.load(Ordering::SeqCst) {
        return Ok(());
    }

    run_reconnect_driver(
        &config,
        spec,
        session_context.as_ref(),
        control_rx,
        &abort_flag,
        &event_tx,
        &ProductionClock,
        &mut ProductionSocketFactory,
        &mut ProductionTaskIds,
        &mut ProductionReplayPacer,
    )
}

trait SocketFactory {
    type Socket: SocketIo;

    fn open(
        &mut self,
        audio3: &AlibabaAudio3Config,
        api_key: &str,
        timeout: Duration,
    ) -> Result<Self::Socket>;
}

struct ProductionSocketFactory;

impl SocketFactory for ProductionSocketFactory {
    type Socket = Audio3Socket;

    fn open(
        &mut self,
        audio3: &AlibabaAudio3Config,
        api_key: &str,
        timeout: Duration,
    ) -> Result<Self::Socket> {
        let mut socket = open_socket(audio3, api_key, timeout)?;
        configure_socket(socket.get_mut())?;
        Ok(socket)
    }
}

trait TaskIdSource {
    fn next_task_id(&mut self) -> String;
}

struct ProductionTaskIds;

impl TaskIdSource for ProductionTaskIds {
    fn next_task_id(&mut self) -> String {
        new_task_id()
    }
}

trait ReplayPacer {
    /// Returns false when cancellation was observed while pacing.
    fn pace(&mut self, sample_count: usize, sample_rate_hz: u32, abort_flag: &AtomicBool) -> bool;
}

struct ProductionReplayPacer;

impl ReplayPacer for ProductionReplayPacer {
    fn pace(&mut self, sample_count: usize, sample_rate_hz: u32, abort_flag: &AtomicBool) -> bool {
        if sample_count == 0 || sample_rate_hz == 0 {
            return !abort_flag.load(Ordering::SeqCst);
        }
        let mut remaining = Duration::from_secs_f64(
            sample_count as f64 / f64::from(sample_rate_hz) / REPLAY_SPEED_MULTIPLIER,
        );
        while !remaining.is_zero() {
            if abort_flag.load(Ordering::SeqCst) {
                return false;
            }
            let slice = remaining.min(Duration::from_millis(10));
            thread::sleep(slice);
            remaining = remaining.saturating_sub(slice);
        }
        !abort_flag.load(Ordering::SeqCst)
    }
}

#[derive(Clone, Debug)]
struct PendingPacket {
    samples: Arc<[i16]>,
    enqueued_at: Instant,
}

#[derive(Debug)]
struct RetainedAudio {
    packets: Vec<PendingPacket>,
    sample_count: usize,
    sample_limit: usize,
    replay_enabled: bool,
}

impl RetainedAudio {
    fn new(config: &Config, spec: AudioSpec) -> Self {
        let duration_limit = u64::from(spec.sample_rate_hz)
            .saturating_mul(config.audio.max_duration_secs.min(MAX_REPLAY_SECONDS));
        let byte_limit = MAX_REPLAY_PCM_BYTES / u64::try_from(size_of::<i16>()).unwrap_or(2);
        Self {
            packets: Vec::new(),
            sample_count: 0,
            sample_limit: usize::try_from(duration_limit.min(byte_limit)).unwrap_or(usize::MAX),
            replay_enabled: true,
        }
    }

    fn retain(&mut self, packet: PendingPacket) {
        if !self.replay_enabled {
            return;
        }
        let Some(next_count) = self.sample_count.checked_add(packet.samples.len()) else {
            self.disable();
            return;
        };
        if next_count > self.sample_limit {
            self.disable();
            return;
        }
        self.sample_count = next_count;
        self.packets.push(packet);
    }

    fn disable(&mut self) {
        self.replay_enabled = false;
        self.sample_count = 0;
        self.packets.clear();
    }

    fn take_replay_queue(&mut self) -> Option<VecDeque<PendingPacket>> {
        self.replay_enabled.then(|| {
            self.sample_count = 0;
            std::mem::take(&mut self.packets).into()
        })
    }
}

#[derive(Default)]
struct ReconnectAggregate {
    attempted: u64,
    succeeded: u64,
    replay_packet_count: u64,
    replay_sample_count: u64,
    terminal_failure_kind: Option<FailureKind>,
}

impl ReconnectAggregate {
    fn emit(&self, event_tx: &mpsc::Sender<AsrEvent>) {
        let _ = event_tx.send(AsrEvent::StreamingReconnect {
            attempted: self.attempted,
            succeeded: self.succeeded,
            replay_packet_count: self.replay_packet_count,
            replay_sample_count: self.replay_sample_count,
            terminal_failure_kind: self.terminal_failure_kind,
        });
    }

    fn fail(&mut self, event_tx: &mpsc::Sender<AsrEvent>) {
        self.terminal_failure_kind = Some(FailureKind::Connection);
        self.emit(event_tx);
        let _ = event_tx.send(AsrEvent::Error {
            kind: FailureKind::Connection,
        });
    }
}

enum ActiveAttemptOutcome {
    Completed,
    Cancelled,
    Disconnected { reconnect_allowed: bool },
}

#[allow(clippy::too_many_arguments)]
fn run_reconnect_driver<F, I, P, C>(
    config: &Config,
    spec: AudioSpec,
    session_context: Option<&Audio3SessionContext>,
    control_rx: mpsc::Receiver<AsrControl>,
    abort_flag: &AtomicBool,
    event_tx: &mpsc::Sender<AsrEvent>,
    clock: &C,
    factory: &mut F,
    task_ids: &mut I,
    pacer: &mut P,
) -> Result<()>
where
    F: SocketFactory,
    I: TaskIdSource,
    P: ReplayPacer,
    C: DeadlineClock,
{
    if abort_flag.load(Ordering::SeqCst) {
        return Ok(());
    }
    let audio3 = &config.asr.alibaba_audio3;
    let connect_timeout = Duration::from_millis(config.asr.connect_timeout_ms);
    // The bounded capture queue holds roughly 16 seconds. Keep replacement
    // establishment below that window so live capture cannot overflow while
    // the synchronous TCP/TLS handshake is in progress.
    let replacement_connect_timeout = connect_timeout.min(Duration::from_secs(5));
    let startup_deadline = clock.deadline_after(connect_timeout);
    let initial_task_id = task_ids.next_task_id();
    let mut socket = factory.open(audio3, &audio3.api_key, connect_timeout)?;
    if abort_flag.load(Ordering::SeqCst) {
        let _ = socket.close_socket();
        return Ok(());
    }
    if !start_task(
        &mut socket,
        clock,
        config,
        spec,
        session_context,
        &initial_task_id,
        startup_deadline,
        abort_flag,
        event_tx,
        None,
    )? {
        return Ok(());
    }
    let _ = event_tx.send(AsrEvent::Ready);

    let mut retained = RetainedAudio::new(config, spec);
    let mut pending = VecDeque::new();
    let mut finish_requested = false;
    let mut reconnect = ReconnectAggregate::default();
    let mut task_id = initial_task_id;
    let mut replacement = false;

    loop {
        match run_active_attempt(
            &mut socket,
            clock,
            config,
            spec,
            &task_id,
            &control_rx,
            abort_flag,
            event_tx,
            &mut pending,
            &mut finish_requested,
            (!replacement).then_some(&mut retained),
            replacement,
            pacer,
            &mut reconnect,
        )? {
            ActiveAttemptOutcome::Completed => {
                if reconnect.attempted > 0 {
                    reconnect.emit(event_tx);
                }
                return Ok(());
            }
            ActiveAttemptOutcome::Cancelled => return Ok(()),
            ActiveAttemptOutcome::Disconnected { reconnect_allowed } => {
                if !reconnect_allowed {
                    let _ = socket.close_socket();
                    if replacement {
                        reconnect.fail(event_tx);
                    } else {
                        let _ = event_tx.send(AsrEvent::Error {
                            kind: FailureKind::Connection,
                        });
                    }
                    bail!("Qwen-Audio-3 connection interrupted after finish-task");
                }
            }
        }

        let _ = socket.close_socket();
        if replacement {
            reconnect.fail(event_tx);
            bail!("Qwen-Audio-3 replacement connection interrupted");
        }
        let Some(replay_queue) = retained.take_replay_queue() else {
            let _ = event_tx.send(AsrEvent::Error {
                kind: FailureKind::Connection,
            });
            bail!("Qwen-Audio-3 connection interrupted after replay retention was disabled");
        };

        reconnect.attempted = 1;
        reconnect.emit(event_tx);
        let _ = event_tx.send(AsrEvent::TranscriptReset);
        let _ = event_tx.send(AsrEvent::RealtimeRestarting);
        if abort_flag.load(Ordering::SeqCst) {
            return Ok(());
        }

        pending = replay_queue;
        drain_controls(&control_rx, &mut pending, &mut finish_requested, None)?;
        let replacement_deadline = clock.deadline_after(replacement_connect_timeout);
        let opened = factory.open(audio3, &audio3.api_key, replacement_connect_timeout);
        if abort_flag.load(Ordering::SeqCst) {
            if let Ok(mut socket) = opened {
                let _ = socket.close_socket();
            }
            return Ok(());
        }
        let mut replacement_socket = match opened {
            Ok(socket) => socket,
            Err(_) => {
                reconnect.fail(event_tx);
                bail!("Qwen-Audio-3 replacement connection failed");
            }
        };
        drain_controls(&control_rx, &mut pending, &mut finish_requested, None)?;
        let replacement_task_id = task_ids.next_task_id();
        if replacement_task_id == task_id {
            let _ = replacement_socket.close_socket();
            reconnect.fail(event_tx);
            bail!("Qwen-Audio-3 replacement task ID was not distinct");
        }
        let started = start_task(
            &mut replacement_socket,
            clock,
            config,
            spec,
            session_context,
            &replacement_task_id,
            replacement_deadline,
            abort_flag,
            event_tx,
            Some((&control_rx, &mut pending, &mut finish_requested)),
        );
        match started {
            Ok(true) => {}
            Ok(false) => return Ok(()),
            Err(error) => {
                let _ = replacement_socket.close_socket();
                // start_task reports provider task failures itself. Preserve
                // that classification instead of emitting a second, false
                // connection error.
                if !error
                    .to_string()
                    .starts_with("Qwen-Audio-3 streaming ASR failed")
                {
                    reconnect.fail(event_tx);
                }
                return Err(error).context("Qwen-Audio-3 replacement startup failed");
            }
        }
        reconnect.succeeded = 1;
        reconnect.emit(event_tx);
        let _ = event_tx.send(AsrEvent::RealtimeRestarted);
        socket = replacement_socket;
        task_id = replacement_task_id;
        replacement = true;
    }
}

#[allow(clippy::too_many_arguments)]
fn start_task<S: SocketIo, C: DeadlineClock>(
    socket: &mut S,
    clock: &C,
    config: &Config,
    spec: AudioSpec,
    session_context: Option<&Audio3SessionContext>,
    task_id: &str,
    startup_deadline: C::Deadline,
    abort_flag: &AtomicBool,
    event_tx: &mpsc::Sender<AsrEvent>,
    mut replacement_controls: Option<(
        &mpsc::Receiver<AsrControl>,
        &mut VecDeque<PendingPacket>,
        &mut bool,
    )>,
) -> Result<bool> {
    if abort_flag.load(Ordering::SeqCst) {
        let _ = socket.close_socket();
        return Ok(false);
    }
    if let Some((control_rx, pending, finish_requested)) = replacement_controls.as_mut() {
        drain_controls(control_rx, pending, finish_requested, None)?;
    }
    if abort_flag.load(Ordering::SeqCst) {
        let _ = socket.close_socket();
        return Ok(false);
    }
    let audio3 = &config.asr.alibaba_audio3;
    if spec.sample_rate_hz != 16_000 {
        bail!("Qwen-Audio-3 Message requires 16000 Hz audio");
    }
    let recognition = audio3.effective_recognition_controls();
    socket
        .send_message(Message::Text(
            run_task_envelope(
                task_id,
                &audio3.model,
                spec,
                Audio3RequestControls {
                    language: config.asr.language,
                    language_hints_enabled: audio3.language_hints_enabled,
                    heartbeat_enabled: audio3.heartbeat_enabled,
                    recognition,
                    vocabulary: &audio3.vocabulary,
                    session_context,
                },
            )
            .to_string(),
        ))
        .context("failed to send Qwen-Audio-3 run-task")?;
    if session_context.is_some_and(|context| !context.messages.is_empty()) {
        let _ = event_tx.send(AsrEvent::SessionContextSent);
    }

    loop {
        if abort_flag.load(Ordering::SeqCst) {
            let _ = socket.close_socket();
            return Ok(false);
        }
        if let Some((control_rx, pending, finish_requested)) = replacement_controls.as_mut() {
            drain_controls(control_rx, pending, finish_requested, None)?;
        }
        if clock.is_expired(startup_deadline) {
            let _ = socket.close_socket();
            bail!("Qwen-Audio-3 task-started timed out");
        }
        match socket.read_message() {
            Ok(Message::Close(_)) => bail!("Qwen-Audio-3 websocket closed before task-started"),
            Ok(message) => match parse_server_event(message, task_id)? {
                Some(ServerEvent::TaskStarted) => return Ok(true),
                Some(ServerEvent::TaskFailed {
                    kind,
                    provider_error_code,
                }) => {
                    return report_task_failure(event_tx, kind, provider_error_code).map(|_| false);
                }
                Some(_) => bail!("Qwen-Audio-3 server event arrived before task-started"),
                None => {}
            },
            Err(error) if socket_error_is_polling(&error) => {}
            Err(error) => return Err(error).context("failed to read Qwen-Audio-3 websocket"),
        }
    }
}

fn drain_controls(
    control_rx: &mpsc::Receiver<AsrControl>,
    pending: &mut VecDeque<PendingPacket>,
    finish_requested: &mut bool,
    mut retained: Option<&mut RetainedAudio>,
) -> Result<()> {
    if *finish_requested {
        return Ok(());
    }
    for _ in 0..MAX_CONTROLS_PER_TICK {
        match control_rx.try_recv() {
            Ok(AsrControl::AppendPcm16 {
                samples,
                enqueued_at,
            }) => {
                let packet = PendingPacket {
                    samples: Arc::from(samples),
                    enqueued_at,
                };
                if let Some(retained) = retained.as_deref_mut() {
                    retained.retain(packet.clone());
                }
                pending.push_back(packet);
            }
            Ok(AsrControl::Finish) => {
                *finish_requested = true;
                break;
            }
            Err(mpsc::TryRecvError::Empty) => break,
            Err(mpsc::TryRecvError::Disconnected) => {
                bail!("Qwen-Audio-3 control channel disconnected before finish")
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_active_attempt<S: SocketIo, C: DeadlineClock, P: ReplayPacer>(
    socket: &mut S,
    clock: &C,
    config: &Config,
    spec: AudioSpec,
    task_id: &str,
    control_rx: &mpsc::Receiver<AsrControl>,
    abort_flag: &AtomicBool,
    event_tx: &mpsc::Sender<AsrEvent>,
    pending: &mut VecDeque<PendingPacket>,
    finish_requested: &mut bool,
    mut retained: Option<&mut RetainedAudio>,
    replacement: bool,
    pacer: &mut P,
    reconnect: &mut ReconnectAggregate,
) -> Result<ActiveAttemptOutcome> {
    let mut finish_sent = false;
    let mut finalize_deadline = None;
    let mut assembler = MessageTranscriptAssembler::default();
    let mut audio_packet_count = 0_u64;
    let mut audio_sample_count = 0_u64;
    let mut max_audio_queue_delay_ms = 0_u64;
    let mut last_audio_queue_delay_ms = 0_u64;
    let mut replaying = replacement;

    loop {
        if abort_flag.load(Ordering::SeqCst) {
            let _ = socket.close_socket();
            return Ok(ActiveAttemptOutcome::Cancelled);
        }
        if !finish_sent {
            drain_controls(
                control_rx,
                pending,
                finish_requested,
                retained.as_deref_mut(),
            )?;
        }

        for _ in 0..MAX_AUDIO_SENDS_PER_TICK {
            let Some(packet) = pending.front() else {
                if replaying {
                    replaying = false;
                    reconnect.emit(event_tx);
                }
                break;
            };
            match socket.send_message(Message::Binary(pcm16_le_bytes(&packet.samples))) {
                Ok(()) => {
                    let packet = pending.pop_front().expect("pending packet disappeared");
                    let queue_delay_ms = duration_ms(packet.enqueued_at.elapsed());
                    audio_packet_count = audio_packet_count.saturating_add(1);
                    audio_sample_count = audio_sample_count
                        .saturating_add(u64::try_from(packet.samples.len()).unwrap_or(u64::MAX));
                    max_audio_queue_delay_ms = max_audio_queue_delay_ms.max(queue_delay_ms);
                    last_audio_queue_delay_ms = queue_delay_ms;
                    if replaying {
                        reconnect.replay_packet_count =
                            reconnect.replay_packet_count.saturating_add(1);
                        reconnect.replay_sample_count =
                            reconnect.replay_sample_count.saturating_add(
                                u64::try_from(packet.samples.len()).unwrap_or(u64::MAX),
                            );
                        if !pacer.pace(packet.samples.len(), spec.sample_rate_hz, abort_flag) {
                            let _ = socket.close_socket();
                            return Ok(ActiveAttemptOutcome::Cancelled);
                        }
                    }
                }
                Err(error) if socket_error_is_polling(&error) => break,
                Err(error) if socket_error_is_disconnect(&error) && !finish_sent => {
                    return Ok(ActiveAttemptOutcome::Disconnected {
                        reconnect_allowed: true,
                    });
                }
                Err(error) => return Err(error).context("failed to send Qwen-Audio-3 PCM"),
            }
        }

        if *finish_requested && pending.is_empty() && !finish_sent {
            match socket.send_message(Message::Text(finish_task_envelope(task_id).to_string())) {
                Ok(()) => {
                    let _ = event_tx.send(AsrEvent::AudioDeliveryCompleted {
                        packet_count: audio_packet_count,
                        sample_count: audio_sample_count,
                        max_queue_delay_ms: max_audio_queue_delay_ms,
                        last_queue_delay_ms: last_audio_queue_delay_ms,
                    });
                    finish_sent = true;
                    finalize_deadline = Some(
                        clock.deadline_after(Duration::from_millis(config.asr.finalize_timeout_ms)),
                    );
                }
                Err(error) if socket_error_is_polling(&error) => {}
                Err(error) if socket_error_is_disconnect(&error) => {
                    return Ok(ActiveAttemptOutcome::Disconnected {
                        reconnect_allowed: true,
                    });
                }
                Err(error) => {
                    return Err(error).context("failed to send Qwen-Audio-3 finish-task");
                }
            }
        }

        match socket.read_message() {
            Ok(Message::Close(_)) => {
                return Ok(ActiveAttemptOutcome::Disconnected {
                    reconnect_allowed: !finish_sent,
                });
            }
            Ok(message) => {
                let parsed = parse_server_event(message, task_id).inspect_err(|_| {
                    let _ = event_tx.send(AsrEvent::Error {
                        kind: FailureKind::Protocol,
                    });
                })?;
                if let Some(event) = parsed {
                    match event {
                        ServerEvent::TaskStarted => {
                            bail!("Qwen-Audio-3 server sent duplicate task-started event")
                        }
                        ServerEvent::ResultGenerated {
                            text,
                            sentence_id,
                            sentence_final,
                            timestamp_summary,
                        } => {
                            let _ = event_tx.send(AsrEvent::TimestampDiagnostics {
                                delta: timestamp_summary.into(),
                            });
                            let update = assembler
                                .apply_result(sentence_id, text, sentence_final)
                                .inspect_err(|_| {
                                    let _ = event_tx.send(AsrEvent::Error {
                                        kind: FailureKind::Protocol,
                                    });
                                })?;
                            if let Some(update) = update {
                                let _ = event_tx.send(update);
                            }
                        }
                        ServerEvent::TaskFinished => {
                            let final_text = assembler.finish();
                            if !final_text.is_empty() {
                                let _ = event_tx.send(AsrEvent::Final { text: final_text });
                            }
                            let _ = event_tx.send(AsrEvent::Finished);
                            let _ = socket.close_socket();
                            return Ok(ActiveAttemptOutcome::Completed);
                        }
                        ServerEvent::TaskFailed {
                            kind,
                            provider_error_code,
                        } => {
                            return report_task_failure(event_tx, kind, provider_error_code)
                                .map(|_| ActiveAttemptOutcome::Completed);
                        }
                    }
                }
            }
            Err(error) if socket_error_is_polling(&error) => {}
            Err(error) if socket_error_is_disconnect(&error) => {
                return Ok(ActiveAttemptOutcome::Disconnected {
                    reconnect_allowed: !finish_sent,
                });
            }
            Err(error) => return Err(error).context("failed to read Qwen-Audio-3 websocket"),
        }

        if finalize_deadline.is_some_and(|deadline| clock.is_expired(deadline)) {
            let _ = socket.close_socket();
            bail!("Qwen-Audio-3 finalization timed out");
        }
    }
}

#[cfg(test)]
struct EstablishedSession<'a, D> {
    config: &'a Config,
    spec: AudioSpec,
    task_id: &'a str,
    startup_deadline: D,
    control_rx: mpsc::Receiver<AsrControl>,
    abort_flag: &'a AtomicBool,
    event_tx: &'a mpsc::Sender<AsrEvent>,
}

#[cfg(test)]
fn run_established_socket<S: SocketIo, C: DeadlineClock>(
    socket: &mut S,
    clock: &C,
    session: EstablishedSession<'_, C::Deadline>,
) -> Result<()> {
    let EstablishedSession {
        config,
        spec,
        task_id,
        startup_deadline,
        control_rx,
        abort_flag,
        event_tx,
    } = session;
    if !start_task(
        socket,
        clock,
        config,
        spec,
        None,
        task_id,
        startup_deadline,
        abort_flag,
        event_tx,
        None,
    )? {
        return Ok(());
    }
    let _ = event_tx.send(AsrEvent::Ready);
    match run_active_attempt(
        socket,
        clock,
        config,
        spec,
        task_id,
        &control_rx,
        abort_flag,
        event_tx,
        &mut VecDeque::new(),
        &mut false,
        None,
        false,
        &mut ProductionReplayPacer,
        &mut ReconnectAggregate::default(),
    )? {
        ActiveAttemptOutcome::Completed | ActiveAttemptOutcome::Cancelled => Ok(()),
        ActiveAttemptOutcome::Disconnected { .. } => {
            bail!("Qwen-Audio-3 websocket closed before task completion")
        }
    }
}

fn socket_error_is_polling(error: &tungstenite::Error) -> bool {
    matches!(
        error,
        tungstenite::Error::Io(error)
            if error.kind() == std::io::ErrorKind::WouldBlock
                || error.kind() == std::io::ErrorKind::TimedOut
    )
}

fn socket_error_is_disconnect(error: &tungstenite::Error) -> bool {
    matches!(
        error,
        tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed
    ) || matches!(
        error,
        tungstenite::Error::Io(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::UnexpectedEof
                    | std::io::ErrorKind::NotConnected
            )
    )
}

fn report_task_failure(
    event_tx: &mpsc::Sender<AsrEvent>,
    kind: FailureKind,
    provider_error_code: Option<ProviderErrorCode>,
) -> Result<()> {
    let _ = event_tx.send(AsrEvent::TaskFailed {
        kind,
        provider_error_code,
    });
    bail!("Qwen-Audio-3 streaming ASR failed ({})", kind.as_str())
}

fn open_socket(
    audio3: &AlibabaAudio3Config,
    api_key: &str,
    timeout: Duration,
) -> Result<Audio3Socket> {
    let request = websocket_request_for_config(audio3, api_key)?;
    let websocket_config = WebSocketConfig {
        max_message_size: Some(MAX_SERVER_MESSAGE_BYTES),
        max_frame_size: Some(MAX_SERVER_MESSAGE_BYTES),
        ..WebSocketConfig::default()
    };
    let (socket, _) = connect_with_timeout(request, timeout, websocket_config)?;
    Ok(socket)
}

fn websocket_request_for_config(
    audio3: &AlibabaAudio3Config,
    api_key: &str,
) -> Result<tungstenite::http::Request<()>> {
    let endpoint = audio3.streaming_endpoint()?;
    websocket_request(&endpoint, api_key)
}

fn websocket_request(endpoint: &str, api_key: &str) -> Result<tungstenite::http::Request<()>> {
    let mut request = endpoint
        .into_client_request()
        .map_err(|_| anyhow!("failed to build Qwen-Audio-3 websocket request"))?;
    request.headers_mut().insert(
        AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {}", api_key.trim()))
            .map_err(|_| anyhow!("Alibaba API key contains an invalid header value"))?,
    );
    Ok(request)
}

fn connect_with_timeout(
    request: tungstenite::http::Request<()>,
    timeout: Duration,
    websocket_config: WebSocketConfig,
) -> Result<Connection> {
    let uri = request.uri();
    let host = uri
        .host()
        .ok_or_else(|| anyhow!("ASR endpoint is missing a host"))?;
    let host = if host.starts_with('[') && host.ends_with(']') {
        &host[1..host.len() - 1]
    } else {
        host
    };
    let port = uri.port_u16().unwrap_or_else(|| {
        if uri.scheme_str() == Some("ws") {
            80
        } else {
            443
        }
    });
    let address = (host, port)
        .to_socket_addrs()
        .map_err(|_| anyhow!("failed to resolve Qwen-Audio-3 endpoint"))?
        .next()
        .ok_or_else(|| anyhow!("Qwen-Audio-3 endpoint resolved to no addresses"))?;
    let stream = TcpStream::connect_timeout(&address, timeout)
        .map_err(|_| anyhow!("failed to connect to Qwen-Audio-3 endpoint"))?;
    stream.set_nodelay(true).ok();
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|_| anyhow!("failed to configure Qwen-Audio-3 websocket transport"))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|_| anyhow!("failed to configure Qwen-Audio-3 websocket transport"))?;

    match client_tls_with_config(request, stream, Some(websocket_config), None) {
        Ok(value) => Ok(value),
        Err(tungstenite::HandshakeError::Failure(error)) => {
            Err(sanitize_websocket_handshake_failure(error))
        }
        Err(tungstenite::HandshakeError::Interrupted(_)) => {
            bail!("unexpected interrupted Qwen-Audio-3 websocket handshake")
        }
    }
}

fn sanitize_websocket_handshake_failure<E>(_error: E) -> anyhow::Error {
    anyhow!("Qwen-Audio-3 websocket handshake failed")
}

fn configure_socket(stream: &mut MaybeTlsStream<TcpStream>) -> Result<()> {
    let read_timeout = Some(Duration::from_millis(50));
    let write_timeout = Some(Duration::from_secs(5));
    match stream {
        MaybeTlsStream::Plain(tcp) => {
            tcp.set_read_timeout(read_timeout)?;
            tcp.set_write_timeout(write_timeout)?;
        }
        MaybeTlsStream::Rustls(tls) => {
            let tcp = tls.get_mut();
            tcp.set_read_timeout(read_timeout)?;
            tcp.set_write_timeout(write_timeout)?;
        }
        _ => {}
    }
    Ok(())
}

struct Audio3RequestControls<'a> {
    language: Language,
    language_hints_enabled: bool,
    heartbeat_enabled: bool,
    recognition: EffectiveAudio3RecognitionControls,
    vocabulary: &'a [Audio3VocabularyTerm],
    session_context: Option<&'a Audio3SessionContext>,
}

fn run_task_envelope(
    task_id: &str,
    model: &str,
    spec: AudioSpec,
    controls: Audio3RequestControls<'_>,
) -> Value {
    let Audio3RequestControls {
        language,
        language_hints_enabled,
        heartbeat_enabled,
        recognition,
        vocabulary,
        session_context,
    } = controls;
    let mut envelope = json!({
        "header": {
            "action": "run-task",
            "task_id": task_id,
            "streaming": "duplex"
        },
        "payload": {
            "task_group": "audio",
            "task": "asr",
            "function": "recognition",
            "model": model,
            "input": {},
            "parameters": {
                "format": "pcm",
                "sample_rate": spec.sample_rate_hz,
                "heartbeat": heartbeat_enabled,
                "max_sentence_silence": recognition.max_sentence_silence_ms,
                "intermediate_result_enabled": true,
                "disfluency_removal_enabled": true
            }
        }
    });
    if let Some(threshold) = recognition.speech_noise_threshold {
        envelope["payload"]["parameters"]["speech_noise_threshold"] = json!(threshold);
    }
    if language_hints_enabled {
        envelope["payload"]["parameters"]["language_hints"] = super::language_hints(language);
    }
    if let Some(vocabulary) = super::vocabulary_value(vocabulary) {
        envelope["payload"]["parameters"]["vocabulary"] = vocabulary;
    }
    if let Some(context) = session_context.filter(|context| !context.messages.is_empty()) {
        envelope["payload"]["input"]["context"] = Value::Array(context.messages.clone());
    }
    envelope
}

fn finish_task_envelope(task_id: &str) -> Value {
    json!({
        "header": {
            "action": "finish-task",
            "task_id": task_id,
            "streaming": "duplex"
        },
        "payload": {
            "input": {}
        }
    })
}

fn pcm16_le_bytes(samples: &[i16]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

fn new_task_id() -> String {
    let sequence = u128::from(TASK_SEQUENCE.fetch_add(1, Ordering::Relaxed));
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let process = u128::from(std::process::id()) << 64;
    let value = timestamp ^ process ^ sequence;
    let hex = format!("{value:032x}");
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Audio3TimestampSummary {
    timestamp_bearing_result_count: u64,
    accepted_timed_unit_count: u64,
    result_with_rejected_timestamp_metadata_count: u64,
    truncated_timed_unit_count: u64,
    latest_valid_audio_end_ms: Option<u64>,
}

impl From<Audio3TimestampSummary> for TimestampDiagnosticsDelta {
    fn from(summary: Audio3TimestampSummary) -> Self {
        Self {
            timestamp_bearing_result_count: summary.timestamp_bearing_result_count,
            accepted_timed_unit_count: summary.accepted_timed_unit_count,
            result_with_rejected_timestamp_metadata_count: summary
                .result_with_rejected_timestamp_metadata_count,
            truncated_timed_unit_count: summary.truncated_timed_unit_count,
            latest_valid_audio_end_ms: summary.latest_valid_audio_end_ms,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TimedRange {
    begin_ms: u64,
    end_ms: u64,
}

#[derive(Debug, PartialEq, Eq)]
enum ServerEvent {
    TaskStarted,
    ResultGenerated {
        text: String,
        sentence_id: Option<u64>,
        sentence_final: bool,
        timestamp_summary: Audio3TimestampSummary,
    },
    TaskFinished,
    TaskFailed {
        kind: FailureKind,
        provider_error_code: Option<ProviderErrorCode>,
    },
}

#[derive(Deserialize)]
struct BorrowedEventEnvelope<'a> {
    #[serde(borrow)]
    header: BorrowedEventHeader<'a>,
}

#[derive(Deserialize)]
struct BorrowedEventHeader<'a> {
    #[serde(borrow)]
    event: Cow<'a, str>,
    #[serde(borrow)]
    task_id: Cow<'a, str>,
}

#[derive(Deserialize)]
struct BorrowedResultEnvelope<'a> {
    #[serde(borrow)]
    payload: BorrowedResultPayload<'a>,
}

#[derive(Deserialize)]
struct BorrowedResultPayload<'a> {
    #[serde(borrow)]
    output: BorrowedResultOutput<'a>,
}

#[derive(Deserialize)]
struct BorrowedResultOutput<'a> {
    #[serde(borrow)]
    sentence: BorrowedSentence<'a>,
}

#[derive(Clone, Copy, Default)]
struct LooseBool(bool);

impl<'de> Deserialize<'de> for LooseBool {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct LooseBoolVisitor;

        impl<'de> Visitor<'de> for LooseBoolVisitor {
            type Value = LooseBool;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a boolean")
            }

            fn visit_bool<E>(self, value: bool) -> std::result::Result<Self::Value, E> {
                Ok(LooseBool(value))
            }

            fn visit_none<E>(self) -> std::result::Result<Self::Value, E> {
                Ok(LooseBool(false))
            }

            fn visit_unit<E>(self) -> std::result::Result<Self::Value, E> {
                Ok(LooseBool(false))
            }

            fn visit_some<D>(self, deserializer: D) -> std::result::Result<Self::Value, D::Error>
            where
                D: Deserializer<'de>,
            {
                deserializer.deserialize_any(self)
            }

            fn visit_i64<E>(self, _: i64) -> std::result::Result<Self::Value, E> {
                Ok(LooseBool(false))
            }

            fn visit_u64<E>(self, _: u64) -> std::result::Result<Self::Value, E> {
                Ok(LooseBool(false))
            }

            fn visit_f64<E>(self, _: f64) -> std::result::Result<Self::Value, E> {
                Ok(LooseBool(false))
            }

            fn visit_str<E>(self, _: &str) -> std::result::Result<Self::Value, E> {
                Ok(LooseBool(false))
            }

            fn visit_string<E>(self, _: String) -> std::result::Result<Self::Value, E> {
                Ok(LooseBool(false))
            }

            fn visit_seq<A>(self, mut sequence: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                while sequence.next_element::<IgnoredAny>()?.is_some() {}
                Ok(LooseBool(false))
            }

            fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(LooseBool(false))
            }
        }

        deserializer.deserialize_any(LooseBoolVisitor)
    }
}

#[derive(Debug, Clone, Copy, Default)]
enum NumericField {
    #[default]
    Missing,
    Null,
    Integer(u64),
    Invalid,
}

impl<'de> Deserialize<'de> for NumericField {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct NumericFieldVisitor;

        impl<'de> Visitor<'de> for NumericFieldVisitor {
            type Value = NumericField;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an unsigned integer or null")
            }

            fn visit_u64<E>(self, value: u64) -> std::result::Result<Self::Value, E> {
                Ok(NumericField::Integer(value))
            }

            fn visit_i64<E>(self, value: i64) -> std::result::Result<Self::Value, E> {
                Ok(u64::try_from(value)
                    .map(NumericField::Integer)
                    .unwrap_or(NumericField::Invalid))
            }

            fn visit_none<E>(self) -> std::result::Result<Self::Value, E> {
                Ok(NumericField::Null)
            }

            fn visit_unit<E>(self) -> std::result::Result<Self::Value, E> {
                Ok(NumericField::Null)
            }

            fn visit_some<D>(self, deserializer: D) -> std::result::Result<Self::Value, D::Error>
            where
                D: Deserializer<'de>,
            {
                deserializer.deserialize_any(self)
            }

            fn visit_bool<E>(self, _: bool) -> std::result::Result<Self::Value, E> {
                Ok(NumericField::Invalid)
            }

            fn visit_f64<E>(self, _: f64) -> std::result::Result<Self::Value, E> {
                Ok(NumericField::Invalid)
            }

            fn visit_str<E>(self, _: &str) -> std::result::Result<Self::Value, E> {
                Ok(NumericField::Invalid)
            }

            fn visit_string<E>(self, _: String) -> std::result::Result<Self::Value, E> {
                Ok(NumericField::Invalid)
            }

            fn visit_seq<A>(self, mut sequence: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                while sequence.next_element::<IgnoredAny>()?.is_some() {}
                Ok(NumericField::Invalid)
            }

            fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(NumericField::Invalid)
            }
        }

        deserializer.deserialize_any(NumericFieldVisitor)
    }
}

enum TimedUnitField {
    Begin,
    End,
    Other,
}

impl<'de> Deserialize<'de> for TimedUnitField {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct TimedUnitFieldVisitor;

        impl Visitor<'_> for TimedUnitFieldVisitor {
            type Value = TimedUnitField;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a timed-unit field")
            }

            fn visit_str<E>(self, value: &str) -> std::result::Result<Self::Value, E> {
                Ok(match value {
                    "begin_time" => TimedUnitField::Begin,
                    "end_time" => TimedUnitField::End,
                    _ => TimedUnitField::Other,
                })
            }
        }

        deserializer.deserialize_identifier(TimedUnitFieldVisitor)
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct TimedUnitCandidate {
    object_shape: bool,
    duplicate_timing_field: bool,
    begin: NumericField,
    end: NumericField,
}

impl<'de> Deserialize<'de> for TimedUnitCandidate {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct TimedUnitVisitor;

        impl<'de> Visitor<'de> for TimedUnitVisitor {
            type Value = TimedUnitCandidate;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a timed-unit object")
            }

            fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut candidate = TimedUnitCandidate {
                    object_shape: true,
                    ..TimedUnitCandidate::default()
                };
                let mut begin_seen = false;
                let mut end_seen = false;
                while let Some(field) = map.next_key::<TimedUnitField>()? {
                    match field {
                        TimedUnitField::Begin if !begin_seen => {
                            begin_seen = true;
                            candidate.begin = map.next_value()?;
                        }
                        TimedUnitField::End if !end_seen => {
                            end_seen = true;
                            candidate.end = map.next_value()?;
                        }
                        TimedUnitField::Begin | TimedUnitField::End => {
                            candidate.duplicate_timing_field = true;
                            map.next_value::<IgnoredAny>()?;
                        }
                        TimedUnitField::Other => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(candidate)
            }

            fn visit_none<E>(self) -> std::result::Result<Self::Value, E> {
                Ok(TimedUnitCandidate::default())
            }

            fn visit_unit<E>(self) -> std::result::Result<Self::Value, E> {
                Ok(TimedUnitCandidate::default())
            }

            fn visit_bool<E>(self, _: bool) -> std::result::Result<Self::Value, E> {
                Ok(TimedUnitCandidate::default())
            }

            fn visit_i64<E>(self, _: i64) -> std::result::Result<Self::Value, E> {
                Ok(TimedUnitCandidate::default())
            }

            fn visit_u64<E>(self, _: u64) -> std::result::Result<Self::Value, E> {
                Ok(TimedUnitCandidate::default())
            }

            fn visit_f64<E>(self, _: f64) -> std::result::Result<Self::Value, E> {
                Ok(TimedUnitCandidate::default())
            }

            fn visit_str<E>(self, _: &str) -> std::result::Result<Self::Value, E> {
                Ok(TimedUnitCandidate::default())
            }

            fn visit_string<E>(self, _: String) -> std::result::Result<Self::Value, E> {
                Ok(TimedUnitCandidate::default())
            }

            fn visit_seq<A>(self, mut sequence: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                while sequence.next_element::<IgnoredAny>()?.is_some() {}
                Ok(TimedUnitCandidate::default())
            }
        }

        deserializer.deserialize_any(TimedUnitVisitor)
    }
}

#[derive(Debug, Default)]
struct BoundedTimedUnits {
    array_shape: bool,
    candidates: Vec<TimedUnitCandidate>,
    truncated_count: u64,
}

impl<'de> Deserialize<'de> for BoundedTimedUnits {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct BoundedTimedUnitsVisitor;

        impl<'de> Visitor<'de> for BoundedTimedUnitsVisitor {
            type Value = BoundedTimedUnits;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a timed-unit array")
            }

            fn visit_seq<A>(self, mut sequence: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut units = BoundedTimedUnits {
                    array_shape: true,
                    candidates: Vec::with_capacity(
                        sequence
                            .size_hint()
                            .unwrap_or_default()
                            .min(MAX_TIMED_UNITS_PER_RESULT),
                    ),
                    truncated_count: 0,
                };
                while units.candidates.len() < MAX_TIMED_UNITS_PER_RESULT {
                    let Some(candidate) = sequence.next_element::<TimedUnitCandidate>()? else {
                        return Ok(units);
                    };
                    units.candidates.push(candidate);
                }
                while sequence.next_element::<IgnoredAny>()?.is_some() {
                    units.truncated_count = units.truncated_count.saturating_add(1);
                }
                Ok(units)
            }

            fn visit_none<E>(self) -> std::result::Result<Self::Value, E> {
                Ok(BoundedTimedUnits::default())
            }

            fn visit_unit<E>(self) -> std::result::Result<Self::Value, E> {
                Ok(BoundedTimedUnits::default())
            }

            fn visit_bool<E>(self, _: bool) -> std::result::Result<Self::Value, E> {
                Ok(BoundedTimedUnits::default())
            }

            fn visit_i64<E>(self, _: i64) -> std::result::Result<Self::Value, E> {
                Ok(BoundedTimedUnits::default())
            }

            fn visit_u64<E>(self, _: u64) -> std::result::Result<Self::Value, E> {
                Ok(BoundedTimedUnits::default())
            }

            fn visit_f64<E>(self, _: f64) -> std::result::Result<Self::Value, E> {
                Ok(BoundedTimedUnits::default())
            }

            fn visit_str<E>(self, _: &str) -> std::result::Result<Self::Value, E> {
                Ok(BoundedTimedUnits::default())
            }

            fn visit_string<E>(self, _: String) -> std::result::Result<Self::Value, E> {
                Ok(BoundedTimedUnits::default())
            }

            fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(BoundedTimedUnits::default())
            }
        }

        deserializer.deserialize_any(BoundedTimedUnitsVisitor)
    }
}

enum SentenceField {
    Text,
    SentenceEnd,
    Heartbeat,
    SentenceId,
    Begin,
    End,
    Words,
    Other,
}

impl<'de> Deserialize<'de> for SentenceField {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct SentenceFieldVisitor;

        impl Visitor<'_> for SentenceFieldVisitor {
            type Value = SentenceField;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a result sentence field")
            }

            fn visit_str<E>(self, value: &str) -> std::result::Result<Self::Value, E> {
                Ok(match value {
                    "text" => SentenceField::Text,
                    "sentence_end" => SentenceField::SentenceEnd,
                    "heartbeat" => SentenceField::Heartbeat,
                    "sentence_id" => SentenceField::SentenceId,
                    "begin_time" => SentenceField::Begin,
                    "end_time" => SentenceField::End,
                    "words" => SentenceField::Words,
                    _ => SentenceField::Other,
                })
            }
        }

        deserializer.deserialize_identifier(SentenceFieldVisitor)
    }
}

struct BorrowedText<'a>(Cow<'a, str>);

impl<'de: 'a, 'a> Deserialize<'de> for BorrowedText<'a> {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct BorrowedTextVisitor;

        impl<'de> Visitor<'de> for BorrowedTextVisitor {
            type Value = Cow<'de, str>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a transcript string")
            }

            fn visit_borrowed_str<E>(self, value: &'de str) -> std::result::Result<Self::Value, E> {
                Ok(Cow::Borrowed(value))
            }

            fn visit_str<E>(self, value: &str) -> std::result::Result<Self::Value, E> {
                Ok(Cow::Owned(value.to_string()))
            }

            fn visit_string<E>(self, value: String) -> std::result::Result<Self::Value, E> {
                Ok(Cow::Owned(value))
            }
        }

        deserializer
            .deserialize_str(BorrowedTextVisitor)
            .map(BorrowedText)
    }
}

struct BorrowedSentence<'a> {
    text: Option<Cow<'a, str>>,
    sentence_final: bool,
    heartbeat: bool,
    timestamp_metadata_present: bool,
    duplicate_timestamp_field: bool,
    sentence_id: NumericField,
    begin: NumericField,
    end: NumericField,
    words: Option<BoundedTimedUnits>,
}

impl<'de: 'a, 'a> Deserialize<'de> for BorrowedSentence<'a> {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct BorrowedSentenceVisitor<'a>(std::marker::PhantomData<&'a ()>);

        impl<'de: 'a, 'a> Visitor<'de> for BorrowedSentenceVisitor<'a> {
            type Value = BorrowedSentence<'a>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a result sentence object")
            }

            fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut sentence = BorrowedSentence {
                    text: None,
                    sentence_final: false,
                    heartbeat: false,
                    timestamp_metadata_present: false,
                    duplicate_timestamp_field: false,
                    sentence_id: NumericField::Missing,
                    begin: NumericField::Missing,
                    end: NumericField::Missing,
                    words: None,
                };
                let mut text_seen = false;
                let mut sentence_end_seen = false;
                let mut heartbeat_seen = false;
                let mut sentence_id_seen = false;
                let mut begin_seen = false;
                let mut end_seen = false;
                let mut words_seen = false;
                while let Some(field) = map.next_key::<SentenceField>()? {
                    match field {
                        SentenceField::Text if !text_seen => {
                            text_seen = true;
                            sentence.text = Some(map.next_value::<BorrowedText<'a>>()?.0);
                        }
                        SentenceField::SentenceEnd if !sentence_end_seen => {
                            sentence_end_seen = true;
                            sentence.sentence_final = map.next_value::<LooseBool>()?.0;
                        }
                        SentenceField::Heartbeat if !heartbeat_seen => {
                            heartbeat_seen = true;
                            sentence.heartbeat = map.next_value::<LooseBool>()?.0;
                        }
                        SentenceField::Text
                        | SentenceField::SentenceEnd
                        | SentenceField::Heartbeat => {
                            return Err(serde::de::Error::custom(
                                "duplicate core result sentence field",
                            ));
                        }
                        SentenceField::SentenceId if !sentence_id_seen => {
                            sentence_id_seen = true;
                            sentence.timestamp_metadata_present = true;
                            sentence.sentence_id = map.next_value()?;
                        }
                        SentenceField::Begin if !begin_seen => {
                            begin_seen = true;
                            sentence.timestamp_metadata_present = true;
                            sentence.begin = map.next_value()?;
                        }
                        SentenceField::End if !end_seen => {
                            end_seen = true;
                            sentence.timestamp_metadata_present = true;
                            sentence.end = map.next_value()?;
                        }
                        SentenceField::Words if !words_seen => {
                            words_seen = true;
                            sentence.timestamp_metadata_present = true;
                            sentence.words = Some(map.next_value()?);
                        }
                        SentenceField::SentenceId
                        | SentenceField::Begin
                        | SentenceField::End
                        | SentenceField::Words => {
                            sentence.timestamp_metadata_present = true;
                            sentence.duplicate_timestamp_field = true;
                            map.next_value::<IgnoredAny>()?;
                        }
                        SentenceField::Other => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(sentence)
            }
        }

        deserializer.deserialize_map(BorrowedSentenceVisitor(std::marker::PhantomData))
    }
}

impl BorrowedSentence<'_> {
    fn timestamp_summary(&self) -> Audio3TimestampSummary {
        if !self.timestamp_metadata_present {
            return Audio3TimestampSummary::default();
        }

        let mut summary = Audio3TimestampSummary {
            timestamp_bearing_result_count: 1,
            ..Audio3TimestampSummary::default()
        };
        let mut rejected = self.duplicate_timestamp_field
            || !matches!(self.sentence_id, NumericField::Integer(value) if value > 0);
        let sentence_begin = match self.begin {
            NumericField::Integer(value) => Some(value),
            NumericField::Missing | NumericField::Null | NumericField::Invalid => {
                rejected = true;
                None
            }
        };
        enum ValidBounds {
            Open { begin_ms: u64 },
            Closed(TimedRange),
        }
        let valid_bounds = match (sentence_begin, self.end, self.sentence_final) {
            (Some(begin_ms), NumericField::Null, false) => Some(ValidBounds::Open { begin_ms }),
            (Some(begin_ms), NumericField::Integer(end_ms), _) if begin_ms <= end_ms => {
                summary.latest_valid_audio_end_ms = Some(end_ms);
                Some(ValidBounds::Closed(TimedRange { begin_ms, end_ms }))
            }
            _ => {
                rejected = true;
                None
            }
        };

        if let Some(words) = &self.words {
            summary.truncated_timed_unit_count = words.truncated_count;
            if !words.array_shape {
                rejected = true;
            } else if let Some(bounds) = valid_bounds {
                let mut previous_end_ms = None;
                for candidate in &words.candidates {
                    let range = match (
                        candidate.object_shape,
                        candidate.duplicate_timing_field,
                        candidate.begin,
                        candidate.end,
                    ) {
                        (
                            true,
                            false,
                            NumericField::Integer(begin_ms),
                            NumericField::Integer(end_ms),
                        ) if begin_ms <= end_ms => Some(TimedRange { begin_ms, end_ms }),
                        _ => None,
                    }
                    .filter(|range| {
                        previous_end_ms.is_none_or(|previous| range.begin_ms >= previous)
                    })
                    .filter(|range| match bounds {
                        ValidBounds::Open { begin_ms } => range.begin_ms >= begin_ms,
                        ValidBounds::Closed(bounds) => {
                            range.begin_ms >= bounds.begin_ms && range.end_ms <= bounds.end_ms
                        }
                    });
                    let Some(range) = range else {
                        rejected = true;
                        continue;
                    };
                    previous_end_ms = Some(range.end_ms);
                    summary.accepted_timed_unit_count =
                        summary.accepted_timed_unit_count.saturating_add(1);
                    if matches!(bounds, ValidBounds::Open { .. }) {
                        summary.latest_valid_audio_end_ms = Some(range.end_ms);
                    }
                }
            }
        }

        summary.result_with_rejected_timestamp_metadata_count = u64::from(rejected);
        summary
    }
}

fn parse_server_event(message: Message, expected_task_id: &str) -> Result<Option<ServerEvent>> {
    let Message::Text(text) = message else {
        return Ok(None);
    };
    if text.len() > MAX_SERVER_MESSAGE_BYTES {
        bail!("Qwen-Audio-3 server event exceeds the transport size limit");
    }
    let envelope: BorrowedEventEnvelope<'_> = serde_json::from_str(&text)
        .map_err(|_| anyhow!("failed to parse Qwen-Audio-3 server event header"))?;
    if envelope.header.task_id != expected_task_id {
        bail!("Qwen-Audio-3 server event task ID does not match the active task");
    }

    match envelope.header.event.as_ref() {
        "task-started" => Ok(Some(ServerEvent::TaskStarted)),
        "result-generated" => parse_result_generated(&text),
        "task-finished" => Ok(Some(ServerEvent::TaskFinished)),
        "task-failed" => {
            let payload: Value =
                serde_json::from_str(&text).context("failed to parse Qwen-Audio-3 server JSON")?;
            Ok(Some(ServerEvent::TaskFailed {
                kind: provider_failure_kind(&payload),
                provider_error_code: provider_error_code(&payload),
            }))
        }
        _ => Ok(None),
    }
}

fn parse_result_generated(text: &str) -> Result<Option<ServerEvent>> {
    let envelope: BorrowedResultEnvelope<'_> = serde_json::from_str(text)
        .map_err(|_| anyhow!("failed to parse Qwen-Audio-3 result-generated event"))?;
    let sentence = envelope.payload.output.sentence;
    // Heartbeats are discarded before timestamp or transcript events are
    // constructed. Their text and timing fields never enter telemetry.
    if sentence.heartbeat {
        return Ok(None);
    }
    let transcript = sentence
        .text
        .as_deref()
        .ok_or_else(|| anyhow!("Qwen-Audio-3 result sentence is missing text"))?;
    let timestamp_summary = sentence.timestamp_summary();
    Ok(Some(ServerEvent::ResultGenerated {
        text: bounded(transcript, MAX_TRANSCRIPT_BYTES).to_string(),
        sentence_id: match sentence.sentence_id {
            NumericField::Integer(id) if id > 0 => Some(id),
            _ => None,
        },
        sentence_final: sentence.sentence_final,
        timestamp_summary,
    }))
}

fn provider_error_code(payload: &Value) -> Option<ProviderErrorCode> {
    payload
        .pointer("/header/error_code")
        .or_else(|| payload.pointer("/payload/code"))
        .or_else(|| payload.pointer("/payload/error/code"))
        .and_then(Value::as_str)
        .and_then(ProviderErrorCode::try_new)
}

fn provider_failure_kind(payload: &Value) -> FailureKind {
    let code = payload
        .pointer("/header/error_code")
        .or_else(|| payload.pointer("/payload/code"))
        .or_else(|| payload.pointer("/payload/error/code"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();

    if code.contains("timeout") {
        FailureKind::Timeout
    } else if code.contains("throttl") || code.contains("rate") || code.contains("quota") {
        FailureKind::RateLimited
    } else if code.contains("auth") || code.contains("api_key") || code.contains("unauthorized") {
        FailureKind::Authentication
    } else if code.contains("permission") || code.contains("forbidden") {
        FailureKind::PermissionDenied
    } else {
        FailureKind::Service
    }
}

fn duration_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn bounded(value: &str, maximum_bytes: usize) -> &str {
    if value.len() <= maximum_bytes {
        return value;
    }
    let boundary = value
        .char_indices()
        .map(|(index, _)| index)
        .take_while(|index| *index <= maximum_bytes)
        .last()
        .unwrap_or(0);
    &value[..boundary]
}

struct MessageSentence {
    text: String,
    finalized: bool,
}

#[derive(Default)]
struct MessageTranscriptAssembler {
    sentences: BTreeMap<u64, MessageSentence>,
    retained_bytes: usize,
}

impl MessageTranscriptAssembler {
    fn apply_result(
        &mut self,
        sentence_id: Option<u64>,
        text: String,
        finalized: bool,
    ) -> Result<Option<AsrEvent>> {
        // Empty sentence-begin notifications must not erase an existing draft.
        if text.is_empty() && !finalized {
            return Ok(None);
        }
        let id = sentence_id
            .ok_or_else(|| anyhow!("Qwen-Audio-3 Message result is missing a valid sentence ID"))?;
        let previous = self.sentences.get(&id);
        if previous.is_some_and(|sentence| sentence.finalized && !finalized) {
            return Ok(None);
        }
        // Charge even empty final sentences one byte so their deduplication
        // records cannot grow without bound. Never allocate by sentence ID.
        let previous_bytes = previous.map_or(0, |sentence| sentence.text.len().max(1));
        let remaining = MAX_TRANSCRIPT_BYTES - (self.retained_bytes - previous_bytes);
        if remaining == 0 {
            return Ok(None);
        }
        let text = bounded(&text, remaining);
        if previous.is_some_and(|sentence| sentence.text == text && sentence.finalized == finalized)
        {
            return Ok(None);
        }
        self.retained_bytes = self.retained_bytes - previous_bytes + text.len().max(1);
        self.sentences.insert(
            id,
            MessageSentence {
                text: text.to_string(),
                finalized,
            },
        );

        let mut preview = String::new();
        let mut committed_len = 0;
        let mut has_partial = false;
        for sentence in self.sentences.values() {
            append_transcript_piece(&mut preview, &sentence.text);
            has_partial |= !sentence.finalized;
            if !has_partial {
                committed_len = preview.len();
            }
        }
        if has_partial {
            let unstable = preview.split_off(committed_len);
            Ok(Some(AsrEvent::Partial {
                committed: preview,
                unstable,
            }))
        } else {
            Ok(Some(AsrEvent::SegmentFinal { text: preview }))
        }
    }

    fn finish(&self) -> String {
        let mut text = String::new();
        for sentence in self
            .sentences
            .values()
            .filter(|sentence| sentence.finalized)
        {
            append_transcript_piece(&mut text, &sentence.text);
        }
        text
    }
}

fn append_transcript_piece(joined: &mut String, part: &str) {
    if part.is_empty() || joined.len() >= MAX_TRANSCRIPT_BYTES {
        return;
    }
    let needs_space = joined
        .chars()
        .next_back()
        .zip(part.chars().next())
        .is_some_and(|(left, right)| left.is_ascii_alphanumeric() && right.is_ascii_alphanumeric());
    if needs_space && joined.len() < MAX_TRANSCRIPT_BYTES {
        joined.push(' ');
    }
    let remaining = MAX_TRANSCRIPT_BYTES.saturating_sub(joined.len());
    joined.push_str(bounded(part, remaining));
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tungstenite::Message;

    use std::{
        borrow::Cow,
        collections::VecDeque,
        io,
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicU64, Ordering},
            mpsc,
        },
        thread,
        time::Duration,
    };

    use crate::{
        backend::AsrEvent,
        backend::Audio3SessionContext,
        config::{
            AUDIO3_MESSAGE_MODEL, AlibabaAudio3Config, Audio3EndpointMode, Audio3RecognitionPreset,
            Audio3Region, Audio3VocabularyTerm, EffectiveAudio3RecognitionControls, Language,
        },
        diagnostics::{FailureKind, ProviderErrorCode},
    };

    use super::{
        Audio3RequestControls, Audio3TimestampSummary, AudioSpec, BorrowedResultEnvelope,
        DeadlineClock, EstablishedSession, MAX_SERVER_MESSAGE_BYTES, MAX_TIMED_UNITS_PER_RESULT,
        MAX_TRANSCRIPT_BYTES, MessageTranscriptAssembler, ReplayPacer, RetainedAudio, ServerEvent,
        SocketFactory, SocketIo, SocketResult, TaskIdSource, TimestampDiagnosticsDelta,
        finish_task_envelope, new_task_id, parse_server_event, pcm16_le_bytes, report_task_failure,
        run_established_socket, run_reconnect_driver, run_task_envelope,
        sanitize_websocket_handshake_failure, start_task, websocket_request,
        websocket_request_for_config,
    };

    const TASK_ID: &str = "0123456789abcdef0123456789abcdef";
    const CUSTOM_MESSAGE_MODEL: &str = "proxy-message-asr";
    const HEARTBEAT_TEXT_SENTINEL: &str = "heartbeat-must-not-become-transcript";
    const LONG_IDLE_SECONDS: usize = 65;
    const SAMPLES_PER_PACKET: usize = 16_000;
    const STARTUP_DEADLINE_MS: u64 = 10_000;
    const FINALIZE_DEADLINE_MS: u64 = 8_000;

    #[derive(Clone, Default)]
    struct ManualClock(Arc<AtomicU64>);

    impl ManualClock {
        fn advance(&self, duration: Duration) {
            self.0.fetch_add(
                u64::try_from(duration.as_millis()).unwrap(),
                Ordering::SeqCst,
            );
        }
    }

    impl DeadlineClock for ManualClock {
        type Deadline = u64;

        fn deadline_after(&self, duration: Duration) -> Self::Deadline {
            self.0
                .load(Ordering::SeqCst)
                .saturating_add(u64::try_from(duration.as_millis()).unwrap())
        }

        fn is_expired(&self, deadline: Self::Deadline) -> bool {
            self.0.load(Ordering::SeqCst) > deadline
        }
    }

    enum ScriptRead {
        Message(Message),
        WouldBlock,
        Disconnect(io::ErrorKind),
    }

    #[derive(Debug)]
    enum SocketCheckpoint {
        Sent(Message),
        ReadWaiting,
        Closed,
    }

    struct ScriptedSocket {
        read_rx: mpsc::Receiver<ScriptRead>,
        checkpoint_tx: mpsc::Sender<SocketCheckpoint>,
    }

    impl SocketIo for ScriptedSocket {
        fn send_message(&mut self, message: Message) -> SocketResult<()> {
            self.checkpoint_tx
                .send(SocketCheckpoint::Sent(message))
                .expect("test checkpoint receiver dropped");
            Ok(())
        }

        fn read_message(&mut self) -> SocketResult<Message> {
            self.checkpoint_tx
                .send(SocketCheckpoint::ReadWaiting)
                .expect("test checkpoint receiver dropped");
            match self.read_rx.recv().expect("test script sender dropped") {
                ScriptRead::Message(message) => Ok(message),
                ScriptRead::WouldBlock => Err(Box::new(tungstenite::Error::Io(io::Error::from(
                    io::ErrorKind::WouldBlock,
                )))),
                ScriptRead::Disconnect(kind) => {
                    Err(Box::new(tungstenite::Error::Io(io::Error::from(kind))))
                }
            }
        }

        fn close_socket(&mut self) -> SocketResult<()> {
            self.checkpoint_tx
                .send(SocketCheckpoint::Closed)
                .expect("test checkpoint receiver dropped");
            Ok(())
        }
    }

    fn provider_event(event: &str, payload: serde_json::Value) -> Message {
        Message::Text(
            json!({
                "header": {"event": event, "task_id": TASK_ID},
                "payload": payload,
            })
            .to_string(),
        )
    }

    fn raw_result_sentence(sentence_fields: &str) -> Message {
        Message::Text(
            [
                r#"{"header":{"event":"result-generated","task_id":""#,
                TASK_ID,
                r#""},"payload":{"output":{"sentence":{"#,
                sentence_fields,
                "}}}}",
            ]
            .concat(),
        )
    }

    fn parse_raw_result_sentence(sentence_fields: &str) -> (String, bool, Audio3TimestampSummary) {
        let event = parse_server_event(raw_result_sentence(sentence_fields), TASK_ID)
            .unwrap()
            .expect("result-generated event");
        let ServerEvent::ResultGenerated {
            text,
            sentence_final,
            timestamp_summary,
            ..
        } = event
        else {
            panic!("expected result-generated event");
        };
        (text, sentence_final, timestamp_summary)
    }

    fn heartbeat_event() -> Message {
        provider_event(
            "result-generated",
            json!({"output": {"sentence": {
                "text": HEARTBEAT_TEXT_SENTINEL,
                "heartbeat": true,
                "sentence_end": false,
            }}}),
        )
    }

    fn parse_result_sentence(
        sentence: serde_json::Value,
    ) -> (String, bool, Audio3TimestampSummary) {
        let event = parse_server_event(
            provider_event(
                "result-generated",
                json!({"output": {"sentence": sentence}}),
            ),
            TASK_ID,
        )
        .unwrap()
        .expect("result-generated event");
        let ServerEvent::ResultGenerated {
            text,
            sentence_final,
            timestamp_summary,
            ..
        } = event
        else {
            panic!("expected result-generated event");
        };
        (text, sentence_final, timestamp_summary)
    }

    fn expect_sent(checkpoint_rx: &mpsc::Receiver<SocketCheckpoint>) -> Message {
        match checkpoint_rx.recv().unwrap() {
            SocketCheckpoint::Sent(message) => message,
            checkpoint => panic!("expected sent message, got {checkpoint:?}"),
        }
    }

    fn expect_read_waiting(checkpoint_rx: &mpsc::Receiver<SocketCheckpoint>) {
        assert!(matches!(
            checkpoint_rx.recv().unwrap(),
            SocketCheckpoint::ReadWaiting
        ));
    }

    fn expect_closed(checkpoint_rx: &mpsc::Receiver<SocketCheckpoint>) {
        assert!(matches!(
            checkpoint_rx.recv().unwrap(),
            SocketCheckpoint::Closed
        ));
    }

    fn assert_run_task_heartbeat(message: Message) {
        let Message::Text(text) = message else {
            panic!("run-task must be text");
        };
        let payload: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(payload["header"]["action"], "run-task");
        assert_eq!(payload["payload"]["parameters"]["heartbeat"], true);
        assert_eq!(payload["payload"]["parameters"]["sample_rate"], 16_000);
        assert_eq!(
            payload["payload"]["parameters"]["intermediate_result_enabled"],
            true
        );
        assert_eq!(
            payload["payload"]["parameters"]["disfluency_removal_enabled"],
            true
        );
    }

    type ScriptedLifecycle = (
        mpsc::SyncSender<crate::backend::AsrControl>,
        mpsc::Sender<ScriptRead>,
        mpsc::Receiver<SocketCheckpoint>,
        mpsc::Receiver<AsrEvent>,
        thread::JoinHandle<anyhow::Result<()>>,
    );

    fn spawn_scripted_lifecycle(
        clock: ManualClock,
        abort_flag: Arc<AtomicBool>,
    ) -> ScriptedLifecycle {
        spawn_scripted_lifecycle_for_model(clock, abort_flag, AUDIO3_MESSAGE_MODEL)
    }

    fn spawn_scripted_lifecycle_for_model(
        clock: ManualClock,
        abort_flag: Arc<AtomicBool>,
        model: &str,
    ) -> ScriptedLifecycle {
        let mut config = crate::config::Config::default();
        config.asr.alibaba_audio3.model = model.into();
        config.asr.alibaba_audio3.heartbeat_enabled = true;
        config.asr.finalize_timeout_ms = FINALIZE_DEADLINE_MS;
        let (control_tx, control_rx) = mpsc::sync_channel(1);
        let (read_tx, read_rx) = mpsc::channel();
        let (checkpoint_tx, checkpoint_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let deadline = clock.deadline_after(Duration::from_millis(STARTUP_DEADLINE_MS));
        let join = thread::spawn(move || {
            let mut socket = ScriptedSocket {
                read_rx,
                checkpoint_tx,
            };
            run_established_socket(
                &mut socket,
                &clock,
                EstablishedSession {
                    config: &config,
                    spec: AudioSpec {
                        sample_rate_hz: 16_000,
                    },
                    task_id: TASK_ID,
                    startup_deadline: deadline,
                    control_rx,
                    abort_flag: &abort_flag,
                    event_tx: &event_tx,
                },
            )
        });
        (control_tx, read_tx, checkpoint_rx, event_rx, join)
    }

    struct FactorySocket {
        script: mpsc::Receiver<ScriptRead>,
        sent: mpsc::Sender<Message>,
        closed: mpsc::Sender<usize>,
        index: usize,
    }

    impl SocketIo for FactorySocket {
        fn send_message(&mut self, message: Message) -> SocketResult<()> {
            self.sent.send(message).unwrap();
            Ok(())
        }

        fn read_message(&mut self) -> SocketResult<Message> {
            match self.script.recv().unwrap() {
                ScriptRead::Message(message) => Ok(message),
                ScriptRead::WouldBlock => Err(Box::new(tungstenite::Error::Io(io::Error::from(
                    io::ErrorKind::WouldBlock,
                )))),
                ScriptRead::Disconnect(kind) => {
                    Err(Box::new(tungstenite::Error::Io(io::Error::from(kind))))
                }
            }
        }

        fn close_socket(&mut self) -> SocketResult<()> {
            self.closed.send(self.index).unwrap();
            Ok(())
        }
    }

    struct ScriptedFactory {
        scripts: VecDeque<mpsc::Receiver<ScriptRead>>,
        sent: mpsc::Sender<Message>,
        closed: mpsc::Sender<usize>,
        open_count: Arc<AtomicU64>,
    }

    impl SocketFactory for ScriptedFactory {
        type Socket = FactorySocket;

        fn open(
            &mut self,
            _audio3: &AlibabaAudio3Config,
            _api_key: &str,
            _timeout: Duration,
        ) -> anyhow::Result<Self::Socket> {
            let index = usize::try_from(self.open_count.fetch_add(1, Ordering::SeqCst)).unwrap();
            let script = self
                .scripts
                .pop_front()
                .ok_or_else(|| anyhow::anyhow!("unexpected socket open"))?;
            Ok(FactorySocket {
                script,
                sent: self.sent.clone(),
                closed: self.closed.clone(),
                index,
            })
        }
    }

    struct FixedTaskIds(VecDeque<String>);

    impl TaskIdSource for FixedTaskIds {
        fn next_task_id(&mut self) -> String {
            self.0.pop_front().expect("missing task ID")
        }
    }

    #[derive(Default)]
    struct NoopPacer;

    impl ReplayPacer for NoopPacer {
        fn pace(
            &mut self,
            _sample_count: usize,
            _sample_rate_hz: u32,
            abort_flag: &AtomicBool,
        ) -> bool {
            !abort_flag.load(Ordering::SeqCst)
        }
    }

    struct CancellingPacer;

    impl ReplayPacer for CancellingPacer {
        fn pace(
            &mut self,
            _sample_count: usize,
            _sample_rate_hz: u32,
            abort_flag: &AtomicBool,
        ) -> bool {
            abort_flag.store(true, Ordering::SeqCst);
            false
        }
    }

    fn task_event(task_id: &str, event: &str, payload: serde_json::Value) -> Message {
        Message::Text(
            json!({
                "header": {"event": event, "task_id": task_id},
                "payload": payload,
            })
            .to_string(),
        )
    }

    fn sent_json(sent_rx: &mpsc::Receiver<Message>) -> serde_json::Value {
        let Message::Text(text) = sent_rx.recv_timeout(Duration::from_secs(1)).unwrap() else {
            panic!("expected JSON message");
        };
        serde_json::from_str(&text).unwrap()
    }

    fn two_round_context() -> Audio3SessionContext {
        Audio3SessionContext {
            messages: vec![
                json!({"role": "user", "content": [{"type": "input_text", "text": "RareModel"}]}),
                json!({"role": "assistant", "content": [{"type": "text", "text": "Qwen-Audio-3"}]}),
                json!({"role": "user", "content": [{"type": "input_text", "text": "Voice Input"}]}),
                json!({"role": "assistant", "content": [{"type": "text", "text": "DashScope"}]}),
            ],
        }
    }

    #[test]
    fn start_task_omits_absent_or_empty_context_without_sent_diagnostic() {
        let empty = Audio3SessionContext { messages: vec![] };
        for context in [None, Some(&empty)] {
            let config = crate::config::Config::default();
            let clock = ManualClock::default();
            let (read_tx, read_rx) = mpsc::channel();
            let (checkpoint_tx, checkpoint_rx) = mpsc::channel();
            let (event_tx, event_rx) = mpsc::channel();
            let mut socket = ScriptedSocket {
                read_rx,
                checkpoint_tx,
            };
            read_tx
                .send(ScriptRead::Message(provider_event(
                    "task-started",
                    json!({}),
                )))
                .unwrap();
            assert!(
                start_task(
                    &mut socket,
                    &clock,
                    &config,
                    AudioSpec {
                        sample_rate_hz: 16_000
                    },
                    context,
                    TASK_ID,
                    clock.deadline_after(Duration::from_millis(STARTUP_DEADLINE_MS)),
                    &AtomicBool::new(false),
                    &event_tx,
                    None,
                )
                .unwrap()
            );
            let Message::Text(text) = expect_sent(&checkpoint_rx) else {
                panic!("run-task must be text");
            };
            let envelope: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(envelope["payload"]["input"], json!({}));
            assert!(event_rx.try_recv().is_err());
        }
    }

    #[test]
    fn reconnect_replays_exact_prefix_to_distinct_task_and_only_replacement_final_survives() {
        for model in [AUDIO3_MESSAGE_MODEL, CUSTOM_MESSAGE_MODEL] {
            assert_reconnect_replays_exact_prefix(model);
        }
    }

    fn assert_reconnect_replays_exact_prefix(model: &str) {
        let mut config = crate::config::Config::default();
        config.asr.alibaba_audio3.model = model.into();
        config.asr.alibaba_audio3.api_key = "test".into();
        let first_id = "11111111-1111-1111-1111-111111111111";
        let second_id = "22222222-2222-2222-2222-222222222222";
        let (first_tx, first_rx) = mpsc::channel();
        let (second_tx, second_rx) = mpsc::channel();
        let (sent_tx, sent_rx) = mpsc::channel();
        let (closed_tx, _closed_rx) = mpsc::channel();
        let open_count = Arc::new(AtomicU64::new(0));
        let mut factory = ScriptedFactory {
            scripts: VecDeque::from([first_rx, second_rx]),
            sent: sent_tx,
            closed: closed_tx,
            open_count: open_count.clone(),
        };
        let mut ids = FixedTaskIds(VecDeque::from([first_id.into(), second_id.into()]));
        let mut pacer = NoopPacer;
        let clock = ManualClock::default();
        let abort = AtomicBool::new(false);
        let (control_tx, control_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let join = thread::spawn(move || {
            run_reconnect_driver(
                &config,
                AudioSpec {
                    sample_rate_hz: 16_000,
                },
                Some(&two_round_context()),
                control_rx,
                &abort,
                &event_tx,
                &clock,
                &mut factory,
                &mut ids,
                &mut pacer,
            )
        });

        let initial_run_task = sent_json(&sent_rx);
        assert_eq!(initial_run_task["header"]["task_id"], first_id);
        assert_eq!(initial_run_task["payload"]["model"], model);
        assert_eq!(
            initial_run_task["payload"]["parameters"]["intermediate_result_enabled"],
            true
        );
        assert_eq!(
            initial_run_task["payload"]["parameters"]["disfluency_removal_enabled"],
            true
        );
        let initial_context = initial_run_task["payload"]["input"]["context"].clone();
        assert_eq!(initial_context, json!(two_round_context().messages));
        first_tx
            .send(ScriptRead::Message(task_event(
                first_id,
                "task-started",
                json!({}),
            )))
            .unwrap();
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::SessionContextSent
        ));
        assert!(matches!(event_rx.recv().unwrap(), AsrEvent::Ready));
        control_tx
            .send(crate::backend::AsrControl::append_pcm16(vec![1, -2, 3]))
            .unwrap();
        first_tx.send(ScriptRead::WouldBlock).unwrap();
        assert_eq!(
            sent_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            Message::Binary(pcm16_le_bytes(&[1, -2, 3]))
        );
        first_tx
            .send(ScriptRead::Message(task_event(
                first_id,
                "result-generated",
                json!({"output": {"sentence": {"sentence_id": 1, "begin_time": 0, "end_time": null, "text": "old", "sentence_end": false}}}),
            )))
            .unwrap();
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::TimestampDiagnostics { .. }
        ));
        assert!(
            matches!(event_rx.recv().unwrap(), AsrEvent::Partial { unstable, .. } if unstable == "old")
        );
        first_tx.send(ScriptRead::Message(task_event(
            first_id,
            "result-generated",
            json!({"output": {"sentence": {"sentence_id": 2, "begin_time": 100, "end_time": 200, "text": "old final", "sentence_end": true}}}),
        ))).unwrap();
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::TimestampDiagnostics { .. }
        ));
        assert!(
            matches!(event_rx.recv().unwrap(), AsrEvent::Partial { committed, unstable }
            if committed.is_empty() && unstable == "old old final")
        );
        first_tx
            .send(ScriptRead::Disconnect(io::ErrorKind::ConnectionReset))
            .unwrap();
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::StreamingReconnect { attempted: 1, .. }
        ));
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::TranscriptReset
        ));
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::RealtimeRestarting
        ));
        let replacement_run_task = sent_json(&sent_rx);
        assert_eq!(replacement_run_task["header"]["task_id"], second_id);
        assert_eq!(replacement_run_task["payload"]["model"], model);
        assert_eq!(
            replacement_run_task["payload"]["parameters"],
            initial_run_task["payload"]["parameters"]
        );
        assert_eq!(
            replacement_run_task["payload"]["input"]["context"],
            initial_context
        );
        second_tx
            .send(ScriptRead::Message(task_event(
                second_id,
                "task-started",
                json!({}),
            )))
            .unwrap();
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::SessionContextSent
        ));
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::StreamingReconnect { succeeded: 1, .. }
        ));
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::RealtimeRestarted
        ));
        assert_eq!(
            sent_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            Message::Binary(pcm16_le_bytes(&[1, -2, 3]))
        );
        second_tx.send(ScriptRead::WouldBlock).unwrap();
        control_tx.send(crate::backend::AsrControl::Finish).unwrap();
        second_tx.send(ScriptRead::WouldBlock).unwrap();
        assert_eq!(sent_json(&sent_rx)["header"]["action"], "finish-task");
        loop {
            match event_rx.recv().unwrap() {
                AsrEvent::AudioDeliveryCompleted {
                    sample_count: 3, ..
                } => break,
                AsrEvent::StreamingReconnect { .. } => {}
                event => panic!("unexpected event before audio completion: {event:?}"),
            }
        }
        second_tx.send(ScriptRead::Message(task_event(
            second_id,
            "result-generated",
            json!({"output": {"sentence": {"sentence_id": 1, "begin_time": 0, "end_time": 200, "text": "replacement", "sentence_end": true}}}),
        ))).unwrap();
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::TimestampDiagnostics { .. }
        ));
        assert!(
            matches!(event_rx.recv().unwrap(), AsrEvent::SegmentFinal { text } if text == "replacement")
        );
        second_tx
            .send(ScriptRead::Message(task_event(
                second_id,
                "task-finished",
                json!({"output": {}}),
            )))
            .unwrap();
        assert!(
            matches!(event_rx.recv().unwrap(), AsrEvent::Final { text } if text == "replacement")
        );
        assert!(matches!(event_rx.recv().unwrap(), AsrEvent::Finished));
        join.join().unwrap().unwrap();
        assert_eq!(open_count.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn finish_during_replacement_startup_waits_for_full_replay() {
        let mut config = crate::config::Config::default();

        config.asr.alibaba_audio3.api_key = "test".into();
        let first_id = "11111111-1111-1111-1111-111111111111";
        let second_id = "22222222-2222-2222-2222-222222222222";
        let (first_tx, first_rx) = mpsc::channel();
        let (second_tx, second_rx) = mpsc::channel();
        let (sent_tx, sent_rx) = mpsc::channel();
        let (closed_tx, _closed_rx) = mpsc::channel();
        let mut factory = ScriptedFactory {
            scripts: VecDeque::from([first_rx, second_rx]),
            sent: sent_tx,
            closed: closed_tx,
            open_count: Arc::new(AtomicU64::new(0)),
        };
        let mut ids = FixedTaskIds(VecDeque::from([first_id.into(), second_id.into()]));
        let abort = AtomicBool::new(false);
        let (control_tx, control_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let join = thread::spawn(move || {
            run_reconnect_driver(
                &config,
                AudioSpec {
                    sample_rate_hz: 16_000,
                },
                None,
                control_rx,
                &abort,
                &event_tx,
                &ManualClock::default(),
                &mut factory,
                &mut ids,
                &mut NoopPacer,
            )
        });
        let _ = sent_json(&sent_rx);
        first_tx
            .send(ScriptRead::Message(task_event(
                first_id,
                "task-started",
                json!({}),
            )))
            .unwrap();
        assert!(matches!(event_rx.recv().unwrap(), AsrEvent::Ready));
        control_tx
            .send(crate::backend::AsrControl::append_pcm16(vec![4, 5]))
            .unwrap();
        first_tx.send(ScriptRead::WouldBlock).unwrap();
        assert_eq!(
            sent_rx.recv().unwrap(),
            Message::Binary(pcm16_le_bytes(&[4, 5]))
        );
        first_tx
            .send(ScriptRead::Disconnect(io::ErrorKind::ConnectionAborted))
            .unwrap();
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::StreamingReconnect { .. }
        ));
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::TranscriptReset
        ));
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::RealtimeRestarting
        ));
        let _ = sent_json(&sent_rx);
        control_tx.send(crate::backend::AsrControl::Finish).unwrap();
        second_tx.send(ScriptRead::WouldBlock).unwrap();
        second_tx
            .send(ScriptRead::Message(task_event(
                second_id,
                "task-started",
                json!({}),
            )))
            .unwrap();
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::StreamingReconnect { succeeded: 1, .. }
        ));
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::RealtimeRestarted
        ));
        assert_eq!(
            sent_rx.recv().unwrap(),
            Message::Binary(pcm16_le_bytes(&[4, 5]))
        );
        second_tx.send(ScriptRead::WouldBlock).unwrap();
        assert_eq!(sent_json(&sent_rx)["header"]["action"], "finish-task");
        loop {
            match event_rx.recv().unwrap() {
                AsrEvent::AudioDeliveryCompleted { .. } => break,
                AsrEvent::StreamingReconnect { .. } => {}
                event => panic!("unexpected event: {event:?}"),
            }
        }
        second_tx
            .send(ScriptRead::Message(task_event(
                second_id,
                "task-finished",
                json!({}),
            )))
            .unwrap();
        assert!(matches!(event_rx.recv().unwrap(), AsrEvent::Finished));
        join.join().unwrap().unwrap();
    }

    #[test]
    fn cancellation_during_replay_closes_replacement_without_terminal_events() {
        let mut config = crate::config::Config::default();

        config.asr.alibaba_audio3.api_key = "test".into();
        let first_id = "11111111-1111-1111-1111-111111111111";
        let second_id = "22222222-2222-2222-2222-222222222222";
        let (first_tx, first_rx) = mpsc::channel();
        let (second_tx, second_rx) = mpsc::channel();
        let (sent_tx, sent_rx) = mpsc::channel();
        let (closed_tx, closed_rx) = mpsc::channel();
        let mut factory = ScriptedFactory {
            scripts: VecDeque::from([first_rx, second_rx]),
            sent: sent_tx,
            closed: closed_tx,
            open_count: Arc::new(AtomicU64::new(0)),
        };
        let mut ids = FixedTaskIds(VecDeque::from([first_id.into(), second_id.into()]));
        let abort = Arc::new(AtomicBool::new(false));
        let worker_abort = abort.clone();
        let (control_tx, control_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let join = thread::spawn(move || {
            run_reconnect_driver(
                &config,
                AudioSpec {
                    sample_rate_hz: 16_000,
                },
                None,
                control_rx,
                &worker_abort,
                &event_tx,
                &ManualClock::default(),
                &mut factory,
                &mut ids,
                &mut CancellingPacer,
            )
        });
        let _ = sent_json(&sent_rx);
        first_tx
            .send(ScriptRead::Message(task_event(
                first_id,
                "task-started",
                json!({}),
            )))
            .unwrap();
        assert!(matches!(event_rx.recv().unwrap(), AsrEvent::Ready));
        control_tx
            .send(crate::backend::AsrControl::append_pcm16(vec![8, 9]))
            .unwrap();
        first_tx.send(ScriptRead::WouldBlock).unwrap();
        let _ = sent_rx.recv().unwrap();
        first_tx
            .send(ScriptRead::Disconnect(io::ErrorKind::NotConnected))
            .unwrap();
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::StreamingReconnect { .. }
        ));
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::TranscriptReset
        ));
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::RealtimeRestarting
        ));
        let _ = sent_json(&sent_rx);
        second_tx
            .send(ScriptRead::Message(task_event(
                second_id,
                "task-started",
                json!({}),
            )))
            .unwrap();
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::StreamingReconnect { succeeded: 1, .. }
        ));
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::RealtimeRestarted
        ));
        assert_eq!(
            sent_rx.recv().unwrap(),
            Message::Binary(pcm16_le_bytes(&[8, 9]))
        );
        join.join().unwrap().unwrap();
        assert!(abort.load(Ordering::SeqCst));
        assert_eq!(closed_rx.recv_timeout(Duration::from_secs(1)).unwrap(), 0);
        assert_eq!(closed_rx.recv_timeout(Duration::from_secs(1)).unwrap(), 1);
        assert!(event_rx.try_iter().all(|event| !matches!(
            event,
            AsrEvent::Final { .. }
                | AsrEvent::Finished
                | AsrEvent::Error { .. }
                | AsrEvent::TaskFailed { .. }
        )));
    }

    #[test]
    fn second_disconnect_is_terminal_and_never_opens_a_third_socket() {
        let mut config = crate::config::Config::default();

        config.asr.alibaba_audio3.api_key = "test".into();
        let first_id = "11111111-1111-1111-1111-111111111111";
        let second_id = "22222222-2222-2222-2222-222222222222";
        let (first_tx, first_rx) = mpsc::channel();
        let (second_tx, second_rx) = mpsc::channel();
        let (sent_tx, sent_rx) = mpsc::channel();
        let (closed_tx, _closed_rx) = mpsc::channel();
        let open_count = Arc::new(AtomicU64::new(0));
        let mut factory = ScriptedFactory {
            scripts: VecDeque::from([first_rx, second_rx]),
            sent: sent_tx,
            closed: closed_tx,
            open_count: open_count.clone(),
        };
        let mut ids = FixedTaskIds(VecDeque::from([first_id.into(), second_id.into()]));
        let clock = ManualClock::default();
        let abort = AtomicBool::new(false);
        let (_control_tx, control_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let join = thread::spawn(move || {
            run_reconnect_driver(
                &config,
                AudioSpec {
                    sample_rate_hz: 16_000,
                },
                None,
                control_rx,
                &abort,
                &event_tx,
                &clock,
                &mut factory,
                &mut ids,
                &mut NoopPacer,
            )
        });

        let _ = sent_json(&sent_rx);
        first_tx
            .send(ScriptRead::Message(task_event(
                first_id,
                "task-started",
                json!({}),
            )))
            .unwrap();
        assert!(matches!(event_rx.recv().unwrap(), AsrEvent::Ready));
        first_tx
            .send(ScriptRead::Disconnect(io::ErrorKind::UnexpectedEof))
            .unwrap();
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::StreamingReconnect { attempted: 1, .. }
        ));
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::TranscriptReset
        ));
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::RealtimeRestarting
        ));
        let _ = sent_json(&sent_rx);
        second_tx
            .send(ScriptRead::Message(task_event(
                second_id,
                "task-started",
                json!({}),
            )))
            .unwrap();
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::StreamingReconnect { succeeded: 1, .. }
        ));
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::RealtimeRestarted
        ));
        second_tx
            .send(ScriptRead::Disconnect(io::ErrorKind::BrokenPipe))
            .unwrap();
        loop {
            match event_rx.recv().unwrap() {
                AsrEvent::Error {
                    kind: FailureKind::Connection,
                } => break,
                AsrEvent::StreamingReconnect { .. } => {}
                event => panic!("unexpected terminal reconnect event: {event:?}"),
            }
        }
        assert!(join.join().unwrap().is_err());
        assert_eq!(open_count.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn protocol_error_is_terminal_without_reconnect() {
        let mut config = crate::config::Config::default();

        config.asr.alibaba_audio3.api_key = "test".into();
        let (script_tx, script_rx) = mpsc::channel();
        let (sent_tx, sent_rx) = mpsc::channel();
        let (closed_tx, _closed_rx) = mpsc::channel();
        let open_count = Arc::new(AtomicU64::new(0));
        let mut factory = ScriptedFactory {
            scripts: VecDeque::from([script_rx]),
            sent: sent_tx,
            closed: closed_tx,
            open_count: open_count.clone(),
        };
        let mut ids = FixedTaskIds(VecDeque::from([TASK_ID.into()]));
        let abort = AtomicBool::new(false);
        let (_control_tx, control_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let join = thread::spawn(move || {
            run_reconnect_driver(
                &config,
                AudioSpec {
                    sample_rate_hz: 16_000,
                },
                None,
                control_rx,
                &abort,
                &event_tx,
                &ManualClock::default(),
                &mut factory,
                &mut ids,
                &mut NoopPacer,
            )
        });
        let _ = sent_json(&sent_rx);
        script_tx
            .send(ScriptRead::Message(provider_event(
                "task-started",
                json!({}),
            )))
            .unwrap();
        assert!(matches!(event_rx.recv().unwrap(), AsrEvent::Ready));
        script_tx
            .send(ScriptRead::Message(Message::Text("not-json".into())))
            .unwrap();
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::Error {
                kind: FailureKind::Protocol
            }
        ));
        assert!(join.join().unwrap().is_err());
        assert_eq!(open_count.load(Ordering::SeqCst), 1);
        assert!(
            event_rx
                .try_iter()
                .all(|event| !matches!(event, AsrEvent::TranscriptReset))
        );
    }

    #[test]
    fn disconnect_after_finish_is_terminal_without_reconnect() {
        let mut config = crate::config::Config::default();

        config.asr.alibaba_audio3.api_key = "test".into();
        let (script_tx, script_rx) = mpsc::channel();
        let (sent_tx, sent_rx) = mpsc::channel();
        let (closed_tx, _closed_rx) = mpsc::channel();
        let open_count = Arc::new(AtomicU64::new(0));
        let mut factory = ScriptedFactory {
            scripts: VecDeque::from([script_rx]),
            sent: sent_tx,
            closed: closed_tx,
            open_count: open_count.clone(),
        };
        let mut ids = FixedTaskIds(VecDeque::from([TASK_ID.into()]));
        let abort = AtomicBool::new(false);
        let (control_tx, control_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let join = thread::spawn(move || {
            run_reconnect_driver(
                &config,
                AudioSpec {
                    sample_rate_hz: 16_000,
                },
                None,
                control_rx,
                &abort,
                &event_tx,
                &ManualClock::default(),
                &mut factory,
                &mut ids,
                &mut NoopPacer,
            )
        });
        let _ = sent_json(&sent_rx);
        script_tx
            .send(ScriptRead::Message(provider_event(
                "task-started",
                json!({}),
            )))
            .unwrap();
        assert!(matches!(event_rx.recv().unwrap(), AsrEvent::Ready));
        control_tx.send(crate::backend::AsrControl::Finish).unwrap();
        script_tx.send(ScriptRead::WouldBlock).unwrap();
        assert_eq!(sent_json(&sent_rx)["header"]["action"], "finish-task");
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::AudioDeliveryCompleted { .. }
        ));
        script_tx
            .send(ScriptRead::Disconnect(io::ErrorKind::ConnectionReset))
            .unwrap();
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::Error {
                kind: FailureKind::Connection
            }
        ));
        assert!(join.join().unwrap().is_err());
        assert_eq!(open_count.load(Ordering::SeqCst), 1);
        assert!(
            event_rx
                .try_iter()
                .all(|event| !matches!(event, AsrEvent::TranscriptReset))
        );
    }

    #[test]
    fn task_failed_is_terminal_without_reconnect() {
        let mut config = crate::config::Config::default();

        config.asr.alibaba_audio3.api_key = "test".into();
        let (script_tx, script_rx) = mpsc::channel();
        let (sent_tx, sent_rx) = mpsc::channel();
        let (closed_tx, _closed_rx) = mpsc::channel();
        let open_count = Arc::new(AtomicU64::new(0));
        let mut factory = ScriptedFactory {
            scripts: VecDeque::from([script_rx]),
            sent: sent_tx,
            closed: closed_tx,
            open_count: open_count.clone(),
        };
        let mut ids = FixedTaskIds(VecDeque::from([TASK_ID.into()]));
        let abort = AtomicBool::new(false);
        let (_control_tx, control_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let join = thread::spawn(move || {
            run_reconnect_driver(
                &config,
                AudioSpec {
                    sample_rate_hz: 16_000,
                },
                None,
                control_rx,
                &abort,
                &event_tx,
                &ManualClock::default(),
                &mut factory,
                &mut ids,
                &mut NoopPacer,
            )
        });
        let _ = sent_json(&sent_rx);
        script_tx
            .send(ScriptRead::Message(provider_event(
                "task-started",
                json!({}),
            )))
            .unwrap();
        assert!(matches!(event_rx.recv().unwrap(), AsrEvent::Ready));
        script_tx
            .send(ScriptRead::Message(provider_event(
                "task-failed",
                json!({}),
            )))
            .unwrap();
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::TaskFailed { .. }
        ));
        assert!(join.join().unwrap().is_err());
        assert_eq!(open_count.load(Ordering::SeqCst), 1);
        assert!(
            event_rx
                .try_iter()
                .all(|event| !matches!(event, AsrEvent::TranscriptReset))
        );
    }

    #[test]
    fn controls_are_bounded_fifo_and_finish_leaves_later_audio_queued() {
        let config = crate::config::Config::default();
        let mut retained = RetainedAudio::new(
            &config,
            AudioSpec {
                sample_rate_hz: 16_000,
            },
        );
        let (control_tx, control_rx) = mpsc::channel();
        let samples: Vec<_> = (0..=super::MAX_CONTROLS_PER_TICK)
            .map(|index| i16::try_from(index).unwrap())
            .collect();
        for sample in &samples {
            control_tx
                .send(crate::backend::AsrControl::append_pcm16(vec![*sample]))
                .unwrap();
        }
        control_tx.send(crate::backend::AsrControl::Finish).unwrap();
        control_tx
            .send(crate::backend::AsrControl::append_pcm16(vec![99]))
            .unwrap();
        let mut pending = VecDeque::new();
        let mut finish_requested = false;

        super::drain_controls(
            &control_rx,
            &mut pending,
            &mut finish_requested,
            Some(&mut retained),
        )
        .unwrap();
        assert_eq!(pending.len(), super::MAX_CONTROLS_PER_TICK);
        assert!(!finish_requested);
        super::drain_controls(
            &control_rx,
            &mut pending,
            &mut finish_requested,
            Some(&mut retained),
        )
        .unwrap();
        assert!(finish_requested);
        assert_eq!(
            pending
                .iter()
                .map(|packet| packet.samples[0])
                .collect::<Vec<_>>(),
            samples
        );
        assert_eq!(
            retained
                .packets
                .iter()
                .map(|packet| packet.samples[0])
                .collect::<Vec<_>>(),
            samples
        );
        assert_eq!(retained.sample_count, samples.len());

        super::drain_controls(
            &control_rx,
            &mut pending,
            &mut finish_requested,
            Some(&mut retained),
        )
        .unwrap();
        assert_eq!(pending.len(), samples.len());
        assert!(
            matches!(control_rx.try_recv().unwrap(), crate::backend::AsrControl::AppendPcm16 { samples, .. } if samples == [99])
        );
    }

    #[test]
    fn retained_audio_disables_without_evicting_prefix() {
        let mut config = crate::config::Config::default();
        config.audio.max_duration_secs = 1;
        let mut retained = RetainedAudio::new(&config, AudioSpec { sample_rate_hz: 4 });
        let packet = |values: &[i16]| super::PendingPacket {
            samples: Arc::from(values),
            enqueued_at: std::time::Instant::now(),
        };
        retained.retain(packet(&[1, 2]));
        retained.retain(packet(&[3, 4]));
        assert_eq!(
            retained
                .packets
                .iter()
                .flat_map(|packet| packet.samples.iter().copied().collect::<Vec<_>>())
                .collect::<Vec<_>>(),
            vec![1, 2, 3, 4]
        );
        retained.retain(packet(&[5]));
        assert!(retained.take_replay_queue().is_none());
        assert!(retained.packets.is_empty());
    }

    fn start_scripted_lifecycle(
        read_tx: &mpsc::Sender<ScriptRead>,
        checkpoint_rx: &mpsc::Receiver<SocketCheckpoint>,
        event_rx: &mpsc::Receiver<AsrEvent>,
    ) {
        assert_run_task_heartbeat(expect_sent(checkpoint_rx));
        expect_read_waiting(checkpoint_rx);
        read_tx
            .send(ScriptRead::Message(provider_event(
                "task-started",
                json!({}),
            )))
            .unwrap();
        assert!(matches!(event_rx.recv().unwrap(), AsrEvent::Ready));
        expect_read_waiting(checkpoint_rx);
    }

    fn drive_one_silent_second(
        control_tx: &mpsc::SyncSender<crate::backend::AsrControl>,
        read_tx: &mpsc::Sender<ScriptRead>,
        checkpoint_rx: &mpsc::Receiver<SocketCheckpoint>,
        clock: &ManualClock,
    ) {
        control_tx
            .send(crate::backend::AsrControl::append_pcm16(vec![
                0;
                SAMPLES_PER_PACKET
            ]))
            .unwrap();
        read_tx.send(ScriptRead::WouldBlock).unwrap();
        let Message::Binary(bytes) = expect_sent(checkpoint_rx) else {
            panic!("PCM packet must be binary");
        };
        assert_eq!(bytes.len(), SAMPLES_PER_PACKET * 2);
        assert!(bytes.iter().all(|byte| *byte == 0));
        expect_read_waiting(checkpoint_rx);
        clock.advance(Duration::from_secs(1));
        read_tx
            .send(ScriptRead::Message(heartbeat_event()))
            .unwrap();
        expect_read_waiting(checkpoint_rx);
    }

    #[test]
    fn startup_deadline_expiration_closes_with_stable_timeout_error() {
        let clock = ManualClock::default();
        let abort_flag = Arc::new(AtomicBool::new(false));
        let (control_tx, read_tx, checkpoint_rx, event_rx, join) =
            spawn_scripted_lifecycle(clock.clone(), abort_flag);

        assert_run_task_heartbeat(expect_sent(&checkpoint_rx));
        expect_read_waiting(&checkpoint_rx);
        clock.advance(Duration::from_millis(STARTUP_DEADLINE_MS + 1));
        read_tx.send(ScriptRead::WouldBlock).unwrap();
        expect_closed(&checkpoint_rx);
        drop(control_tx);

        let error = join.join().unwrap().unwrap_err();
        assert_eq!(error.to_string(), "Qwen-Audio-3 task-started timed out");
        assert!(event_rx.try_iter().next().is_none());
    }

    #[test]
    fn finalization_deadline_expiration_closes_with_stable_timeout_error() {
        let clock = ManualClock::default();
        let abort_flag = Arc::new(AtomicBool::new(false));
        let (control_tx, read_tx, checkpoint_rx, event_rx, join) =
            spawn_scripted_lifecycle(clock.clone(), abort_flag);
        start_scripted_lifecycle(&read_tx, &checkpoint_rx, &event_rx);

        control_tx.send(crate::backend::AsrControl::Finish).unwrap();
        read_tx.send(ScriptRead::WouldBlock).unwrap();
        let Message::Text(finish_text) = expect_sent(&checkpoint_rx) else {
            panic!("finish-task must be text");
        };
        let finish_payload: serde_json::Value = serde_json::from_str(&finish_text).unwrap();
        assert_eq!(finish_payload["header"]["action"], "finish-task");
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::AudioDeliveryCompleted {
                packet_count: 0,
                sample_count: 0,
                ..
            }
        ));
        expect_read_waiting(&checkpoint_rx);
        clock.advance(Duration::from_millis(FINALIZE_DEADLINE_MS + 1));
        read_tx.send(ScriptRead::WouldBlock).unwrap();
        expect_closed(&checkpoint_rx);
        drop(control_tx);

        let error = join.join().unwrap().unwrap_err();
        assert_eq!(error.to_string(), "Qwen-Audio-3 finalization timed out");
        assert!(event_rx.try_iter().all(|event| !matches!(
            event,
            AsrEvent::Partial { .. }
                | AsrEvent::SegmentFinal { .. }
                | AsrEvent::Final { .. }
                | AsrEvent::Finished
        )));
    }

    #[test]
    fn heartbeat_long_idle_finish_lifecycle_is_deterministic() {
        let clock = ManualClock::default();
        let abort_flag = Arc::new(AtomicBool::new(false));
        let (control_tx, read_tx, checkpoint_rx, event_rx, join) =
            spawn_scripted_lifecycle(clock.clone(), abort_flag);
        start_scripted_lifecycle(&read_tx, &checkpoint_rx, &event_rx);

        for _ in 0..LONG_IDLE_SECONDS {
            drive_one_silent_second(&control_tx, &read_tx, &checkpoint_rx, &clock);
        }

        control_tx.send(crate::backend::AsrControl::Finish).unwrap();
        read_tx.send(ScriptRead::WouldBlock).unwrap();
        let Message::Text(finish_text) = expect_sent(&checkpoint_rx) else {
            panic!("finish-task must be text");
        };
        let finish_payload: serde_json::Value = serde_json::from_str(&finish_text).unwrap();
        assert_eq!(finish_payload["header"]["action"], "finish-task");
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::AudioDeliveryCompleted {
                packet_count: 65,
                sample_count: 1_040_000,
                ..
            }
        ));
        expect_read_waiting(&checkpoint_rx);
        read_tx
            .send(ScriptRead::Message(provider_event(
                "task-finished",
                json!({}),
            )))
            .unwrap();
        assert!(matches!(event_rx.recv().unwrap(), AsrEvent::Finished));
        expect_closed(&checkpoint_rx);
        join.join().unwrap().unwrap();

        assert!(event_rx.try_iter().all(|event| !matches!(
            event,
            AsrEvent::Partial { .. } | AsrEvent::SegmentFinal { .. } | AsrEvent::Final { .. }
        )));
    }

    #[test]
    fn scripted_production_state_path_emits_timing_and_unchanged_transcript_events() {
        let clock = ManualClock::default();
        let abort_flag = Arc::new(AtomicBool::new(false));
        let (control_tx, read_tx, checkpoint_rx, event_rx, join) =
            spawn_scripted_lifecycle(clock, abort_flag);
        start_scripted_lifecycle(&read_tx, &checkpoint_rx, &event_rx);

        read_tx
            .send(ScriptRead::Message(provider_event(
                "result-generated",
                json!({"output": {"sentence": {
                    "sentence_id": 1,
                    "begin_time": 0,
                    "end_time": null,
                    "text": "unchanged partial",
                    "sentence_end": false,
                    "words": [
                        {"begin_time": 0, "end_time": 80, "text": "private-unit-sentinel"},
                        {"begin_time": 80, "end_time": 160, "punctuation": "private-punctuation-sentinel"}
                    ]
                }}}),
            )))
            .unwrap();
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::TimestampDiagnostics { delta }
                if delta.timestamp_bearing_result_count == 1
                    && delta.accepted_timed_unit_count == 2
                    && delta.result_with_rejected_timestamp_metadata_count == 0
                    && delta.truncated_timed_unit_count == 0
                    && delta.latest_valid_audio_end_ms == Some(160)
        ));
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::Partial { committed, unstable }
                if committed.is_empty() && unstable == "unchanged partial"
        ));
        expect_read_waiting(&checkpoint_rx);

        read_tx
            .send(ScriptRead::Message(provider_event(
                "result-generated",
                json!({"output": {"sentence": {
                    "sentence_id": 1,
                    "begin_time": 0,
                    "end_time": null,
                    "text": "unchanged malformed-timing final",
                    "sentence_end": true,
                    "words": [{"begin_time": -1, "end_time": 160}]
                }}}),
            )))
            .unwrap();
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::TimestampDiagnostics { delta }
                if delta.timestamp_bearing_result_count == 1
                    && delta.accepted_timed_unit_count == 0
                    && delta.result_with_rejected_timestamp_metadata_count == 1
        ));
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::SegmentFinal { text } if text == "unchanged malformed-timing final"
        ));
        expect_read_waiting(&checkpoint_rx);

        control_tx.send(crate::backend::AsrControl::Finish).unwrap();
        read_tx.send(ScriptRead::WouldBlock).unwrap();
        let Message::Text(finish_text) = expect_sent(&checkpoint_rx) else {
            panic!("finish-task must be text");
        };
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&finish_text).unwrap()["header"]["action"],
            "finish-task"
        );
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::AudioDeliveryCompleted { .. }
        ));
        expect_read_waiting(&checkpoint_rx);
        read_tx
            .send(ScriptRead::Message(provider_event(
                "task-finished",
                json!({"output": {"text": "ignored task output"}}),
            )))
            .unwrap();
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::Final { text } if text == "unchanged malformed-timing final"
        ));
        assert!(matches!(event_rx.recv().unwrap(), AsrEvent::Finished));
        expect_closed(&checkpoint_rx);
        join.join().unwrap().unwrap();
    }

    fn message_result(sentence_id: u64, text: &str, finalized: bool) -> Message {
        let begin = (sentence_id - 1) * 100;
        provider_event(
            "result-generated",
            json!({"output": {"sentence": {
                "sentence_id": sentence_id,
                "begin_time": begin,
                "end_time": finalized.then_some(begin + 100),
                "text": text,
                "sentence_end": finalized,
                "words": [{"begin_time": begin, "end_time": begin + 100, "text": text, "punctuation": ""}]
            }}}),
        )
    }

    #[test]
    fn message_scripted_production_path_replaces_sentences_and_waits_for_post_stop_finals() {
        let (control_tx, read_tx, checkpoint_rx, event_rx, join) =
            spawn_scripted_lifecycle_for_model(
                ManualClock::default(),
                Arc::new(AtomicBool::new(false)),
                AUDIO3_MESSAGE_MODEL,
            );
        start_scripted_lifecycle(&read_tx, &checkpoint_rx, &event_rx);
        let empty_begin = provider_event(
            "result-generated",
            json!({"output": {"sentence": {
                "sentence_id": 1, "begin_time": 0, "end_time": null,
                "text": "", "sentence_begin": true, "sentence_end": false, "words": []
            }}}),
        );
        let heartbeat = provider_event(
            "result-generated",
            json!({"output": {"sentence": {
                "sentence_id": 0, "begin_time": 0, "end_time": null,
                "text": HEARTBEAT_TEXT_SENTINEL, "heartbeat": true, "sentence_end": false
            }}}),
        );
        for message in [
            empty_begin.clone(),
            message_result(1, "嗯打开", false),
            message_result(1, "嗯打开设置", false),
            message_result(1, "嗯打开设置", false),
            heartbeat.clone(),
            empty_begin,
            message_result(1, "打开设置。", true),
            message_result(1, "打开设置。", true),
            message_result(1, "过期中间结果", false),
            message_result(2, "然后保存", false),
            message_result(2, "然后保存。", true),
            message_result(1, "打开语音设置。", true),
            message_result(2, "然后保存。", true),
            message_result(3, "退出", false),
        ] {
            read_tx.send(ScriptRead::Message(message)).unwrap();
            expect_read_waiting(&checkpoint_rx);
        }

        control_tx.send(crate::backend::AsrControl::Finish).unwrap();
        read_tx.send(ScriptRead::WouldBlock).unwrap();
        let Message::Text(finish) = expect_sent(&checkpoint_rx) else {
            panic!("expected finish-task");
        };
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&finish).unwrap()["header"]["action"],
            "finish-task"
        );
        expect_read_waiting(&checkpoint_rx);
        for message in [
            heartbeat,
            message_result(3, "退出程序。", true),
            message_result(3, "退出程序。", true),
            message_result(4, "未完成的草稿", false),
        ] {
            read_tx.send(ScriptRead::Message(message)).unwrap();
            expect_read_waiting(&checkpoint_rx);
        }
        read_tx.send(ScriptRead::Message(provider_event("task-finished", json!({
            "output": {}, "usage": {"duration": 6, "input_tokens": 80, "output_tokens": 16, "total_tokens": 96}
        })))).unwrap();
        expect_closed(&checkpoint_rx);
        join.join().unwrap().unwrap();

        let mut finished = 0;
        let mut delivery = 0;
        let transcript_events: Vec<_> = event_rx
            .try_iter()
            .filter_map(|event| match event {
                AsrEvent::Partial {
                    committed,
                    unstable,
                } => Some(format!("partial:{committed}|{unstable}")),
                AsrEvent::SegmentFinal { text } => Some(format!("segment:{text}")),
                AsrEvent::Final { text } => Some(format!("final:{text}")),
                AsrEvent::Finished => {
                    finished += 1;
                    None
                }
                AsrEvent::AudioDeliveryCompleted { .. } => {
                    delivery += 1;
                    None
                }
                AsrEvent::TimestampDiagnostics { .. } => None,
                event => panic!("unexpected event: {event:?}"),
            })
            .collect();
        assert_eq!(
            transcript_events,
            [
                "partial:|嗯打开",
                "partial:|嗯打开设置",
                "segment:打开设置。",
                "partial:打开设置。|然后保存",
                "segment:打开设置。然后保存。",
                "segment:打开语音设置。然后保存。",
                "partial:打开语音设置。然后保存。|退出",
                "segment:打开语音设置。然后保存。退出程序。",
                "partial:打开语音设置。然后保存。退出程序。|未完成的草稿",
                "final:打开语音设置。然后保存。退出程序。",
            ]
        );
        assert_eq!(finished, 1);
        assert_eq!(delivery, 1);
    }

    fn scripted_completion(
        model: &str,
        results: Vec<Message>,
        output: serde_json::Value,
    ) -> Vec<AsrEvent> {
        let mut config = crate::config::Config::default();
        config.asr.alibaba_audio3.model = model.into();
        let (control_tx, control_rx) = mpsc::channel();
        let (read_tx, read_rx) = mpsc::channel();
        let (checkpoint_tx, _checkpoint_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        control_tx.send(crate::backend::AsrControl::Finish).unwrap();
        read_tx
            .send(ScriptRead::Message(provider_event(
                "task-started",
                json!({}),
            )))
            .unwrap();
        for message in results {
            read_tx.send(ScriptRead::Message(message)).unwrap();
        }
        read_tx
            .send(ScriptRead::Message(provider_event(
                "task-finished",
                json!({"output": output}),
            )))
            .unwrap();
        run_established_socket(
            &mut ScriptedSocket {
                read_rx,
                checkpoint_tx,
            },
            &ManualClock::default(),
            EstablishedSession {
                config: &config,
                spec: AudioSpec {
                    sample_rate_hz: 16_000,
                },
                task_id: TASK_ID,
                startup_deadline: STARTUP_DEADLINE_MS,
                control_rx,
                abort_flag: &AtomicBool::new(false),
                event_tx: &event_tx,
            },
        )
        .unwrap();
        event_rx.try_iter().collect()
    }

    #[test]
    fn message_nonempty_results_without_valid_sentence_ids_are_protocol_errors() {
        for sentence in [
            json!({"text": "private transcript", "sentence_end": false}),
            json!({"sentence_id": 0, "text": "private transcript", "sentence_end": true}),
            json!({"sentence_id": "1", "text": "private transcript", "sentence_end": true}),
        ] {
            let (_control_tx, read_tx, checkpoint_rx, event_rx, join) =
                spawn_scripted_lifecycle_for_model(
                    ManualClock::default(),
                    Arc::new(AtomicBool::new(false)),
                    CUSTOM_MESSAGE_MODEL,
                );
            start_scripted_lifecycle(&read_tx, &checkpoint_rx, &event_rx);
            read_tx
                .send(ScriptRead::Message(provider_event(
                    "result-generated",
                    json!({"output": {"sentence": sentence}}),
                )))
                .unwrap();
            assert!(matches!(
                event_rx.recv().unwrap(),
                AsrEvent::TimestampDiagnostics { .. }
            ));
            assert!(matches!(
                event_rx.recv().unwrap(),
                AsrEvent::Error {
                    kind: FailureKind::Protocol
                }
            ));
            let error = join.join().unwrap().unwrap_err();
            assert_eq!(
                error.to_string(),
                "Qwen-Audio-3 Message result is missing a valid sentence ID"
            );
            assert!(!format!("{error:#}").contains("private transcript"));
            assert!(event_rx.try_iter().next().is_none());
        }
    }

    #[test]
    fn message_never_promotes_unfinished_partials_or_task_output_to_final() {
        for results in [
            vec![message_result(1, "unfinished", false)],
            vec![
                message_result(1, "removed by polishing", false),
                message_result(1, "", true),
                message_result(1, "stale", false),
            ],
        ] {
            let events = scripted_completion(
                AUDIO3_MESSAGE_MODEL,
                results,
                json!({"text": "not a sentence final"}),
            );
            assert!(
                events
                    .iter()
                    .any(|event| matches!(event, AsrEvent::Finished))
            );
            assert!(
                events
                    .iter()
                    .all(|event| !matches!(event, AsrEvent::Final { .. }))
            );
        }
    }

    #[test]
    fn message_preserves_distinct_identical_sentences_and_english_preview_spacing() {
        let events = scripted_completion(
            AUDIO3_MESSAGE_MODEL,
            vec![
                message_result(1, "hello", true),
                message_result(2, "hello", false),
                message_result(2, "hello", true),
                message_result(2, "hello", true),
            ],
            json!({}),
        );
        assert!(events.iter().any(|event| matches!(event,
            AsrEvent::Partial { committed, unstable } if committed == "hello" && unstable == " hello"
        )));
        assert!(events.iter().any(|event| matches!(event,
            AsrEvent::Final { text } if text == "hello hello"
        )));
    }

    #[test]
    fn configured_model_ids_share_message_finalization_rules() {
        for model in [AUDIO3_MESSAGE_MODEL, CUSTOM_MESSAGE_MODEL] {
            for output in [json!({}), json!({"text": "ignored task output"})] {
                let events = scripted_completion(
                    model,
                    vec![
                        message_result(1, "hello", true),
                        message_result(1, "hello", true),
                        message_result(2, "draft", false),
                    ],
                    output,
                );
                let finals: Vec<_> = events
                    .iter()
                    .filter_map(|event| match event {
                        AsrEvent::Final { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                assert_eq!(finals, ["hello"]);
                assert_eq!(
                    events
                        .iter()
                        .filter(|event| matches!(event, AsrEvent::SegmentFinal { .. }))
                        .count(),
                    1
                );
                assert_eq!(
                    events
                        .iter()
                        .filter(|event| matches!(event, AsrEvent::Finished))
                        .count(),
                    1
                );
            }
        }
    }

    #[test]
    fn heartbeat_long_idle_cancellation_is_observed_on_next_retryable_read_and_closes() {
        let clock = ManualClock::default();
        let abort_flag = Arc::new(AtomicBool::new(false));
        let (control_tx, read_tx, checkpoint_rx, event_rx, join) =
            spawn_scripted_lifecycle(clock.clone(), abort_flag.clone());
        start_scripted_lifecycle(&read_tx, &checkpoint_rx, &event_rx);

        for _ in 0..LONG_IDLE_SECONDS {
            drive_one_silent_second(&control_tx, &read_tx, &checkpoint_rx, &clock);
        }

        abort_flag.store(true, Ordering::SeqCst);
        read_tx.send(ScriptRead::WouldBlock).unwrap();
        expect_closed(&checkpoint_rx);
        drop(control_tx);
        join.join().unwrap().unwrap();

        assert!(event_rx.try_iter().all(|event| !matches!(
            event,
            AsrEvent::Partial { .. }
                | AsrEvent::SegmentFinal { .. }
                | AsrEvent::Final { .. }
                | AsrEvent::AudioDeliveryCompleted { .. }
                | AsrEvent::Finished
        )));
    }

    #[test]
    fn websocket_request_uses_bearer_authorization() {
        let request = websocket_request("ws://127.0.0.1:1234/inference", "test-key").unwrap();
        assert_eq!(
            request.headers()[tungstenite::http::header::AUTHORIZATION],
            "Bearer test-key"
        );
    }

    #[test]
    fn workspace_websocket_request_uses_generated_host_and_bearer_auth() {
        let mut audio3 = AlibabaAudio3Config {
            workspace_id: "llm-test".into(),
            ..Default::default()
        };
        for (region, id) in [
            (Audio3Region::Beijing, "cn-beijing"),
            (Audio3Region::Singapore, "ap-southeast-1"),
        ] {
            audio3.region = region;
            let request = websocket_request_for_config(&audio3, "test-key").unwrap();
            assert_eq!(
                request.uri().to_string(),
                format!("wss://llm-test.{id}.maas.aliyuncs.com/api-ws/v1/inference")
            );
            assert_eq!(
                request.headers()["host"],
                format!("llm-test.{id}.maas.aliyuncs.com")
            );
            assert_eq!(request.headers()["authorization"], "Bearer test-key");
        }
        audio3.workspace_id.clear();
        assert!(websocket_request_for_config(&audio3, "test-key").is_err());
    }

    #[test]
    fn production_websocket_request_seam_uses_resolved_target() {
        let mut audio3 = AlibabaAudio3Config {
            endpoint_mode: Audio3EndpointMode::Regional,
            region: Audio3Region::Singapore,
            ..AlibabaAudio3Config::default()
        };
        let request = websocket_request_for_config(&audio3, "test-key").unwrap();
        assert_eq!(
            request.uri().to_string(),
            crate::config::AUDIO3_SINGAPORE_STREAMING_ENDPOINT
        );

        audio3.endpoint_mode = Audio3EndpointMode::Custom;
        audio3.endpoint = "ws://127.0.0.1:1234/custom?opaque=a%2Fb&x=1".into();
        let custom = websocket_request_for_config(&audio3, "test-key").unwrap();
        assert_eq!(
            custom.uri().to_string(),
            "ws://127.0.0.1:1234/custom?opaque=a%2Fb&x=1"
        );

        const ENDPOINT_SENTINEL: &str = "private endpoint construction sentinel";
        audio3.endpoint = ENDPOINT_SENTINEL.into();
        let error = websocket_request_for_config(&audio3, "test-key")
            .expect_err("malformed custom target must fail generically");
        assert_eq!(
            error.to_string(),
            "failed to build Qwen-Audio-3 websocket request"
        );
        assert!(!format!("{error:#}").contains(ENDPOINT_SENTINEL));
    }

    #[test]
    fn websocket_handshake_failure_discards_raw_error_and_source_chain() {
        const SENTINEL: &str = "private TLS certificate host and route sentinel";
        let error = sanitize_websocket_handshake_failure(io::Error::other(SENTINEL));

        assert_eq!(error.to_string(), "Qwen-Audio-3 websocket handshake failed");
        assert_eq!(
            format!("{error:#}"),
            "Qwen-Audio-3 websocket handshake failed"
        );
        assert!(!error.to_string().contains(SENTINEL));
        assert!(!format!("{error:#}").contains(SENTINEL));
    }

    #[test]
    fn message_run_task_sends_only_supported_controls_and_preserves_context() {
        let context = two_round_context();
        let vocabulary = [Audio3VocabularyTerm {
            term: "Voice Input".into(),
            weight: 5,
        }];
        let envelope = run_task_envelope(
            TASK_ID,
            AUDIO3_MESSAGE_MODEL,
            AudioSpec {
                sample_rate_hz: 16_000,
            },
            Audio3RequestControls {
                language: Language::Japanese,
                language_hints_enabled: true,
                heartbeat_enabled: true,
                recognition: EffectiveAudio3RecognitionControls {
                    max_sentence_silence_ms: 400,
                    speech_noise_threshold: Some(0.25),
                },
                vocabulary: &vocabulary,
                session_context: Some(&context),
            },
        );
        assert_eq!(envelope["payload"]["model"], AUDIO3_MESSAGE_MODEL);
        assert_eq!(
            envelope["payload"]["parameters"],
            json!({
                "format": "pcm",
                "sample_rate": 16_000,
                "heartbeat": true,
                "max_sentence_silence": 400,
                "speech_noise_threshold": 0.25,
                "language_hints": ["ja", "en"],
                "vocabulary": {"Voice Input": 5},
                "intermediate_result_enabled": true,
                "disfluency_removal_enabled": true
            })
        );
        assert_eq!(
            envelope["payload"]["input"]["context"],
            json!(context.messages)
        );
    }

    #[test]
    fn message_rejects_non_16khz_audio_for_all_configured_model_ids() {
        for model in [AUDIO3_MESSAGE_MODEL, CUSTOM_MESSAGE_MODEL] {
            let mut config = crate::config::Config::default();
            config.asr.alibaba_audio3.model = model.into();
            let (read_tx, read_rx) = mpsc::channel();
            let (checkpoint_tx, checkpoint_rx) = mpsc::channel();
            let (event_tx, _event_rx) = mpsc::channel();
            let mut socket = ScriptedSocket {
                read_rx,
                checkpoint_tx,
            };
            read_tx
                .send(ScriptRead::Message(provider_event(
                    "task-started",
                    json!({}),
                )))
                .unwrap();
            let result = start_task(
                &mut socket,
                &ManualClock::default(),
                &config,
                AudioSpec {
                    sample_rate_hz: 8_000,
                },
                None,
                TASK_ID,
                STARTUP_DEADLINE_MS,
                &AtomicBool::new(false),
                &event_tx,
                None,
            );
            assert_eq!(
                result.unwrap_err().to_string(),
                "Qwen-Audio-3 Message requires 16000 Hz audio"
            );
            assert!(checkpoint_rx.try_recv().is_err());
        }
    }

    #[test]
    fn standard_run_task_envelope_uses_message_protocol() {
        let audio3 = AlibabaAudio3Config::default();
        assert_eq!(
            run_task_envelope(
                TASK_ID,
                &audio3.model,
                AudioSpec {
                    sample_rate_hz: 16_000,
                },
                Audio3RequestControls {
                    language: Language::SimplifiedChinese,
                    language_hints_enabled: true,
                    heartbeat_enabled: true,
                    recognition: audio3.effective_recognition_controls(),
                    vocabulary: &[],
                    session_context: None,
                },
            ),
            json!({
                "header": {
                    "action": "run-task",
                    "task_id": TASK_ID,
                    "streaming": "duplex"
                },
                "payload": {
                    "task_group": "audio",
                    "task": "asr",
                    "function": "recognition",
                    "model": AUDIO3_MESSAGE_MODEL,
                    "input": {},
                    "parameters": {
                        "format": "pcm",
                        "sample_rate": 16_000,
                        "language_hints": ["zh", "en"],
                        "heartbeat": true,
                        "max_sentence_silence": 800,
                        "intermediate_result_enabled": true,
                        "disfluency_removal_enabled": true
                    }
                }
            })
        );
    }

    #[test]
    fn run_task_envelope_preserves_two_round_context_roles_and_types() {
        let context = two_round_context();
        let envelope = run_task_envelope(
            TASK_ID,
            "model",
            AudioSpec {
                sample_rate_hz: 16_000,
            },
            Audio3RequestControls {
                language: Language::English,
                language_hints_enabled: false,
                heartbeat_enabled: false,
                recognition: AlibabaAudio3Config::default().effective_recognition_controls(),
                vocabulary: &[],
                session_context: Some(&context),
            },
        );
        assert_eq!(
            envelope["payload"]["input"],
            json!({"context": context.messages})
        );
        let messages = envelope["payload"]["input"]["context"].as_array().unwrap();
        assert_eq!(messages.len(), 4);
        for (index, message) in messages.iter().enumerate() {
            let (role, content_type) = if index % 2 == 0 {
                ("user", "input_text")
            } else {
                ("assistant", "text")
            };
            assert_eq!(message["role"], role);
            assert_eq!(message["content"][0]["type"], content_type);
            assert!(message.get("source").is_none());
        }
        assert!(!envelope.to_string().contains("continue-task"));
    }

    #[test]
    fn run_task_envelope_sends_explicit_controls_and_omits_empty_vocabulary() {
        let disabled = run_task_envelope(
            TASK_ID,
            "model",
            AudioSpec {
                sample_rate_hz: 16_000,
            },
            Audio3RequestControls {
                language: Language::English,
                language_hints_enabled: false,
                heartbeat_enabled: false,
                recognition: EffectiveAudio3RecognitionControls {
                    max_sentence_silence_ms: 200,
                    speech_noise_threshold: None,
                },
                vocabulary: &[],
                session_context: None,
            },
        );
        assert_eq!(
            disabled["payload"]["parameters"],
            json!({
                "format": "pcm",
                "sample_rate": 16_000,
                "heartbeat": false,
                "max_sentence_silence": 200,
                "intermediate_result_enabled": true,
                "disfluency_removal_enabled": true
            })
        );

        let vocabulary = [
            Audio3VocabularyTerm {
                term: " Voice Input ".into(),
                weight: 5,
            },
            Audio3VocabularyTerm {
                term: "语音输入".into(),
                weight: 50,
            },
        ];
        let custom_audio3 = AlibabaAudio3Config {
            model: CUSTOM_MESSAGE_MODEL.into(),
            recognition_preset: Audio3RecognitionPreset::Custom,
            max_sentence_silence_ms: 6_000,
            speech_noise_threshold: Some(0.25),
            ..AlibabaAudio3Config::default()
        };
        let configured = run_task_envelope(
            TASK_ID,
            &custom_audio3.model,
            AudioSpec {
                sample_rate_hz: 16_000,
            },
            Audio3RequestControls {
                language: Language::Japanese,
                language_hints_enabled: true,
                heartbeat_enabled: true,
                recognition: custom_audio3.effective_recognition_controls(),
                vocabulary: &vocabulary,
                session_context: None,
            },
        );
        assert_eq!(
            configured["payload"]["parameters"]["language_hints"],
            json!(["ja", "en"])
        );
        assert_eq!(
            configured["payload"]["parameters"]["vocabulary"],
            json!({"Voice Input": 5, "语音输入": 50})
        );
        assert_eq!(
            configured["payload"]["parameters"]["max_sentence_silence"],
            6_000
        );
        assert_eq!(configured["payload"]["model"], CUSTOM_MESSAGE_MODEL);
        assert_eq!(
            configured["payload"]["parameters"],
            json!({
                "format": "pcm",
                "sample_rate": 16_000,
                "heartbeat": true,
                "max_sentence_silence": 6_000,
                "speech_noise_threshold": 0.25,
                "language_hints": ["ja", "en"],
                "vocabulary": {"Voice Input": 5, "语音输入": 50},
                "intermediate_result_enabled": true,
                "disfluency_removal_enabled": true
            })
        );
    }

    #[test]
    fn candidate_presets_send_only_their_effective_request_fields() {
        let mut audio3 = AlibabaAudio3Config {
            recognition_preset: Audio3RecognitionPreset::LowLatencyDictation,
            ..AlibabaAudio3Config::default()
        };
        let low_latency = run_task_envelope(
            TASK_ID,
            &audio3.model,
            AudioSpec {
                sample_rate_hz: 16_000,
            },
            Audio3RequestControls {
                language: Language::English,
                language_hints_enabled: false,
                heartbeat_enabled: false,
                recognition: audio3.effective_recognition_controls(),
                vocabulary: &[],
                session_context: None,
            },
        );
        let low_parameters = &low_latency["payload"]["parameters"];
        assert_eq!(
            low_parameters,
            &json!({
                "format": "pcm",
                "sample_rate": 16_000,
                "heartbeat": false,
                "max_sentence_silence": 400,
                "intermediate_result_enabled": true,
                "disfluency_removal_enabled": true
            })
        );

        audio3.recognition_preset = Audio3RecognitionPreset::LongForm;
        let long_form = run_task_envelope(
            TASK_ID,
            &audio3.model,
            AudioSpec {
                sample_rate_hz: 16_000,
            },
            Audio3RequestControls {
                language: Language::English,
                language_hints_enabled: false,
                heartbeat_enabled: false,
                recognition: audio3.effective_recognition_controls(),
                vocabulary: &[],
                session_context: None,
            },
        );
        let long_parameters = &long_form["payload"]["parameters"];
        assert_eq!(
            long_parameters,
            &json!({
                "format": "pcm",
                "sample_rate": 16_000,
                "heartbeat": false,
                "max_sentence_silence": 1_300,
                "intermediate_result_enabled": true,
                "disfluency_removal_enabled": true
            })
        );
    }

    #[test]
    fn finish_task_envelope_matches_dashscope_protocol() {
        assert_eq!(
            finish_task_envelope(TASK_ID),
            json!({
                "header": {
                    "action": "finish-task",
                    "task_id": TASK_ID,
                    "streaming": "duplex"
                },
                "payload": { "input": {} }
            })
        );
    }

    #[test]
    fn parses_correlated_task_lifecycle_events() {
        let started = Message::Text(
            json!({
                "header": {"event": "task-started", "task_id": TASK_ID},
                "payload": {}
            })
            .to_string(),
        );
        assert_eq!(
            parse_server_event(started, TASK_ID).unwrap(),
            Some(ServerEvent::TaskStarted)
        );

        let finished = Message::Text(
            json!({
                "header": {"event": "task-finished", "task_id": TASK_ID},
                "payload": {"output": {}, "usage": {"duration": 1}}
            })
            .to_string(),
        );
        assert_eq!(
            parse_server_event(finished, TASK_ID).unwrap(),
            Some(ServerEvent::TaskFinished)
        );
    }

    #[test]
    fn parses_correlated_partial_and_final_sentence_results() {
        let timestamp_summary = Audio3TimestampSummary {
            timestamp_bearing_result_count: 1,
            accepted_timed_unit_count: 1,
            latest_valid_audio_end_ms: Some(100),
            ..Audio3TimestampSummary::default()
        };
        assert_eq!(
            parse_server_event(message_result(1, "hello", false), TASK_ID).unwrap(),
            Some(ServerEvent::ResultGenerated {
                text: "hello".into(),
                sentence_id: Some(1),
                sentence_final: false,
                timestamp_summary,
            })
        );
        assert_eq!(
            parse_server_event(message_result(1, "hello world", true), TASK_ID).unwrap(),
            Some(ServerEvent::ResultGenerated {
                text: "hello world".into(),
                sentence_id: Some(1),
                sentence_final: true,
                timestamp_summary,
            })
        );
    }

    #[test]
    fn parses_official_sentence_timing_shape_without_retaining_unit_text() {
        const WORD_TEXT_SENTINEL: &str = "private-word-text-sentinel";
        const PUNCTUATION_SENTINEL: &str = "private-punctuation-sentinel";
        let (partial_text, partial_final, partial_summary) = parse_result_sentence(json!({
            "sentence_id": 1,
            "begin_time": 100,
            "end_time": null,
            "text": "partial transcript",
            "sentence_end": false,
            "words": [
                {"begin_time": 100, "end_time": 180, "text": WORD_TEXT_SENTINEL},
                {"begin_time": 180, "end_time": 250, "punctuation": PUNCTUATION_SENTINEL}
            ]
        }));
        assert_eq!(partial_text, "partial transcript");
        assert!(!partial_final);
        assert_eq!(
            partial_summary,
            Audio3TimestampSummary {
                timestamp_bearing_result_count: 1,
                accepted_timed_unit_count: 2,
                result_with_rejected_timestamp_metadata_count: 0,
                truncated_timed_unit_count: 0,
                latest_valid_audio_end_ms: Some(250),
            }
        );

        let (final_text, final_sentence, final_summary) = parse_result_sentence(json!({
            "sentence_id": 1,
            "begin_time": 100,
            "end_time": 320,
            "text": "final transcript",
            "sentence_end": true,
            "words": [
                {"begin_time": 100, "end_time": 200, "text": WORD_TEXT_SENTINEL},
                {"begin_time": 200, "end_time": 320, "punctuation": PUNCTUATION_SENTINEL}
            ]
        }));
        assert_eq!(final_text, "final transcript");
        assert!(final_sentence);
        assert_eq!(final_summary.accepted_timed_unit_count, 2);
        assert_eq!(final_summary.latest_valid_audio_end_ms, Some(320));
        let telemetry_debug = format!(
            "{:?}{:?}",
            TimestampDiagnosticsDelta::from(partial_summary),
            TimestampDiagnosticsDelta::from(final_summary)
        );
        assert!(!telemetry_debug.contains(WORD_TEXT_SENTINEL));
        assert!(!telemetry_debug.contains(PUNCTUATION_SENTINEL));

        let raw = provider_event(
            "result-generated",
            json!({"output": {"sentence": {
                "sentence_id": 1,
                "begin_time": 100,
                "end_time": null,
                "text": "borrowed transcript",
                "sentence_end": false,
                "words": [{
                    "begin_time": 100,
                    "end_time": 180,
                    "text": WORD_TEXT_SENTINEL,
                    "punctuation": PUNCTUATION_SENTINEL
                }]
            }}}),
        );
        let Message::Text(raw) = raw else {
            panic!("provider event must be text");
        };
        let retained_words = {
            let envelope: BorrowedResultEnvelope<'_> = serde_json::from_str(&raw).unwrap();
            let mut sentence = envelope.payload.output.sentence;
            assert!(matches!(sentence.text, Some(Cow::Borrowed(_))));
            sentence.words.take().unwrap()
        };
        drop(raw);
        let retained_debug = format!("{retained_words:?}");
        assert!(!retained_debug.contains(WORD_TEXT_SENTINEL));
        assert!(!retained_debug.contains(PUNCTUATION_SENTINEL));
    }

    #[test]
    fn partial_end_time_missing_is_rejected_but_explicit_null_allows_lower_bounded_units() {
        let (_, _, valid_null) = parse_result_sentence(json!({
            "sentence_id": 1,
            "begin_time": 100,
            "end_time": null,
            "text": "partial",
            "sentence_end": false,
            "words": [{"begin_time": 100, "end_time": 240}]
        }));
        assert_eq!(valid_null.accepted_timed_unit_count, 1);
        assert_eq!(valid_null.result_with_rejected_timestamp_metadata_count, 0);
        assert_eq!(valid_null.latest_valid_audio_end_ms, Some(240));

        let (_, _, missing) = parse_result_sentence(json!({
            "sentence_id": 1,
            "begin_time": 100,
            "text": "partial",
            "sentence_end": false,
            "words": [{"begin_time": 100, "end_time": 240}]
        }));
        assert_eq!(missing.accepted_timed_unit_count, 0);
        assert_eq!(missing.result_with_rejected_timestamp_metadata_count, 1);
        assert_eq!(missing.latest_valid_audio_end_ms, None);
    }

    #[test]
    fn partial_null_end_rejects_units_below_sentence_begin_without_an_upper_bound() {
        let (_, _, summary) = parse_result_sentence(json!({
            "sentence_id": 2,
            "begin_time": 100,
            "end_time": null,
            "text": "partial",
            "sentence_end": false,
            "words": [
                {"begin_time": 99, "end_time": 120},
                {"begin_time": 1_000_000, "end_time": 1_000_100}
            ]
        }));
        assert_eq!(summary.accepted_timed_unit_count, 1);
        assert_eq!(summary.result_with_rejected_timestamp_metadata_count, 1);
        assert_eq!(summary.latest_valid_audio_end_ms, Some(1_000_100));
    }

    #[test]
    fn invalid_required_sentence_bounds_reject_all_units_and_preserve_text() {
        let (text, sentence_final, summary) = parse_result_sentence(json!({
            "sentence_id": 3,
            "begin_time": 500,
            "end_time": 100,
            "text": "preserved despite invalid bounds",
            "sentence_end": true,
            "words": [
                {"begin_time": 100, "end_time": 120},
                {"begin_time": 120, "end_time": 140}
            ]
        }));
        assert_eq!(text, "preserved despite invalid bounds");
        assert!(sentence_final);
        assert_eq!(summary.accepted_timed_unit_count, 0);
        assert_eq!(summary.result_with_rejected_timestamp_metadata_count, 1);
        assert_eq!(summary.latest_valid_audio_end_ms, None);
    }

    #[test]
    fn many_timestamp_defects_increment_rejected_result_count_exactly_once() {
        let (text, _, summary) = parse_result_sentence(json!({
            "sentence_id": 0,
            "begin_time": "invalid-begin",
            "end_time": null,
            "text": "unchanged malformed result",
            "sentence_end": true,
            "words": [
                {"begin_time": -1, "end_time": 2},
                {"begin_time": 5, "end_time": 4},
                "invalid-unit-shape"
            ]
        }));
        assert_eq!(text, "unchanged malformed result");
        assert_eq!(summary.timestamp_bearing_result_count, 1);
        assert_eq!(summary.accepted_timed_unit_count, 0);
        assert_eq!(summary.result_with_rejected_timestamp_metadata_count, 1);
    }

    #[test]
    fn duplicate_sentence_timing_fields_keep_first_and_reject_once_in_either_order() {
        let cases = [
            r#""sentence_id":"private-invalid","sentence_id":7,"begin_time":10,"end_time":20,"text":"preserved transcript","sentence_end":true"#,
            r#""sentence_id":7,"sentence_id":{"private":"invalid"},"begin_time":10,"end_time":20,"text":"preserved transcript","sentence_end":true"#,
            r#""sentence_id":7,"begin_time":"private-invalid","begin_time":10,"end_time":20,"text":"preserved transcript","sentence_end":true"#,
            r#""sentence_id":7,"begin_time":10,"begin_time":{"private":"invalid"},"end_time":20,"text":"preserved transcript","sentence_end":true"#,
            r#""sentence_id":7,"begin_time":10,"end_time":"private-invalid","end_time":20,"text":"preserved transcript","sentence_end":true"#,
            r#""sentence_id":7,"begin_time":10,"end_time":20,"end_time":{"private":"invalid"},"text":"preserved transcript","sentence_end":true"#,
        ];

        for fields in cases {
            let (text, sentence_final, summary) = parse_raw_result_sentence(fields);
            assert_eq!(text, "preserved transcript");
            assert!(sentence_final);
            assert_eq!(summary.timestamp_bearing_result_count, 1);
            assert_eq!(summary.result_with_rejected_timestamp_metadata_count, 1);
        }
    }

    #[test]
    fn duplicate_words_keep_only_first_array_and_handle_truncation_deterministically() {
        let words = (0..=MAX_TIMED_UNITS_PER_RESULT)
            .map(|index| {
                let begin = u64::try_from(index).unwrap().saturating_mul(2);
                json!({"begin_time": begin, "end_time": begin + 1})
            })
            .collect::<Vec<_>>();
        let words = serde_json::to_string(&words).unwrap();

        let first_array = format!(
            r#""sentence_id":7,"begin_time":0,"end_time":2000,"words":{words},"words":{{"private":"ignored"}},"text":"preserved transcript","sentence_end":true"#
        );
        let (text, _, summary) = parse_raw_result_sentence(&first_array);
        assert_eq!(text, "preserved transcript");
        assert_eq!(
            summary.accepted_timed_unit_count,
            u64::try_from(MAX_TIMED_UNITS_PER_RESULT).unwrap()
        );
        assert_eq!(summary.truncated_timed_unit_count, 1);
        assert_eq!(summary.result_with_rejected_timestamp_metadata_count, 1);

        let first_invalid = format!(
            r#""sentence_id":7,"begin_time":0,"end_time":2000,"words":{{"private":"invalid"}},"words":{words},"text":"preserved transcript","sentence_end":true"#
        );
        let (text, _, summary) = parse_raw_result_sentence(&first_invalid);
        assert_eq!(text, "preserved transcript");
        assert_eq!(summary.accepted_timed_unit_count, 0);
        assert_eq!(summary.truncated_timed_unit_count, 0);
        assert_eq!(summary.result_with_rejected_timestamp_metadata_count, 1);
    }

    #[test]
    fn duplicate_timed_unit_bounds_invalidate_units_in_either_order() {
        let units = [
            r#"{"begin_time":"private-invalid","begin_time":10,"end_time":20}"#,
            r#"{"begin_time":10,"begin_time":{"private":"invalid"},"end_time":20}"#,
            r#"{"begin_time":10,"end_time":"private-invalid","end_time":20}"#,
            r#"{"begin_time":10,"end_time":20,"end_time":{"private":"invalid"}}"#,
        ];

        for unit in units {
            let fields = format!(
                r#""sentence_id":7,"begin_time":0,"end_time":100,"words":[{unit}],"text":"preserved transcript","sentence_end":true"#
            );
            let (text, sentence_final, summary) = parse_raw_result_sentence(&fields);
            assert_eq!(text, "preserved transcript");
            assert!(sentence_final);
            assert_eq!(summary.accepted_timed_unit_count, 0);
            assert_eq!(summary.result_with_rejected_timestamp_metadata_count, 1);
        }
    }

    #[test]
    fn duplicate_core_result_fields_are_sanitized_protocol_errors_in_either_order() {
        const FIRST_SENTINEL: &str = "private-first-core-value";
        const SECOND_SENTINEL: &str = "private-second-core-value";
        let cases = [
            r#""text":"private-first-core-value","text":"private-second-core-value","sentence_end":false"#,
            r#""text":"private-second-core-value","text":"private-first-core-value","sentence_end":false"#,
            r#""text":"transcript","heartbeat":false,"heartbeat":true,"sentence_end":false"#,
            r#""text":"transcript","heartbeat":true,"heartbeat":false,"sentence_end":false"#,
            r#""text":"transcript","sentence_end":false,"sentence_end":true"#,
            r#""text":"transcript","sentence_end":true,"sentence_end":false"#,
        ];

        for fields in cases {
            let error = parse_server_event(raw_result_sentence(fields), TASK_ID).unwrap_err();
            assert_eq!(
                error.to_string(),
                "failed to parse Qwen-Audio-3 result-generated event"
            );
            let error = format!("{error:#}");
            assert!(!error.contains(FIRST_SENTINEL));
            assert!(!error.contains(SECOND_SENTINEL));
            assert!(!error.contains("transcript"));
        }
    }

    #[test]
    fn duplicate_unknown_sentence_and_timed_unit_fields_remain_ignored() {
        let (text, _, summary) = parse_raw_result_sentence(
            r#""sentence_id":7,"begin_time":10,"end_time":20,"unknown":{"private":1},"unknown":[2],"words":[{"begin_time":10,"end_time":20,"unknown":1,"unknown":{"private":2}}],"text":"transcript","sentence_end":true"#,
        );
        assert_eq!(text, "transcript");
        assert_eq!(summary.accepted_timed_unit_count, 1);
        assert_eq!(summary.result_with_rejected_timestamp_metadata_count, 0);
    }

    #[test]
    fn result_larger_than_64_kib_preserves_text_and_semantically_truncates_units() {
        const UNIT_COUNT: usize = 3_000;
        let words = (0..UNIT_COUNT)
            .map(|index| {
                let begin = u64::try_from(index).unwrap().saturating_mul(2);
                json!({"begin_time": begin, "end_time": begin + 1})
            })
            .collect::<Vec<_>>();
        let message = provider_event(
            "result-generated",
            json!({"output": {"sentence": {
                "sentence_id": 9,
                "begin_time": 0,
                "end_time": 10_000,
                "text": "large timing array keeps this transcript",
                "sentence_end": true,
                "words": words
            }}}),
        );
        let Message::Text(raw) = &message else {
            panic!("provider event must be text");
        };
        assert!(raw.len() > 64 * 1024);
        assert!(raw.len() < MAX_SERVER_MESSAGE_BYTES);

        let Some(ServerEvent::ResultGenerated {
            text,
            timestamp_summary,
            ..
        }) = parse_server_event(message, TASK_ID).unwrap()
        else {
            panic!("expected result-generated event");
        };
        assert_eq!(text, "large timing array keeps this transcript");
        assert_eq!(timestamp_summary.accepted_timed_unit_count, 512);
        assert_eq!(
            timestamp_summary.truncated_timed_unit_count,
            u64::try_from(UNIT_COUNT - MAX_TIMED_UNITS_PER_RESULT).unwrap()
        );
        assert_eq!(
            timestamp_summary.result_with_rejected_timestamp_metadata_count,
            0
        );
    }

    #[test]
    fn complete_messages_beyond_transport_cap_are_protocol_errors_without_raw_values() {
        const SENTINEL: &str = "oversize-private-raw-value-sentinel";
        let message = provider_event(
            "result-generated",
            json!({"output": {"sentence": {
                "sentence_id": 1,
                "text": format!("{}{}", SENTINEL, "x".repeat(MAX_SERVER_MESSAGE_BYTES)),
                "sentence_end": true
            }}}),
        );
        let error = parse_server_event(message, TASK_ID).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Qwen-Audio-3 server event exceeds the transport size limit"
        );
        assert!(!error.to_string().contains(SENTINEL));
    }

    #[test]
    fn rejects_invalid_timestamp_scalar_types_without_changing_text() {
        for invalid_sentence_id in [json!(0), json!(-1), json!(1.5), json!("1")] {
            let (text, sentence_final, summary) = parse_result_sentence(json!({
                "sentence_id": invalid_sentence_id,
                "begin_time": 10,
                "end_time": null,
                "text": "unchanged partial",
                "sentence_end": false
            }));
            assert_eq!(text, "unchanged partial");
            assert!(!sentence_final);
            assert_eq!(summary.result_with_rejected_timestamp_metadata_count, 1);
        }

        for invalid_begin in [json!(-1), json!(10.25), json!("10"), json!(true)] {
            let (text, _, summary) = parse_result_sentence(json!({
                "sentence_id": 1,
                "begin_time": invalid_begin,
                "end_time": null,
                "text": "unchanged partial",
                "sentence_end": false
            }));
            assert_eq!(text, "unchanged partial");
            assert_eq!(summary.result_with_rejected_timestamp_metadata_count, 1);
        }

        let overflow: serde_json::Value =
            serde_json::from_str("18446744073709551616").expect("valid overflowing JSON number");
        assert!(overflow.as_u64().is_none());
        let (text, _, overflow_summary) = parse_result_sentence(json!({
            "sentence_id": 1,
            "begin_time": 10,
            "end_time": overflow,
            "text": "unchanged final",
            "sentence_end": true
        }));
        assert_eq!(text, "unchanged final");
        assert_eq!(
            overflow_summary.result_with_rejected_timestamp_metadata_count,
            1
        );

        let (_, _, wrong_end_summary) = parse_result_sentence(json!({
            "sentence_id": 1,
            "begin_time": 10,
            "end_time": {"wrong": "type"},
            "text": "unchanged final",
            "sentence_end": true
        }));
        assert_eq!(
            wrong_end_summary.result_with_rejected_timestamp_metadata_count,
            1
        );
    }

    #[test]
    fn validates_sentence_and_event_local_unit_ranges_only() {
        let (_, _, reversed_sentence) = parse_result_sentence(json!({
            "sentence_id": 3,
            "begin_time": 500,
            "end_time": 100,
            "text": "sentence",
            "sentence_end": true
        }));
        assert_eq!(
            reversed_sentence.result_with_rejected_timestamp_metadata_count,
            1
        );
        assert_eq!(reversed_sentence.latest_valid_audio_end_ms, None);

        let (_, _, summary) = parse_result_sentence(json!({
            "sentence_id": 3,
            "begin_time": 100,
            "end_time": 500,
            "text": "sentence",
            "sentence_end": true,
            "words": [
                {"begin_time": 100, "end_time": 150},
                {"begin_time": 140, "end_time": 160},
                {"begin_time": 90, "end_time": 99},
                {"begin_time": 200, "end_time": 190},
                {"begin_time": 490, "end_time": 510},
                {"begin_time": 160, "end_time": 200}
            ]
        }));
        assert_eq!(summary.accepted_timed_unit_count, 2);
        assert_eq!(summary.result_with_rejected_timestamp_metadata_count, 1);
        assert_eq!(summary.latest_valid_audio_end_ms, Some(500));

        let (_, _, wrong_words_type) = parse_result_sentence(json!({
            "sentence_id": 3,
            "begin_time": 100,
            "end_time": null,
            "text": "sentence",
            "sentence_end": false,
            "words": "not-an-array"
        }));
        assert_eq!(
            wrong_words_type.result_with_rejected_timestamp_metadata_count,
            1
        );
    }

    #[test]
    fn timed_units_are_bounded_and_excess_entries_are_only_counted_as_truncated() {
        let mut words = (0..MAX_TIMED_UNITS_PER_RESULT)
            .map(|index| {
                let begin = u64::try_from(index).unwrap().saturating_mul(2);
                json!({"begin_time": begin, "end_time": begin.saturating_add(1)})
            })
            .collect::<Vec<_>>();
        words.push(json!({
            "begin_time": "unprocessed-private-sentinel",
            "end_time": "unprocessed-private-sentinel"
        }));
        let (_, _, summary) = parse_result_sentence(json!({
            "sentence_id": 4,
            "begin_time": 0,
            "end_time": 2_000,
            "text": "bounded transcript",
            "sentence_end": true,
            "words": words
        }));

        assert_eq!(summary.timestamp_bearing_result_count, 1);
        assert_eq!(summary.accepted_timed_unit_count, 512);
        assert_eq!(summary.result_with_rejected_timestamp_metadata_count, 0);
        assert_eq!(summary.truncated_timed_unit_count, 1);
        assert_eq!(summary.latest_valid_audio_end_ms, Some(2_000));
    }

    #[test]
    fn malformed_or_missing_final_timing_preserves_exact_transcript_result() {
        const TRANSCRIPT: &str = "verbatim private transcript sentinel";
        let (text, sentence_final, summary) = parse_result_sentence(json!({
            "sentence_id": 7,
            "begin_time": 20,
            "end_time": null,
            "text": TRANSCRIPT,
            "sentence_end": true,
            "words": [{"begin_time": 40.5, "end_time": 90}]
        }));
        assert_eq!(text, TRANSCRIPT);
        assert!(sentence_final);
        assert_eq!(summary.result_with_rejected_timestamp_metadata_count, 1);

        let (_, _, missing_end_summary) = parse_result_sentence(json!({
            "sentence_id": 7,
            "begin_time": 20,
            "text": TRANSCRIPT,
            "sentence_end": true
        }));
        assert_eq!(
            missing_end_summary.result_with_rejected_timestamp_metadata_count,
            1
        );
    }

    #[test]
    fn mixed_timed_and_untimed_sentence_revisions_preserve_final_text() {
        let mut assembler = MessageTranscriptAssembler::default();
        let (timed_partial, partial_final, _) = parse_result_sentence(json!({
            "sentence_id": 10,
            "begin_time": 0,
            "end_time": null,
            "text": "draft",
            "sentence_end": false,
            "words": [{"begin_time": 0, "end_time": 100}]
        }));
        assert!(!partial_final);
        assert!(matches!(
            assembler.apply_result(Some(10), timed_partial, partial_final).unwrap(),
            Some(AsrEvent::Partial { committed, unstable })
                if committed.is_empty() && unstable == "draft"
        ));
        let (untimed_final, sentence_final, summary) = parse_result_sentence(json!({
            "sentence_id": 10,
            "text": "revised final",
            "sentence_end": true
        }));
        assert!(sentence_final);
        assert_eq!(summary.timestamp_bearing_result_count, 1);
        assert_eq!(summary.result_with_rejected_timestamp_metadata_count, 1);
        assert!(matches!(
            assembler.apply_result(Some(10), untimed_final, sentence_final).unwrap(),
            Some(AsrEvent::SegmentFinal { text }) if text == "revised final"
        ));
        assert_eq!(assembler.finish(), "revised final");
    }

    #[test]
    fn message_assembler_keeps_unfinished_drafts_out_of_final() {
        let mut assembler = MessageTranscriptAssembler::default();
        assert!(matches!(
            assembler.apply_result(Some(1), "hello".into(), false).unwrap(),
            Some(AsrEvent::Partial { committed, unstable })
                if committed.is_empty() && unstable == "hello"
        ));
        assert!(matches!(
            assembler.apply_result(Some(1), "hello world".into(), true).unwrap(),
            Some(AsrEvent::SegmentFinal { text }) if text == "hello world"
        ));
        assert!(matches!(
            assembler.apply_result(Some(2), "again".into(), false).unwrap(),
            Some(AsrEvent::Partial { committed, unstable })
                if committed == "hello world" && unstable == " again"
        ));
        assert_eq!(assembler.finish(), "hello world");
    }

    #[test]
    fn message_assembly_bounds_utf8_storage_and_reclaims_replaced_drafts() {
        let mut assembler = MessageTranscriptAssembler::default();
        assembler
            .apply_result(Some(1), "你".repeat(MAX_TRANSCRIPT_BYTES), false)
            .unwrap();
        assert!(assembler.retained_bytes <= MAX_TRANSCRIPT_BYTES);
        assert!(assembler.finish().is_empty());
        assembler.apply_result(Some(1), "你".into(), true).unwrap();
        assert_eq!(assembler.retained_bytes, 3);
        let update = assembler
            .apply_result(Some(2), "好".repeat(MAX_TRANSCRIPT_BYTES), true)
            .unwrap();
        let Some(AsrEvent::SegmentFinal { text }) = update else {
            panic!("expected final sentences");
        };
        assert!(text.len() <= MAX_TRANSCRIPT_BYTES);
        assert!(text.starts_with("你好"));
        assert_eq!(text, assembler.finish());
        assert!(assembler.retained_bytes <= MAX_TRANSCRIPT_BYTES);
    }

    #[test]
    fn message_sentence_records_are_bounded_even_for_empty_finals_and_sparse_ids() {
        let mut assembler = MessageTranscriptAssembler::default();
        assembler
            .apply_result(Some(u64::MAX), "x".repeat(MAX_TRANSCRIPT_BYTES - 1), true)
            .unwrap();
        assembler
            .apply_result(Some(1), String::new(), true)
            .unwrap();
        assert_eq!(assembler.retained_bytes, MAX_TRANSCRIPT_BYTES);
        assert_eq!(assembler.sentences.len(), 2);
        for id in 2..100 {
            assert!(
                assembler
                    .apply_result(Some(id), String::new(), true)
                    .unwrap()
                    .is_none()
            );
        }
        assert_eq!(assembler.sentences.len(), 2);
        let error = assembler
            .apply_result(None, "private-text".into(), true)
            .unwrap_err();
        assert!(!format!("{error:#}").contains("private-text"));
    }

    #[test]
    fn task_failure_message_is_discarded_and_only_category_is_emitted() {
        const SENTINEL: &str = "private-transcript-sentinel";
        let event = Message::Text(
            json!({
                "header": {
                    "event": "task-failed",
                    "task_id": TASK_ID,
                    "error_code": "ServiceUnavailable"
                },
                "payload": {"message": SENTINEL}
            })
            .to_string(),
        );
        let Some(ServerEvent::TaskFailed {
            kind,
            provider_error_code,
        }) = parse_server_event(event, TASK_ID).unwrap()
        else {
            panic!("expected task failure");
        };
        assert_eq!(kind, FailureKind::Service);
        assert_eq!(
            provider_error_code,
            ProviderErrorCode::try_new("ServiceUnavailable")
        );

        let (event_tx, event_rx) = mpsc::channel();
        let error = report_task_failure(&event_tx, kind, provider_error_code).unwrap_err();
        assert!(matches!(
            event_rx.recv().unwrap(),
            AsrEvent::TaskFailed {
                kind: FailureKind::Service,
                provider_error_code: Some(code),
            } if code.as_str() == "ServiceUnavailable"
        ));
        assert_eq!(
            error.to_string(),
            "Qwen-Audio-3 streaming ASR failed (service)"
        );
        assert!(!format!("{error:#}").contains(SENTINEL));
    }

    #[test]
    fn malformed_provider_error_codes_are_discarded_whole() {
        for code in [
            "private value",
            "path/value",
            "line\nbreak",
            "私密内容",
            &"A".repeat(65),
        ] {
            let event = Message::Text(
                json!({
                    "header": {
                        "event": "task-failed",
                        "task_id": TASK_ID,
                        "error_code": code
                    },
                    "payload": {}
                })
                .to_string(),
            );
            assert!(matches!(
                parse_server_event(event, TASK_ID).unwrap(),
                Some(ServerEvent::TaskFailed {
                    provider_error_code: None,
                    ..
                })
            ));
        }
    }

    #[test]
    fn rejects_malformed_or_mismatched_events() {
        let mismatched = Message::Text(
            json!({
                "header": {"event": "task-started", "task_id": "other-task"},
                "payload": {}
            })
            .to_string(),
        );
        assert!(parse_server_event(mismatched, TASK_ID).is_err());

        for output in [
            json!({"sentence": {"sentence_id": 1, "sentence_end": true}}),
            json!({"text": "not a Message sentence"}),
            json!({"sentence": null, "text": "not a Message sentence"}),
        ] {
            let malformed = provider_event("result-generated", json!({"output": output}));
            assert!(parse_server_event(malformed, TASK_ID).is_err());
        }
    }

    #[test]
    fn typed_result_parse_errors_do_not_expose_raw_values() {
        const SENTINEL: &str = "private-invalid-result-value-sentinel";
        let event = provider_event(
            "result-generated",
            json!({"output": {"sentence": {
                "text": {"private": SENTINEL},
                "sentence_end": false
            }}}),
        );
        let error = parse_server_event(event, TASK_ID).unwrap_err();
        assert_eq!(
            error.to_string(),
            "failed to parse Qwen-Audio-3 result-generated event"
        );
        assert!(!format!("{error:#}").contains(SENTINEL));
    }

    #[test]
    fn heartbeat_results_are_ignored() {
        let heartbeat = Message::Text(
            json!({
                "header": {"event": "result-generated", "task_id": TASK_ID},
                "payload": {"output": {"sentence": {
                    "text": "",
                    "heartbeat": true,
                    "sentence_end": false
                }}}
            })
            .to_string(),
        );
        assert_eq!(parse_server_event(heartbeat, TASK_ID).unwrap(), None);
    }

    #[test]
    fn generated_task_ids_use_uuid_shape() {
        let task_id = new_task_id();
        assert_eq!(task_id.len(), 36);
        assert_eq!(
            task_id
                .chars()
                .filter(|character| *character == '-')
                .count(),
            4
        );
        assert!(
            task_id
                .chars()
                .all(|character| character == '-' || character.is_ascii_hexdigit())
        );
    }

    #[test]
    fn pcm_frames_are_signed_16_bit_little_endian() {
        assert_eq!(
            pcm16_le_bytes(&[0, 1, -1, i16::MIN, i16::MAX]),
            vec![0x00, 0x00, 0x01, 0x00, 0xff, 0xff, 0x00, 0x80, 0xff, 0x7f]
        );
    }
}
