use super::{Pty, PtyConfig, PtyEvent, filter_cursor_position_requests};

#[test]
fn cpr_filter_delivers_entire_quiet_prompt() {
    let (output, carry, request) = filter_cursor_position_requests(&[], b"prompt> ");
    assert_eq!(output, b"prompt> ");
    assert!(carry.is_empty());
    assert!(!request);
}

#[test]
fn cpr_filter_matches_every_split_without_replaying_request_tail() {
    for sequence in [b"\x1b[6n".as_slice(), b"\x1b[?6n".as_slice()] {
        let (output, carry, request) = filter_cursor_position_requests(&[], sequence);
        assert!(output.is_empty(), "complete CPR must not reach the viewer");
        assert!(
            carry.is_empty(),
            "recognized CPR must leave no duplicate tail"
        );
        assert!(
            request,
            "complete CPR must be answered without another read"
        );

        for split in 1..sequence.len() {
            let first = [b"head".as_slice(), &sequence[..split]].concat();
            let (output, carry, request) = filter_cursor_position_requests(&[], &first);
            assert_eq!(output, b"head");
            assert_eq!(carry, sequence[..split]);
            assert!(!request);

            let second = [&sequence[split..], b" tail".as_slice()].concat();
            let (output, carry, request) = filter_cursor_position_requests(&carry, &second);
            assert_eq!(output, b" tail");
            assert!(carry.is_empty());
            assert!(request, "split CPR must be answered and filtered");
        }
    }
}

#[test]
fn cpr_filter_keeps_unrelated_escape_and_utf8_bytes() {
    for bytes in [
        b"\x1b[31mred\x1b[0m".as_slice(),
        b"\x1b[?25lprompt> ".as_slice(),
        "\u{03bb}> ".as_bytes(),
        b"\x1b[7n".as_slice(),
        b"\x1b[?7n".as_slice(),
    ] {
        let (output, carry, request) = filter_cursor_position_requests(&[], bytes);
        assert_eq!(output, bytes);
        assert!(carry.is_empty());
        assert!(!request);
    }
    // The next read disproves this partial CPR: every original byte must
    // reach the viewer, including the previously ambiguous CSI prefix.
    let (output, carry, request) = filter_cursor_position_requests(b"\x1b[", b"31mred");
    assert_eq!(output, b"\x1b[31mred");
    assert!(carry.is_empty());
    assert!(!request);
}

#[cfg(unix)]
struct CapturedReplies(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

#[cfg(unix)]
impl std::io::Write for CapturedReplies {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(unix)]
struct ChunkedReader {
    stream: std::os::unix::net::UnixStream,
    limit: usize,
}

#[cfg(unix)]
impl std::io::Read for ChunkedReader {
    fn read(&mut self, data: &mut [u8]) -> std::io::Result<usize> {
        let limit = data.len().min(self.limit);
        std::io::Read::read(&mut self.stream, &mut data[..limit])
    }
}

/// Real blocking stream/readiness/channel boundary. Limiting read size
/// makes CPR splits deterministic without sleeps between child writes.
#[cfg(unix)]
struct ReaderProbe {
    output: std::os::unix::net::UnixStream,
    events: tokio::sync::mpsc::Receiver<PtyEvent>,
    replies: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(unix)]
impl ReaderProbe {
    fn new(read_limit: usize) -> Self {
        use std::os::fd::AsFd;

        let (output, stream) = std::os::unix::net::UnixStream::pair().unwrap();
        let idle_fd = stream.as_fd().try_clone_to_owned().unwrap();
        let replies = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = replies.clone();
        let (tx, events) = tokio::sync::mpsc::channel(64);
        let thread = std::thread::spawn(move || {
            Pty::reader_loop(
                Box::new(ChunkedReader {
                    stream,
                    limit: read_limit,
                }),
                Box::new(move |reply: &[u8]| {
                    let mut writer = CapturedReplies(captured.clone());
                    let _ = std::io::Write::write_all(&mut writer, reply);
                }),
                tx,
                idle_fd,
                None,
            );
        });
        Self {
            output,
            events,
            replies,
            thread: Some(thread),
        }
    }

    async fn bytes(&mut self, count: usize) -> Vec<u8> {
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            let mut output = Vec::new();
            while output.len() < count {
                match self.events.recv().await {
                    Some(PtyEvent::Output(bytes)) => output.extend(bytes),
                    event => panic!("reader ended before forwarding pending bytes: {event:?}"),
                }
            }
            output
        })
        .await
        .expect("quiet reader retained output past its idle deadline")
    }
}

#[cfg(unix)]
impl Drop for ReaderProbe {
    fn drop(&mut self) {
        // Unblock the reader even when an assertion unwinds. Test traffic
        // cannot fill the 64-event channel while this thread finishes.
        let _ = self.output.shutdown(std::net::Shutdown::Write);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn cpr_reader_flushes_ambiguous_suffix_on_idle_without_another_read() {
    use std::io::Write;

    for suffix in [b"\x1b".as_slice(), b"\x1b[", b"\x1b[6", b"\x1b[?6"] {
        let mut reader = ReaderProbe::new(16384);
        let bytes = [b"prompt> ".as_slice(), suffix].concat();
        reader.output.write_all(&bytes).unwrap();
        assert_eq!(reader.bytes(bytes.len()).await, bytes);
        assert!(reader.replies.lock().unwrap().is_empty());
        // The connection is still open, with no further input/EOF needed
        // to expose the suffix. A later chunk must not replay it again.
        reader.output.write_all(b"!").unwrap();
        assert_eq!(reader.bytes(1).await, b"!");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn cpr_reader_answers_and_filters_requests_split_across_reads() {
    use std::io::Write;

    for sequence in [b"\x1b[6n".as_slice(), b"\x1b[?6n".as_slice()] {
        let mut reader = ReaderProbe::new(2);
        reader
            .output
            .write_all(&[b"head".as_slice(), sequence, b" tail"].concat())
            .unwrap();
        assert_eq!(reader.bytes(9).await, b"head tail");
        assert_eq!(*reader.replies.lock().unwrap(), b"\x1b[1;1R");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn cpr_reader_flushes_partial_request_before_eof() {
    use std::io::Write;

    let mut reader = ReaderProbe::new(16384);
    reader.output.write_all(b"\x1b[").unwrap();
    reader.output.shutdown(std::net::Shutdown::Write).unwrap();
    assert_eq!(reader.bytes(2).await, b"\x1b[");
    let event = tokio::time::timeout(std::time::Duration::from_secs(3), reader.events.recv())
        .await
        .unwrap();
    assert!(matches!(event, Some(PtyEvent::Exited(None))));
    assert!(reader.replies.lock().unwrap().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn quiet_pty_delivers_prompt_before_more_output_or_exit() {
    let mut pty = Pty::spawn(
        "quiet-prompt",
        PtyConfig {
            command: "sh".into(),
            args: vec!["-c".into(), "printf 'prompt> '; read -r pending".into()],
            ..PtyConfig::default()
        },
    )
    .expect("quiet PTY must spawn");
    let output = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        let mut output = Vec::new();
        while output.len() < 8 {
            match pty.recv().await {
                Some(PtyEvent::Output(bytes)) => output.extend(bytes),
                _ => break,
            }
        }
        output
    })
    .await;
    let child_status = pty.child.try_wait();
    // Always release the gated child, including the expected red timeout.
    pty.kill_tree_force();
    let _ = pty.child.wait();
    assert_eq!(
        output.expect("quiet prompt ending was withheld"),
        b"prompt> "
    );
    assert!(
        child_status.unwrap().is_none(),
        "prompt must arrive while child is live"
    );
}
