use super::*;
use crate::{config::Language, diagnostics::FailureKind};
use std::{
    sync::{Mutex, mpsc},
    thread,
};

struct Fixture {
    session: Session,
    events: mpsc::Sender<AsrEvent>,
    received: Arc<Mutex<Vec<Vec<i16>>>>,
    stopped: mpsc::Receiver<()>,
}

fn fixture(final_events: Vec<AsrEvent>, fail_worker: bool) -> Fixture {
    let config = settings::parse(
        r#"{"asr":{"alibaba_audio3":{"workspace_id":"test-workspace"}}}"#,
        "test-credential",
    )
    .unwrap();
    let (control_tx, control_rx) = mpsc::sync_channel(backend::ASR_CONTROL_QUEUE_CAPACITY);
    let (event_tx, event_rx) = mpsc::channel();
    let events = event_tx.clone();
    let abort_flag = Arc::new(AtomicBool::new(false));
    let worker_abort = abort_flag.clone();
    let received = Arc::new(Mutex::new(Vec::new()));
    let captured = received.clone();
    let (stopped_tx, stopped) = mpsc::channel();
    let join = thread::spawn(move || {
        while !worker_abort.load(Ordering::Acquire) {
            match control_rx.recv_timeout(POLL_INTERVAL) {
                Ok(AsrControl::AppendPcm16 { samples, .. }) => {
                    captured.lock().unwrap().push(samples);
                }
                Ok(AsrControl::Finish) => {
                    for event in final_events {
                        let _ = event_tx.send(event);
                    }
                    break;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        let _ = stopped_tx.send(());
        if fail_worker {
            bail!("injected worker failure");
        }
        Ok(())
    });
    Fixture {
        session: Session::with_worker(
            config,
            false,
            AsrSessionHandle {
                control_tx,
                abort_flag,
                event_rx,
                join,
            },
        ),
        events,
        received,
        stopped,
    }
}

fn final_events(text: &str) -> Vec<AsrEvent> {
    vec![AsrEvent::Final { text: text.into() }, AsrEvent::Finished]
}

#[test]
fn preview_is_changed_only_and_reset_is_not_lost_before_replacement() {
    let mut f = fixture(vec![], false);
    assert_eq!(f.session.preview(), None);
    f.events
        .send(AsrEvent::Partial {
            committed: "漢字".into(),
            unstable: "轉換".into(),
        })
        .unwrap();
    assert_eq!(f.session.preview().as_deref(), Some("汉字转换"));
    assert_eq!(f.session.preview(), None);
    assert!(!f.session.preview_dirty);
    f.events
        .send(AsrEvent::Partial {
            committed: "漢字".into(),
            unstable: "轉換".into(),
        })
        .unwrap();
    f.session.drain_events();
    assert!(
        !f.session.preview_dirty,
        "identical events must not trigger conversion"
    );
    assert_eq!(f.session.preview(), None);
    f.events
        .send(AsrEvent::SegmentFinal {
            text: "預覽。".into(),
        })
        .unwrap();
    assert_eq!(f.session.preview().as_deref(), Some("预览。"));
    assert!(f.session.final_text.is_none());
    for event in final_events("舊結果") {
        f.events.send(event).unwrap();
    }
    f.events.send(AsrEvent::TranscriptReset).unwrap();
    f.events
        .send(AsrEvent::Partial {
            committed: "".into(),
            unstable: "新結果".into(),
        })
        .unwrap();
    assert_eq!(f.session.preview(), Some(String::new()));
    assert!(f.session.final_text.is_none());
    assert!(!f.session.saw_finished);
    assert_eq!(f.session.preview().as_deref(), Some("新结果"));
    assert_eq!(f.session.preview(), None);
}

#[test]
fn packetizes_small_reads_flushes_tail_and_forbids_reuse() {
    let mut f = fixture(final_events("漢字轉換"), false);
    let pcm: Vec<i16> = (0..6_001).map(|value| value as i16 - 3_000).collect();
    for chunk in pcm.chunks(17) {
        f.session.append(chunk).unwrap();
        assert!(f.session.pending_pcm.len() < PACKET_SAMPLES);
    }
    assert_eq!(f.session.captured_samples, pcm.len() as u64);
    assert_eq!(f.session.finish().unwrap(), "汉字转换");
    let packets = f.received.lock().unwrap();
    assert_eq!(
        packets.iter().map(Vec::len).collect::<Vec<_>>(),
        [2_048, 2_048, 1_905]
    );
    assert_eq!(packets.concat(), pcm);
    assert!(f.session.pending_pcm.is_empty());
    assert!(f.session.worker.is_none());
    assert!(f.session.append(&[0]).is_err());
    assert!(f.session.finish().is_err());
}

#[test]
fn no_audio_and_successful_empty_message_tasks_do_not_submit_text() {
    let mut f = fixture(final_events("must not use text without audio"), false);
    assert_eq!(f.session.finish().unwrap(), "");
    f.stopped.recv_timeout(Duration::from_secs(1)).unwrap();
    for events in [
        final_events(""),
        final_events(" \n\t "),
        vec![AsrEvent::Finished],
        vec![
            AsrEvent::Partial {
                committed: "partial".into(),
                unstable: " draft".into(),
            },
            AsrEvent::SegmentFinal {
                text: "preview only".into(),
            },
            AsrEvent::Finished,
        ],
    ] {
        let mut f = fixture(events, false);
        f.session.append(&[0; 10]).unwrap();
        assert_eq!(f.session.finish().unwrap(), "");
    }
}

#[test]
fn only_final_is_selected_even_when_later_previews_differ() {
    let mut f = fixture(
        vec![
            AsrEvent::Final {
                text: "authoritative".into(),
            },
            AsrEvent::SegmentFinal {
                text: "segment preview".into(),
            },
            AsrEvent::Partial {
                committed: "".into(),
                unstable: "partial preview".into(),
            },
            AsrEvent::Finished,
        ],
        false,
    );
    f.session.append(&[1]).unwrap();
    assert_eq!(f.session.finish().unwrap(), "authoritative");
}

#[test]
fn final_requires_finished_and_a_successful_worker() {
    for (events, fail_worker) in [
        (vec![], false),
        (
            vec![AsrEvent::Final {
                text: "missing completion".into(),
            }],
            false,
        ),
        (vec![AsrEvent::Finished], true),
        (final_events(""), true),
        (final_events("must not submit"), true),
    ] {
        let mut f = fixture(events, fail_worker);
        f.session.append(&[1, -1]).unwrap();
        assert!(f.session.finish().is_err());
        assert!(f.session.abort_flag().load(Ordering::Acquire));
        assert!(f.session.worker.is_none());
    }
}

#[test]
fn stream_errors_cannot_be_hidden_by_final_finished_or_reset() {
    for failure in [
        AsrEvent::Error {
            kind: FailureKind::Connection,
        },
        AsrEvent::TaskFailed {
            kind: FailureKind::Service,
            provider_error_code: None,
        },
    ] {
        for reset in [false, true] {
            let mut events = final_events("old final");
            events.push(failure.clone());
            if reset {
                events.push(AsrEvent::TranscriptReset);
                events.extend(final_events("replacement must not hide an error"));
            }
            let mut f = fixture(events, false);
            f.session.append(&[1]).unwrap();
            assert!(f.session.finish().is_err());
        }
    }
}

#[test]
fn reconnect_discards_old_final_and_requires_new_completion() {
    for (replacement, expected) in [
        (final_events("新結果"), Some("新结果")),
        (vec![AsrEvent::Finished], Some("")),
        (
            vec![
                AsrEvent::SegmentFinal {
                    text: "preview".into(),
                },
                AsrEvent::Partial {
                    committed: "".into(),
                    unstable: "draft".into(),
                },
                AsrEvent::Finished,
            ],
            Some(""),
        ),
        (
            vec![AsrEvent::Final {
                text: "no new completion".into(),
            }],
            None,
        ),
    ] {
        let mut events = final_events("舊結果");
        events.push(AsrEvent::TranscriptReset);
        events.push(AsrEvent::RealtimeRestarting);
        events.push(AsrEvent::RealtimeRestarted);
        events.extend(replacement);
        let mut f = fixture(events, false);
        f.session.append(&[1]).unwrap();
        let result = f.session.finish();
        match expected {
            Some(text) => assert_eq!(result.unwrap(), text),
            None => assert!(result.is_err()),
        }
    }
}

#[test]
fn final_script_conversion_and_chat_punctuation_are_local() {
    for (language, input, normal, chat) in [
        (
            Language::SimplifiedChinese,
            "  好，我們稍後聊。  ",
            "好，我们稍后聊。",
            "好，我们稍后聊",
        ),
        (
            Language::TraditionalChinese,
            "汉字转换。",
            "漢字轉換。",
            "漢字轉換",
        ),
        (Language::English, "See you.", "See you.", "See you"),
        (Language::English, "Really?", "Really?", "Really?"),
        (Language::English, "Wait...", "Wait...", "Wait..."),
        (
            Language::SimplifiedChinese,
            "真的嗎？",
            "真的吗？",
            "真的吗？",
        ),
        (Language::SimplifiedChinese, "好！", "好！", "好！"),
    ] {
        for chat_mode in [false, true] {
            let mut f = fixture(final_events(input), false);
            f.session.config.asr.language = language;
            f.session.chat = chat_mode;
            f.session.append(&[1]).unwrap();
            assert_eq!(
                f.session.finish().unwrap(),
                if chat_mode { chat } else { normal }
            );
        }
    }
}

#[test]
fn abort_and_drop_release_worker_without_waiting_for_session_mutex() {
    let f = fixture(vec![], false);
    let flag = f.session.abort_flag();
    f.session.abort();
    assert!(flag.load(Ordering::Acquire));
    f.stopped.recv_timeout(Duration::from_secs(1)).unwrap();
    let f = fixture(vec![], false);
    let flag = f.session.abort_flag();
    drop(f.session);
    f.stopped.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(flag.load(Ordering::Acquire));
}

#[test]
fn cancellation_clears_preview_and_rejects_queued_reconnect_results() {
    let mut f = fixture(vec![], false);
    f.session.append(&[1]).unwrap();
    f.events
        .send(AsrEvent::SegmentFinal {
            text: "old preview".into(),
        })
        .unwrap();
    assert_eq!(f.session.preview().as_deref(), Some("old preview"));
    f.events.send(AsrEvent::TranscriptReset).unwrap();
    for event in final_events("new result") {
        f.events.send(event).unwrap();
    }
    f.session.abort_flag().store(true, Ordering::Release);
    assert_eq!(f.session.preview(), Some(String::new()));
    assert_eq!(f.session.preview(), None);
    assert!(f.session.append(&[1]).is_err());
    assert!(f.session.finish().is_err());
    f.stopped.recv_timeout(Duration::from_secs(1)).unwrap();
}

#[test]
fn finished_still_waits_for_worker_and_external_cancellation_suppresses_output() {
    let (control_tx, control_rx) = mpsc::sync_channel(4);
    let (event_tx, event_rx) = mpsc::channel();
    let abort_flag = Arc::new(AtomicBool::new(false));
    let worker_abort = abort_flag.clone();
    let (waiting_tx, waiting_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (stopped_tx, stopped_rx) = mpsc::channel();
    let join = thread::spawn(move || {
        while let AsrControl::AppendPcm16 { .. } =
            control_rx.recv_timeout(Duration::from_secs(1)).unwrap()
        {}
        for event in final_events("must not submit") {
            event_tx.send(event).unwrap();
        }
        waiting_tx.send(()).unwrap();
        release_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        stopped_tx.send(()).unwrap();
        Ok(())
    });
    let mut session = Session::with_worker(
        Config::default(),
        false,
        AsrSessionHandle {
            control_tx,
            abort_flag,
            event_rx,
            join,
        },
    );
    session.append(&[1]).unwrap();
    let flag = session.abort_flag();
    let (done_tx, done_rx) = mpsc::channel();
    let finisher = thread::spawn(move || {
        done_tx.send(session.finish()).unwrap();
    });
    waiting_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(matches!(
        done_rx.recv_timeout(Duration::from_millis(50)),
        Err(RecvTimeoutError::Timeout)
    ));
    flag.store(true, Ordering::Release);
    assert!(
        done_rx
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .is_err()
    );
    assert!(worker_abort.load(Ordering::Acquire));
    release_tx.send(()).unwrap();
    stopped_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    finisher.join().unwrap();
}

#[test]
fn duration_limit_uses_sample_count_and_rejects_the_whole_excess_append() {
    let mut f = fixture(final_events("complete"), false);
    f.session.config.audio.max_duration_secs = 1;
    f.session.append(&[1, 2]).unwrap();
    assert!(f.session.append(&vec![0; SAMPLE_RATE as usize]).is_err());
    assert_eq!(f.session.captured_samples, 2);
    assert_eq!(f.session.pending_pcm, [1, 2]);
    let mut accepted = vec![1, 2];
    accepted.resize(SAMPLE_RATE as usize, 7);
    f.session.append(&accepted[2..]).unwrap();
    assert_eq!(f.session.captured_samples, u64::from(SAMPLE_RATE));
    let tail = f.session.pending_pcm.clone();
    assert!(f.session.append(&[9]).is_err());
    assert_eq!(f.session.pending_pcm, tail);
    assert_eq!(f.session.captured_samples, u64::from(SAMPLE_RATE));
    assert_eq!(f.session.finish().unwrap(), "complete");
    assert_eq!(f.received.lock().unwrap().concat(), accepted);
}

#[test]
fn overload_during_append_or_tail_flush_rejects_even_a_completed_final() {
    for flush_at_finish in [false, true] {
        let mut f = fixture(vec![], false);
        for event in final_events("incomplete audio") {
            f.events.send(event).unwrap();
        }
        // No receiver is waiting, so this queue always reports backpressure.
        let (tx, _rx) = mpsc::sync_channel(0);
        let _original = std::mem::replace(&mut f.session.worker.as_mut().unwrap().control_tx, tx);
        let worker_abort = f.session.worker.as_ref().unwrap().abort_flag.clone();
        if flush_at_finish {
            f.session.append(&[7; 20]).unwrap();
        } else {
            assert!(f.session.append(&vec![7; PACKET_SAMPLES + 20]).is_err());
            assert!(f.session.append(&[7]).is_err());
        }
        assert!(f.session.finish().is_err());
        assert!(f.session.overloaded);
        assert!(worker_abort.load(Ordering::Acquire));
        assert!(f.session.pending_pcm.is_empty());
        f.stopped.recv_timeout(Duration::from_secs(1)).unwrap();
    }
}

#[test]
fn disconnected_audio_queue_cannot_return_an_incomplete_final() {
    let mut f = fixture(vec![], false);
    for event in final_events("incomplete audio") {
        f.events.send(event).unwrap();
    }
    let (tx, rx) = mpsc::sync_channel(1);
    drop(rx);
    let _original = std::mem::replace(&mut f.session.worker.as_mut().unwrap().control_tx, tx);
    assert!(f.session.append(&vec![1; PACKET_SAMPLES]).is_err());
    assert!(f.session.stream_error.is_some());
    assert!(f.session.finish().is_err());
    f.stopped.recv_timeout(Duration::from_secs(1)).unwrap();
}

#[test]
fn deadline_rejects_final_and_finished_from_a_worker_that_has_not_exited() {
    let mut f = fixture(vec![], false);
    f.session.append(&[1, -2, 3]).unwrap();
    for event in final_events("must not submit") {
        f.events.send(event).unwrap();
    }
    let worker_abort = f.session.worker.as_ref().unwrap().abort_flag.clone();
    assert!(f.session.wait_for_stream_until(Instant::now()).is_err());
    assert!(f.session.saw_finished);
    assert!(worker_abort.load(Ordering::Acquire));
    f.stopped.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(f.session.finish().is_err());
    assert!(f.session.worker.is_none());
    assert!(
        f.events
            .send(AsrEvent::Final {
                text: "late result".into()
            })
            .is_err()
    );
}

fn loopback_message() -> (String, thread::JoinHandle<Vec<Vec<u8>>>) {
    use serde_json::{Value, json};
    use tungstenite::Message;

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("ws://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(3);
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => panic!("loopback accept failed: {error}"),
            }
            assert!(Instant::now() < deadline, "no loopback request received");
            thread::sleep(POLL_INTERVAL);
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut socket = tungstenite::accept(stream).unwrap();
        let run: Value = serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(run["header"]["action"], "run-task");
        assert_eq!(run["payload"]["model"], "qwen-audio-3.1-asr-flash-message");
        let params = &run["payload"]["parameters"];
        assert_eq!(params["format"], "pcm");
        assert_eq!(params["sample_rate"], SAMPLE_RATE);
        assert_eq!(params["intermediate_result_enabled"], true);
        assert_eq!(params["disfluency_removal_enabled"], true);
        assert_eq!(params["vocabulary"]["Voice Input"], 5);
        assert_eq!(run["payload"]["input"], json!({}));
        let task_id = run["header"]["task_id"].as_str().unwrap();
        socket
            .send(Message::Text(
                json!({"header":{"event":"task-started","task_id":task_id}}).to_string(),
            ))
            .unwrap();
        let mut packets = Vec::new();
        loop {
            match socket.read().unwrap() {
                Message::Binary(bytes) => packets.push(bytes),
                Message::Text(text) => {
                    let finish: Value = serde_json::from_str(&text).unwrap();
                    assert_eq!(finish["header"]["action"], "finish-task");
                    assert_eq!(finish["header"]["task_id"], task_id);
                    break;
                }
                message => panic!("unexpected client message: {message:?}"),
            }
        }
        // Message sentences may arrive out of order and revise a partial. The
        // unfinished tail must remain a preview rather than enter the final.
        for (id, text, sentence_end) in [
            (2, "稍後聊。", true),
            (1, "舊稿", false),
            (1, "漢字轉換。", true),
            (3, "未完成的草稿", false),
        ] {
            let event = json!({
                "header": {"event": "result-generated", "task_id": task_id},
                "payload": {
                    "output": {
                        "sentence": {
                            "sentence_id": id,
                            "text": text,
                            "sentence_end": sentence_end
                        }
                    }
                }
            });
            socket.send(Message::Text(event.to_string())).unwrap();
        }
        socket
            .send(Message::Text(
                json!({"header":{"event":"task-finished","task_id":task_id}}).to_string(),
            ))
            .unwrap();
        assert!(matches!(socket.read().unwrap(), Message::Close(_)));
        let _ = socket.flush();
        packets
    });
    (endpoint, server)
}

#[test]
fn message_websocket_transcribes_synthetic_pcm_without_agent_context() {
    let (endpoint, server) = loopback_message();
    let mut config = settings::parse(
        r#"{"asr":{"alibaba_audio3":{
            "workspace_id":"test-workspace",
            "model":"qwen-audio-3.0-asr-flash-streaming",
            "vocabulary":[{"term":"Voice Input","weight":5}]
        }}}"#,
        "test-credential",
    )
    .unwrap();
    // The allowlisted Android entry point still forbids custom endpoints. Only
    // this internal test redirects the shared backend to a loopback server.
    config.asr.alibaba_audio3.endpoint_mode = crate::config::Audio3EndpointMode::Custom;
    config.asr.alibaba_audio3.endpoint = endpoint;
    config.asr.connect_timeout_ms = 1_000;
    config.asr.finalize_timeout_ms = 1_000;
    let worker = backend::qwen_audio3::QwenAudio3Backend::new()
        .spawn_session(
            &config,
            AsrSessionOptions {
                audio: AudioSpec {
                    sample_rate_hz: SAMPLE_RATE,
                },
            },
        )
        .unwrap();
    let mut session = Session::with_worker(config, true, worker);
    let pcm: Vec<i16> = (0..6_001)
        .map(|index| ((index % 80) as i16 - 40) * 200)
        .collect();
    for chunk in pcm.chunks(17) {
        session.append(chunk).unwrap();
    }
    let result = session.finish();
    let packets = server.join().unwrap();
    assert_eq!(result.unwrap(), "汉字转换。稍后聊");
    assert_eq!(
        packets.iter().map(Vec::len).collect::<Vec<_>>(),
        [4_096, 4_096, 3_810]
    );
    let expected: Vec<u8> = pcm.iter().flat_map(|sample| sample.to_le_bytes()).collect();
    assert_eq!(packets.concat(), expected);
}

#[test]
fn invalid_start_fails_before_spawning_any_worker() {
    assert!(Session::start("{}", "", false).is_err());
    assert!(Session::start(r#"{"asr":{"provider":"local-cli"}}"#, "test", false).is_err());
    assert!(
        Session::start(
            r#"{"asr":{"alibaba_audio3":{"endpoint_mode":"custom"}}}"#,
            "test",
            false
        )
        .is_err()
    );
}
