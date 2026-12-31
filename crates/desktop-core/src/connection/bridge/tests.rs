use super::*;
#[cfg(unix)]
use std::{fs::File, os::fd::FromRawFd, sync::mpsc, thread};
use std::{
    io::Cursor,
    sync::{Arc, Mutex},
};

#[cfg(unix)]
use crate::connection::DeliveryWindow;

struct RecordingWriter(Arc<Mutex<Vec<u8>>>);

impl Write for RecordingWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct PipelinedReader {
    writes: Arc<Mutex<Vec<u8>>>,
    responses: Cursor<Vec<u8>>,
    checked: bool,
}

impl Read for PipelinedReader {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        if !self.checked {
            let written = self.writes.lock().unwrap().clone();
            let mut requests = Cursor::new(written);
            let hello = read_frame_sync(&mut requests).unwrap().unwrap();
            let subscribe = read_frame_sync(&mut requests).unwrap().unwrap();
            assert_eq!(hello.request_id, 1);
            assert!(matches!(hello.payload, Some(Payload::ClientHello(_))));
            assert_eq!(subscribe.request_id, 2);
            assert!(matches!(subscribe.payload, Some(Payload::Request(_))));
            assert_eq!(requests.position(), requests.get_ref().len() as u64);
            self.checked = true;
        }
        self.responses.read(bytes)
    }
}

fn event(sequence: u64) -> v1::Envelope {
    envelope(0, sequence, Payload::Event(v1::HostEvent::default()))
}

#[test]
fn only_a_truly_empty_snapshot_is_an_empty_server_transition() {
    let client = Arc::new(TerminalClient::new());
    let channel = TerminalEventChannel::new(
        Uuid::new_v4(),
        crate::platform::test_sink(|_| Ok(())),
        Arc::clone(&client.delivery_window),
    );
    let failure = |snapshot: v1::Snapshot| {
        process_event(
            envelope(
                0,
                1,
                Payload::Event(v1::HostEvent {
                    kind: v1::EventKind::TopologySnapshot.into(),
                    snapshot: Some(snapshot),
                    ..Default::default()
                }),
            ),
            0,
            &mut "server-a".to_owned(),
            &channel,
            &client,
        )
        .unwrap_err()
    };
    assert_eq!(
        failure(v1::Snapshot {
            server_identity: "tmux:none".into(),
            ..Default::default()
        }),
        super::super::EMPTY_TMUX_SERVER_RECONNECT
    );
    for snapshot in [
        v1::Snapshot {
            server_identity: "server-b".into(),
            ..Default::default()
        },
        v1::Snapshot {
            server_identity: "tmux:none".into(),
            sessions: vec![v1::Session::default()],
            ..Default::default()
        },
        v1::Snapshot {
            server_identity: "tmux:none".into(),
            windows: vec![v1::Window::default()],
            ..Default::default()
        },
        v1::Snapshot {
            server_identity: "tmux:none".into(),
            panes: vec![v1::Pane::default()],
            ..Default::default()
        },
    ] {
        assert_eq!(
            failure(snapshot),
            "tmux server identity changed; authoritative reconnect required"
        );
    }
}

#[test]
fn initial_snapshot_barrier_supersedes_events_already_in_its_sequence() {
    assert!(!event_follows_snapshot_barrier(&event(40), 41));
    assert!(!event_follows_snapshot_barrier(&event(41), 41));
    assert!(event_follows_snapshot_barrier(&event(42), 41));

    let response = envelope(9, 0, Payload::Response(v1::Response::default()));
    assert!(!event_follows_snapshot_barrier(&response, 41));
}

/// The desktop asks for a deflated stream and reads the snapshot that way
/// when the host chose it; a host older than the field ignores the ask and
/// writes plainly, and is read plainly.
#[test]
fn the_snapshot_is_read_the_way_the_host_chose_to_write_it() {
    let hello = |compression: v1::StreamCompression| {
        envelope(
            1,
            0,
            Payload::ServerHello(v1::ServerHello {
                connection_epoch: 9,
                server_identity: "server-a".into(),
                stream_compression: compression.into(),
                ..Default::default()
            }),
        )
    };
    let response = envelope(
        2,
        0,
        Payload::Response(v1::Response {
            ok: true,
            accepted_sequence: 4,
            snapshot: Some(v1::Snapshot {
                server_identity: "server-a".into(),
                generation: 3,
                ..Default::default()
            }),
            ..Default::default()
        }),
    );
    let frame = |envelope: &v1::Envelope| tmux_agent_protocol::encode_frame(envelope).unwrap();

    let mut deflated = frame(&hello(v1::StreamCompression::Deflate));
    let mut deflater = tmux_agent_protocol::FrameDeflater::new();
    deflated.extend_from_slice(deflater.frame(&frame(&response)).unwrap());
    deflated.extend_from_slice(deflater.flush().unwrap());
    let mut plain = frame(&hello(v1::StreamCompression::None));
    plain.extend(frame(&response));

    for wire in [deflated, plain] {
        let mut asked = Vec::new();
        let (_, initial) = handshake_and_snapshot(
            &mut asked,
            &mut HostStream::new(Cursor::new(wire)),
            9,
            v1::StreamCompression::Deflate,
        )
        .unwrap();
        assert_eq!(initial.accepted_sequence, 4);
        let client_hello = tmux_agent_protocol::read_frame_sync(&mut asked.as_slice())
            .unwrap()
            .unwrap();
        let Some(Payload::ClientHello(client_hello)) = client_hello.payload else {
            panic!("the first frame written is not a ClientHello");
        };
        assert_eq!(
            client_hello.accept_stream_compression(),
            v1::StreamCompression::Deflate
        );
    }
}

#[test]
fn client_hello_and_subscribe_are_written_before_the_first_read() {
    let hello = envelope(
        1,
        0,
        Payload::ServerHello(v1::ServerHello {
            connection_epoch: 9,
            server_identity: "server-a".into(),
            ..Default::default()
        }),
    );
    let response = envelope(
        2,
        0,
        Payload::Response(v1::Response {
            ok: true,
            accepted_sequence: 4,
            snapshot: Some(v1::Snapshot {
                server_identity: "server-a".into(),
                generation: 3,
                ..Default::default()
            }),
            ..Default::default()
        }),
    );
    let mut responses = tmux_agent_protocol::encode_frame(&hello).unwrap();
    responses.extend(tmux_agent_protocol::encode_frame(&response).unwrap());
    let writes = Arc::new(Mutex::new(Vec::new()));
    let mut writer = RecordingWriter(Arc::clone(&writes));
    let mut reader = PipelinedReader {
        writes,
        responses: Cursor::new(responses),
        checked: false,
    };

    let (_, initial) = handshake_and_snapshot(
        &mut writer,
        &mut HostStream::new(BufReader::new(&mut reader)),
        9,
        v1::StreamCompression::None,
    )
    .unwrap();

    assert!(reader.checked);
    assert_eq!(initial.accepted_sequence, 4);
}

#[test]
fn short_post_handshake_failures_continue_the_same_backoff_run() {
    assert_eq!(next_reconnect_attempt(0, None), 1);
    assert_eq!(
        next_reconnect_attempt(1, Some(Duration::from_millis(50))),
        2
    );
    assert_eq!(
        next_reconnect_attempt(2, Some(STABLE_CONNECTION_RESET - Duration::from_millis(1))),
        3
    );
}

#[test]
fn stable_connection_resets_the_backoff_run() {
    assert_eq!(next_reconnect_attempt(9, Some(STABLE_CONNECTION_RESET)), 1);
}

/// Only the first retry of a run skips the wait: a host that fails again at
/// once, or soon after it connected, waits before the next.
#[test]
fn only_the_first_retry_of_a_run_is_immediate() {
    let first = next_reconnect_attempt(0, None);
    assert_eq!(reconnect_delay_millis("client-a", first), 0);
    let after_a_long_link = next_reconnect_attempt(4, Some(STABLE_CONNECTION_RESET));
    assert_eq!(reconnect_delay_millis("client-a", after_a_long_link), 0);
    for connected_for in [None, Some(Duration::from_millis(50))] {
        let second = next_reconnect_attempt(first, connected_for);
        assert!(reconnect_delay_millis("client-a", second) >= 800);
    }
}

#[cfg(unix)]
const TEST_EPOCH: u64 = 7;

#[cfg(unix)]
fn os_pipe() -> (File, File) {
    let mut fds = [0; 2];
    // SAFETY: pipe initializes both descriptors on success.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    // SAFETY: each descriptor is newly owned by this test.
    unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) }
}

/// Drives the real read loop over two OS pipes.
///
/// `host` is the host's stdout as `read_protocol_stream` sees it, and
/// `host_requests` is everything the loop writes back through the client's own
/// control writer, so a resync request can be read and answered with the request
/// ID the loop actually chose.
#[cfg(unix)]
struct StreamHarness {
    host: Option<File>,
    host_requests: File,
    frames: mpsc::Receiver<Vec<u8>>,
    client: Arc<TerminalClient>,
    run: Option<thread::JoinHandle<Result<(), String>>>,
}

#[cfg(unix)]
impl StreamHarness {
    fn start(from_sequence: u64) -> Self {
        let (request_read, request_write) = os_pipe();
        let client = Arc::new(TerminalClient::new());
        client
            .terminal_epoch
            .store(TEST_EPOCH, std::sync::atomic::Ordering::Release);
        *client.delivery_window.lock().unwrap() = Some(DeliveryWindow::new(TEST_EPOCH));
        *client.writer.lock().unwrap() =
            Some(ControlWriterHandle::start_with(request_write, "resync-test").unwrap());
        Self::run(client, request_read, move |host, channel, client| {
            read_protocol_stream(
                host,
                from_sequence,
                &mut "server-a".to_owned(),
                &channel,
                &client,
                &mut None,
            )
        })
    }

    /// A whole connection, handshake included, over the pipes a spawned
    /// bridge would hand it. The renderer has named session `$1` showing
    /// `%1`, so the connection attaches them; the attach is left unanswered.
    fn connect() -> (Self, mpsc::Receiver<Option<Instant>>) {
        let (request_read, request_write) = os_pipe();
        let client = Arc::new(TerminalClient::new());
        *client.terminal_selection.lock().unwrap() = Some(super::super::TerminalSelection {
            session_id: "$1".into(),
            pane_ids: vec!["%1".into()],
        });
        let (clock_tx, clock_rx) = mpsc::channel();
        let mut harness = Self::run(client, request_read, move |host, channel, client| {
            let mut connected_at = None;
            let result = serve_bridge(
                request_write,
                host,
                v1::StreamCompression::None,
                None,
                &channel,
                &client,
                &mut connected_at,
            );
            let _ = clock_tx.send(connected_at);
            result
        });
        let Some(Payload::ClientHello(hello)) = harness.next_control().payload else {
            panic!("the connection did not open with ClientHello");
        };
        assert_eq!(harness.next_request().request_id, 2);
        harness.send(&envelope(
            1,
            0,
            Payload::ServerHello(v1::ServerHello {
                connection_epoch: hello.connection_epoch,
                server_identity: "server-a".into(),
                terminal_output_window_bytes: 1024 * 1024,
                terminal_output_window_records: 64,
                ..Default::default()
            }),
        ));
        harness.send(&envelope(
            2,
            0,
            Payload::Response(v1::Response {
                ok: true,
                snapshot: Some(v1::Snapshot {
                    server_identity: "server-a".into(),
                    sessions: vec![v1::Session {
                        id: "$1".into(),
                        ..Default::default()
                    }],
                    panes: vec![v1::Pane {
                        id: "%1".into(),
                        session_id: "$1".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
                ..Default::default()
            }),
        ));
        let attach = harness.next_request();
        let Some(Payload::Request(request)) = &attach.payload else {
            unreachable!("next_request returns requests")
        };
        assert_eq!(attach.request_id, ATTACH_REQUEST_ID);
        assert_eq!(
            (
                v1::Operation::try_from(request.operation).unwrap(),
                request.session_id.as_str(),
                request.pane_ids.as_slice(),
            ),
            (v1::Operation::AttachTerminal, "$1", &["%1".to_owned()][..])
        );
        assert_eq!(harness.frame(), (10, "terminal".into(), 0));
        assert_eq!(harness.frame(), (7, "snapshot".into(), 0));
        (harness, clock_rx)
    }

    fn run(
        client: Arc<TerminalClient>,
        host_requests: File,
        run: impl FnOnce(File, TerminalEventChannel, Arc<TerminalClient>) -> Result<(), String>
        + Send
        + 'static,
    ) -> Self {
        let (host_read, host_write) = os_pipe();
        let (sender, frames) = mpsc::channel();
        let channel = crate::platform::test_sink(move |body| {
            if let crate::platform::EventBody::Raw(frame) = body {
                let _ = sender.send(frame);
            }
            Ok(())
        });
        let channel =
            TerminalEventChannel::new(Uuid::new_v4(), channel, Arc::clone(&client.delivery_window));
        let run_client = Arc::clone(&client);
        let run = thread::spawn(move || run(host_read, channel, run_client));
        Self {
            host: Some(host_write),
            host_requests,
            frames,
            client,
            run: Some(run),
        }
    }

    fn send(&mut self, frame: &v1::Envelope) {
        write_frame_sync(self.host.as_mut().unwrap(), frame).unwrap();
    }

    /// The next frame the loop published, as (kind, label, sequence).
    fn frame(&self) -> (u8, String, u64) {
        let (kind, label, sequence, _) = self.frame_with_payload();
        (kind, label, sequence)
    }

    /// The next frame plus its opaque payload, for state-detail assertions.
    fn frame_with_payload(&self) -> (u8, String, u64, Vec<u8>) {
        let frame = self
            .frames
            .recv_timeout(Duration::from_secs(5))
            .expect("the bridge published no frame");
        let label_len = usize::from(u16::from_be_bytes([frame[1], frame[2]]));
        let label = String::from_utf8(frame[3..3 + label_len].to_vec()).unwrap();
        let sequence = u64::from_be_bytes(frame[3 + label_len..11 + label_len].try_into().unwrap());
        (frame[0], label, sequence, frame[11 + label_len..].to_vec())
    }

    fn next_control(&mut self) -> v1::Envelope {
        read_frame_sync(&mut self.host_requests).unwrap().unwrap()
    }

    /// The next control frame that is a request, skipping delivery
    /// acknowledgements the loop emitted along the way and the terminal
    /// colors a new connection sends when another test has set them.
    fn next_request(&mut self) -> v1::Envelope {
        loop {
            let frame = self.next_control();
            if let Some(Payload::Request(request)) = &frame.payload
                && request.operation != i32::from(v1::Operation::SetTerminalColors)
            {
                return frame;
            }
        }
    }

    /// Ends the host stream and returns how the run finished.
    fn finish(mut self) -> Result<(), String> {
        self.host.take();
        self.run.take().unwrap().join().unwrap()
    }
}

#[cfg(unix)]
impl Drop for StreamHarness {
    fn drop(&mut self) {
        self.host.take();
        if let Some(run) = self.run.take() {
            let _ = run.join();
        }
    }
}

#[cfg(unix)]
fn ordered_event(sequence: u64, name: &str) -> v1::Envelope {
    envelope(
        0,
        sequence,
        Payload::Event(v1::HostEvent {
            kind: v1::EventKind::TopologyDirty.into(),
            detail: name.into(),
            ..Default::default()
        }),
    )
}

#[cfg(unix)]
fn charged_output(sequence: u64, bytes: &[u8]) -> v1::Envelope {
    envelope(
        0,
        sequence,
        Payload::Event(v1::HostEvent {
            kind: v1::EventKind::TerminalOutput.into(),
            terminal: Some(v1::TerminalBytes {
                pane_id: "%1".into(),
                data: bytes.to_vec(),
                generation: 1,
                ..Default::default()
            }),
            terminal_delivery_bytes: bytes.len() as u64,
            terminal_delivery_records: 1,
            ..Default::default()
        }),
    )
}

#[cfg(unix)]
fn resync_required(sequence: u64, detail: &str) -> v1::Envelope {
    envelope(
        0,
        sequence,
        Payload::Event(v1::HostEvent {
            kind: v1::EventKind::ResyncRequired.into(),
            detail: detail.into(),
            ..Default::default()
        }),
    )
}

#[cfg(unix)]
fn resync_response(request_id: u64, accepted_sequence: u64) -> v1::Envelope {
    envelope(
        request_id,
        0,
        Payload::Response(v1::Response {
            ok: true,
            accepted_sequence,
            snapshot: Some(v1::Snapshot {
                server_identity: "server-a".into(),
                generation: accepted_sequence,
                ..Default::default()
            }),
            ..Default::default()
        }),
    )
}

/// A resync used to end the run and cost a full transport reconnect. It now
/// resumes the same connection at the barrier the host handed back, and does so
/// as many times as the host makes it necessary.
#[cfg(unix)]
#[test]
fn a_resync_barrier_resumes_the_same_run_instead_of_reconnecting() {
    let mut harness = StreamHarness::start(0);

    harness.send(&ordered_event(1, "one"));
    assert_eq!(harness.frame(), (3, "one".into(), 1));

    for (gap_at, accepted, resumed_at) in [(3_u64, 10_u64, 11_u64), (13, 20, 21)] {
        // The event that trips the gap is refused before it is forwarded, so
        // nothing of it reaches the renderer.
        harness.send(&charged_output(gap_at, b"lost!"));
        let (kind, label, sequence, detail) = harness.frame_with_payload();
        assert_eq!((kind, label, sequence), (6, "resyncing".into(), 0));
        assert_eq!(
            String::from_utf8(detail).unwrap(),
            format!("sequence gap: expected {}, received {gap_at}", gap_at - 1)
        );

        let request = harness.next_request();
        let Some(Payload::Request(resync)) = &request.payload else {
            panic!("the bridge did not request a resync: {request:?}");
        };
        assert_eq!(
            v1::Operation::try_from(resync.operation).unwrap(),
            v1::Operation::Resync
        );
        assert_eq!(resync.scope, "full");
        assert!(
            !harness
                .client
                .ready
                .load(std::sync::atomic::Ordering::Acquire)
        );

        // Everything between the gap and the barrier is superseded by it.
        harness.send(&charged_output(gap_at + 1, b"superseded"));

        harness.send(&resync_response(request.request_id, accepted));
        assert_eq!(harness.frame(), (7, "snapshot".into(), accepted));
        assert_eq!(harness.frame(), (6, "connected".into(), 0));
        assert!(
            harness
                .client
                .ready
                .load(std::sync::atomic::Ordering::Acquire)
        );

        // The host numbers the next ordered event `accepted_sequence + 1`, so
        // the run must have adopted the barrier as its watermark rather than
        // kept counting from before the gap.
        harness.send(&ordered_event(resumed_at, "resumed"));
        assert_eq!(harness.frame(), (3, "resumed".into(), resumed_at));
    }

    assert_eq!(harness.finish(), Err("host bridge closed".into()));
}

/// A missed mode change is recovered with the topology, before the link is
/// writable again. The two frames share one host sequence.
#[cfg(unix)]
#[test]
fn resync_restores_the_host_agent_mode() {
    let mut harness = StreamHarness::start(0);
    harness.send(&resync_required(1, "overflow"));
    assert_eq!(harness.frame(), (6, "resyncing".into(), 0));
    let request = harness.next_request();
    let mut barrier = resync_response(request.request_id, 3);
    let Some(Payload::Response(response)) = &mut barrier.payload else {
        unreachable!()
    };
    response.snapshot.as_mut().unwrap().agents = Some(v1::AgentSnapshot {
        agent_mode: v1::ChatAgentMode::Chat.into(),
        ..Default::default()
    });
    harness.send(&barrier);
    assert_eq!(harness.frame(), (7, "snapshot".into(), 3));
    let (kind, label, sequence, payload) = harness.frame_with_payload();
    assert_eq!((kind, label, sequence), (14, "snapshot".into(), 0));
    let agents: serde_json::Value = serde_json::from_slice(&payload).unwrap();
    assert_eq!(agents["agentMode"], "chat");
    assert_eq!(harness.frame(), (6, "connected".into(), 0));
}

/// Chat and history events reach the renderer as ordered frames, in the
/// order the host sent them, with the event the host sent inside.
#[cfg(unix)]
#[test]
fn chat_and_history_events_are_forwarded_as_ordered_frames() {
    let mut harness = StreamHarness::start(0);
    let chat = v1::ChatEvent {
        pane_id: "%3".into(),
        revision: 7,
        change: Some(v1::chat_event::Change::Truncate(v1::ChatTruncate {
            after_item_id: "m1".into(),
        })),
    };
    let history = v1::HistoryEvent {
        generation: 2,
        ..Default::default()
    };
    harness.send(&envelope(
        0,
        1,
        Payload::Event(v1::HostEvent {
            kind: v1::EventKind::Chat.into(),
            scope: "%3".into(),
            chat: Some(chat.clone()),
            ..Default::default()
        }),
    ));
    harness.send(&envelope(
        0,
        2,
        Payload::Event(v1::HostEvent {
            kind: v1::EventKind::SessionHistory.into(),
            history: Some(history.clone()),
            ..Default::default()
        }),
    ));

    let (kind, label, sequence, payload) = harness.frame_with_payload();
    assert_eq!((kind, label.as_str(), sequence), (20, "%3", 1));
    assert_eq!(super::super::chat::decode_event(&payload), Ok(chat));
    let (kind, label, sequence, payload) = harness.frame_with_payload();
    assert_eq!((kind, label.as_str(), sequence), (21, "history", 2));
    assert_eq!(super::super::history::decode_event(&payload), Ok(history));

    // An event of either kind with nothing in it ends the run, like any
    // other event that omits its payload.
    harness.send(&envelope(
        0,
        3,
        Payload::Event(v1::HostEvent {
            kind: v1::EventKind::Chat.into(),
            ..Default::default()
        }),
    ));
    assert_eq!(harness.finish(), Err("chat event omitted payload".into()));
}

#[cfg(unix)]
#[test]
fn a_host_requested_resync_preserves_its_exact_reason_for_the_journal() {
    let mut harness = StreamHarness::start(0);
    harness.send(&resync_required(1, "terminal event queue overflowed"));

    let (kind, label, sequence, detail) = harness.frame_with_payload();
    assert_eq!((kind, label, sequence), (6, "resyncing".into(), 0));
    assert_eq!(
        String::from_utf8(detail).unwrap(),
        "host requested resync: terminal event queue overflowed"
    );

    let request = harness.next_request();
    harness.send(&resync_response(request.request_id, 1));
    assert_eq!(harness.frame(), (7, "snapshot".into(), 1));
    assert_eq!(harness.frame(), (6, "connected".into(), 0));
    assert_eq!(harness.finish(), Err("host bridge closed".into()));
}

/// The host reserved delivery credit for every quarantined event and only
/// releases it against this client's cumulative acknowledgement. Resuming in
/// place means nothing else ever will.
#[cfg(unix)]
#[test]
fn credit_for_quarantined_events_is_acknowledged_at_the_barrier() {
    let mut harness = StreamHarness::start(0);

    harness.send(&charged_output(2, b"12345"));
    assert_eq!(harness.frame(), (6, "resyncing".into(), 0));
    let request = harness.next_request();
    harness.send(&charged_output(3, b"1234567"));
    harness.send(&resync_response(request.request_id, 9));
    assert_eq!(harness.frame(), (7, "snapshot".into(), 9));

    let ack = harness.next_control();
    let Some(Payload::TerminalOutputAck(ack)) = ack.payload else {
        panic!("quarantined delivery credit was never returned to the host: {ack:?}");
    };
    assert_eq!(ack.connection_epoch, TEST_EPOCH);
    assert_eq!(ack.cumulative_bytes, 12);
    assert_eq!(ack.cumulative_records, 2);
}

#[cfg(unix)]
fn attach_answer(refusal: Option<&str>) -> v1::Envelope {
    envelope(
        ATTACH_REQUEST_ID,
        0,
        Payload::Response(v1::Response {
            ok: refusal.is_none(),
            error_code: refusal.map_or_else(String::new, |_| "terminal_attach_failed".into()),
            display_message: refusal.unwrap_or_default().into(),
            ..Default::default()
        }),
    )
}

/// The host serves an attach and every terminal request behind it in the
/// order they were written, so nothing waits for the attach's answer: the
/// connection reports itself live, and a request made through it is written
/// and answered, while the attach is still outstanding.
#[cfg(unix)]
#[test]
fn a_connection_is_usable_before_its_attach_is_answered() {
    let (mut harness, clock) = StreamHarness::connect();
    assert_eq!(harness.frame(), (6, "connected".into(), 0));
    assert!(harness.client.writer.lock().unwrap().is_some());

    let client = Arc::clone(&harness.client);
    let visibility = thread::spawn(move || {
        client.request(v1::Request {
            operation: v1::Operation::SetTerminalVisibility.into(),
            scope: "%1".into(),
            ..Default::default()
        })
    });
    let request = harness.next_request();
    assert!(request.request_id > ATTACH_REQUEST_ID);
    harness.send(&envelope(
        request.request_id,
        0,
        Payload::Response(v1::Response {
            ok: true,
            ..Default::default()
        }),
    ));
    assert!(visibility.join().unwrap().unwrap().ok);

    let before_answer = Instant::now();
    harness.send(&attach_answer(None));
    harness.send(&ordered_event(1, "after"));
    assert_eq!(harness.frame(), (3, "after".into(), 1));
    assert_eq!(harness.finish(), Err("host bridge closed".into()));
    assert!(clock.recv().unwrap().unwrap() >= before_answer);
}

/// Answered late, a refused attach still ends the connection with the
/// host's reason, as it did when the handshake waited for it.
#[cfg(unix)]
#[test]
fn a_refused_attach_still_fails_the_connection() {
    let (mut harness, clock) = StreamHarness::connect();
    assert_eq!(harness.frame(), (6, "connected".into(), 0));
    harness.send(&attach_answer(Some("session not found")));
    assert_eq!(
        harness.finish(),
        Err("terminal_attach_failed: session not found".into())
    );
    assert_eq!(clock.recv().unwrap(), None);
}

/// What the host sends ahead of the attach's answer — the attach's own seeds
/// and topology among it — is forwarded in order by the ordinary read loop,
/// including the scoped seed a recovery event asks for.
#[cfg(unix)]
#[test]
fn events_ahead_of_the_attach_answer_are_forwarded_in_order() {
    let (mut harness, _) = StreamHarness::connect();
    assert_eq!(harness.frame(), (6, "connected".into(), 0));
    harness.send(&ordered_event(1, "one"));
    harness.send(&envelope(
        0,
        2,
        Payload::Event(v1::HostEvent {
            kind: v1::EventKind::TerminalResnapshotRequired.into(),
            scope: "%1".into(),
            ..Default::default()
        }),
    ));
    harness.send(&ordered_event(3, "three"));
    assert_eq!(harness.frame(), (3, "one".into(), 1));
    assert_eq!(harness.frame(), (8, "protocol".into(), 2));
    assert_eq!(harness.frame(), (3, "three".into(), 3));
    let seed = harness.next_request();
    let Some(Payload::Request(seed)) = seed.payload else {
        unreachable!("next_request returns requests")
    };
    assert_eq!(
        (
            v1::Operation::try_from(seed.operation).unwrap(),
            seed.scope.as_str()
        ),
        (v1::Operation::RequestTerminalSeed, "%1")
    );

    harness.send(&attach_answer(None));
    harness.send(&ordered_event(4, "four"));
    assert_eq!(harness.frame(), (3, "four".into(), 4));
    assert_eq!(harness.finish(), Err("host bridge closed".into()));
}

/// The symptom the reader reports is the same whether the network dropped the
/// link or this side killed it; only the annotation separates them, and a
/// bridge nothing on this side tore down must not be blamed for a teardown.
#[test]
fn a_local_teardown_is_named_on_the_bridge_error_and_only_then() {
    assert_eq!(
        super::name_local_teardown(
            "frame I/O failed: failed to fill whole buffer".into(),
            Some("a control write missed its deadline"),
        ),
        "frame I/O failed: failed to fill whole buffer (torn down locally: a control write missed its deadline)"
    );
    assert_eq!(
        super::name_local_teardown("host bridge closed".into(), None),
        "host bridge closed"
    );
}

#[test]
fn handshake_refuses_a_different_contract_or_epoch_without_reading_a_snapshot() {
    for (major, epoch, expected) in [
        (tmux_agent_protocol::PROTOCOL_MAJOR - 1, 9, "protocol major"),
        (tmux_agent_protocol::PROTOCOL_MAJOR, 8, "connection epoch"),
    ] {
        let mut hello = envelope(
            1,
            0,
            Payload::ServerHello(v1::ServerHello {
                connection_epoch: epoch,
                ..Default::default()
            }),
        );
        hello.protocol_major = major;
        let mut reader = HostStream::new(Cursor::new(
            tmux_agent_protocol::encode_frame(&hello).unwrap(),
        ));
        let error =
            handshake_and_snapshot(&mut Vec::new(), &mut reader, 9, v1::StreamCompression::None)
                .err()
                .unwrap();
        assert!(error.contains(expected), "{error}");
    }
}

/// The desktop checks the helper only after a failure that names the
/// handshake, and an older helper on a different protocol major breaks the
/// handshake in any of these ways.
#[test]
fn every_handshake_failure_names_the_handshake() {
    struct Reset;
    impl Read for Reset {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::ConnectionReset.into())
        }
    }
    let frames = |envelopes: &[v1::Envelope]| {
        Cursor::new(
            envelopes
                .iter()
                .flat_map(|envelope| tmux_agent_protocol::encode_frame(envelope).unwrap())
                .collect::<Vec<u8>>(),
        )
    };
    let hello = |major: u32| {
        let mut hello = envelope(
            1,
            0,
            Payload::ServerHello(v1::ServerHello {
                connection_epoch: 9,
                ..Default::default()
            }),
        );
        hello.protocol_major = major;
        hello
    };
    let refused = envelope(
        2,
        0,
        Payload::Response(v1::Response {
            ok: false,
            error_code: "UNAVAILABLE".into(),
            display_message: "refused".into(),
            ..Default::default()
        }),
    );
    let mut failures = vec![
        handshake_and_snapshot(
            &mut Vec::new(),
            &mut HostStream::new(BufReader::new(Reset)),
            9,
            v1::StreamCompression::None,
        ),
        handshake_and_snapshot(
            &mut Vec::new(),
            &mut HostStream::new(Cursor::new(Vec::new())),
            9,
            v1::StreamCompression::None,
        ),
        handshake_and_snapshot(
            &mut Vec::new(),
            &mut HostStream::new(frames(std::slice::from_ref(&refused))),
            9,
            v1::StreamCompression::None,
        ),
        handshake_and_snapshot(
            &mut Vec::new(),
            &mut HostStream::new(frames(&[hello(tmux_agent_protocol::PROTOCOL_MAJOR - 1)])),
            9,
            v1::StreamCompression::None,
        ),
        handshake_and_snapshot(
            &mut Vec::new(),
            &mut HostStream::new(frames(&[
                hello(tmux_agent_protocol::PROTOCOL_MAJOR),
                refused,
            ])),
            9,
            v1::StreamCompression::None,
        ),
    ];
    for result in failures.drain(..) {
        let error = result.err().unwrap();
        assert!(error.contains("handshake"), "{error}");
    }
}

#[test]
fn the_first_server_on_an_empty_host_is_adopted_without_reconnecting() {
    let client = Arc::new(TerminalClient::new());
    *client.server_identity.lock().unwrap() = super::super::NO_TMUX_SERVER.into();
    let delivered = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&delivered);
    let channel = TerminalEventChannel::new(
        Uuid::new_v4(),
        crate::platform::test_sink(move |body| {
            sink.lock().unwrap().push(body);
            Ok(())
        }),
        Arc::clone(&client.delivery_window),
    );
    let mut identity = super::super::NO_TMUX_SERVER.to_owned();
    let started = |sequence| {
        envelope(
            0,
            sequence,
            Payload::Event(v1::HostEvent {
                kind: v1::EventKind::TopologySnapshot.into(),
                snapshot: Some(v1::Snapshot {
                    server_identity: "server-a".into(),
                    sessions: vec![v1::Session::default()],
                    ..Default::default()
                }),
                ..Default::default()
            }),
        )
    };
    let (next, _) = process_event(started(1), 0, &mut identity, &channel, &client).unwrap();
    assert_eq!(next, 1);
    assert_eq!(identity, "server-a");
    assert_eq!(*client.server_identity.lock().unwrap(), "server-a");
    assert_eq!(delivered.lock().unwrap().len(), 1);
    // Only the empty host is adopted: a second server still reconnects.
    let replaced = envelope(
        0,
        2,
        Payload::Event(v1::HostEvent {
            kind: v1::EventKind::TopologySnapshot.into(),
            snapshot: Some(v1::Snapshot {
                server_identity: "server-b".into(),
                ..Default::default()
            }),
            ..Default::default()
        }),
    );
    assert_eq!(
        process_event(replaced, 1, &mut identity, &channel, &client).unwrap_err(),
        "tmux server identity changed; authoritative reconnect required"
    );
}
