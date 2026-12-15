//! Native transport for a verifier launch on the local factory GUI socket.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use crate::mcp::tools::core::workflow::premerge_verification::{
    LaunchError, Retry, retry_for_code,
};
use crate::ui::factory::{
    ClientMessage, DaemonMessage, FRAME_HEADER_SIZE, MAX_MESSAGE_SIZE, ProtocolCapability,
    decode_length, encode_message, gui_socket_path,
};

/// How long one request waits for the daemon's answer.
const RESPONSE_DEADLINE: Duration = Duration::from_secs(5);

/// The daemon did not answer within [`RESPONSE_DEADLINE`] (cas-7caf). A timed
/// socket read reports this as EAGAIN ("os error 35" on macOS, 11 on Linux);
/// it means a busy daemon, which may still finish the launch, not a host limit.
#[derive(Debug)]
struct ResponseDeadline;

impl std::fmt::Display for ResponseDeadline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "verifier daemon response deadline: no answer within {} s",
            RESPONSE_DEADLINE.as_secs()
        )
    }
}

impl std::error::Error for ResponseDeadline {}

fn read_frame(stream: &mut UnixStream, deadline: Instant) -> anyhow::Result<DaemonMessage> {
    fn read(
        stream: &mut UnixStream,
        mut bytes: &mut [u8],
        deadline: Instant,
    ) -> anyhow::Result<()> {
        while !bytes.is_empty() {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .filter(|left| !left.is_zero())
                .ok_or(ResponseDeadline)?;
            stream.set_read_timeout(Some(remaining))?;
            match stream.read(bytes) {
                Ok(0) => anyhow::bail!("verifier daemon disconnected"),
                Ok(n) => bytes = &mut bytes[n..],
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    return Err(ResponseDeadline.into());
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
    let mut header = [0; FRAME_HEADER_SIZE];
    read(stream, &mut header, deadline)?;
    let size = decode_length(&header);
    anyhow::ensure!(
        size <= MAX_MESSAGE_SIZE,
        "verifier daemon frame exceeds protocol limit"
    );
    let mut body = vec![0; size];
    read(stream, &mut body, deadline)?;
    Ok(serde_json::from_slice(&body)?)
}

/// The daemon's answer, carried through the socket read as its own error type.
#[derive(Debug)]
struct Refused(String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

/// The daemon predates verifier launches: only an update changes that.
#[derive(Debug)]
struct Unsupported;

impl std::fmt::Display for Unsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("verifier_factory_unsupported: factory daemon lacks verifier launch support; update/relaunch the factory daemon")
    }
}

impl std::error::Error for Unsupported {}

pub(in crate::mcp::tools::core) fn request(
    session: &str,
    dispatch: &str,
) -> Result<(), LaunchError> {
    let request = || -> anyhow::Result<()> {
        let deadline = Instant::now() + RESPONSE_DEADLINE;
        let mut stream = UnixStream::connect(gui_socket_path(session))?;
        match read_frame(&mut stream, deadline)? {
            DaemonMessage::Welcome {
                session_name,
                capabilities,
                ..
            } if session_name == session
                && capabilities.contains(&ProtocolCapability::VerifierLaunch) => {}
            _ => return Err(Unsupported.into()),
        }
        stream.set_write_timeout(Some(deadline.saturating_duration_since(Instant::now())))?;
        stream.write_all(&encode_message(&ClientMessage::LaunchVerifier {
            dispatch_id: dispatch.into(),
        })?)?;
        loop {
            match read_frame(&mut stream, deadline)? {
                DaemonMessage::VerifierLaunched { dispatch_id } if dispatch_id == dispatch => {
                    return Ok(());
                }
                DaemonMessage::Error {
                    message,
                    client_ref,
                } if client_ref.as_deref() == Some(dispatch) => {
                    return Err(Refused(message).into());
                }
                _ => {}
            }
        }
    };
    request().map_err(|error| {
        let retry = if let Some(Refused(message)) = error.downcast_ref::<Refused>() {
            retry_for_code(message)
        } else if error.is::<Unsupported>() {
            Retry::Never
        } else if error.is::<ResponseDeadline>() {
            // A busy daemon: wait behind it without spending an attempt.
            Retry::Contended
        } else {
            Retry::Backoff
        };
        LaunchError {
            retry,
            message: format!("verifier_factory_launch: {error:#}"),
        }
    })
}
