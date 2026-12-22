//! The Docker container a registered `docker run` server owns.

use super::PID_PUBLISH_TIMEOUT;
use crate::bounded_process::Command;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::{fs, io};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DockerRun {
    pub executable: PathBuf,
    pub cid_file: PathBuf,
}

impl DockerRun {
    pub fn command(&self, cwd: &Path, args: &[&str]) -> io::Result<std::process::Output> {
        let mut child = Command::new(&self.executable)
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if child.try_wait()?.is_some() {
                return child.wait_with_output();
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Docker lifecycle command exceeded 10 seconds",
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    pub fn container_id(&self) -> io::Result<String> {
        // A just-started client may still be contacting the daemon. Refuse to
        // claim success until its CID exists; retries use the same durable file.
        let deadline = std::time::Instant::now() + PID_PUBLISH_TIMEOUT;
        loop {
            match fs::read_to_string(&self.cid_file) {
                Ok(id) => {
                    let id = id.trim().to_string();
                    if id.is_empty() && std::time::Instant::now() < deadline {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                        continue;
                    }
                    if id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Ok(id);
                    }
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Docker CID file does not contain a full container ID",
                    ));
                }
                Err(error)
                    if error.kind() == io::ErrorKind::NotFound
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(error) => {
                    return Err(io::Error::new(
                        error.kind(),
                        format!("Docker run has no readable container ID: {error}"),
                    ));
                }
            }
        }
    }

    /// Detached runs outlive their client; inspect only this run's captured ID.
    pub fn is_running(&self, cwd: &Path) -> io::Result<bool> {
        let id = self.container_id()?;
        let inspected = self.command(cwd, &["inspect", "--format={{.State.Running}}", &id])?;
        if inspected.status.success() {
            match String::from_utf8_lossy(&inspected.stdout).trim() {
                "true" => return Ok(true),
                "false" => return Ok(false),
                _ => {}
            }
        } else if container_removed(&inspected) {
            return Ok(false);
        }
        Err(io::Error::other(format!(
            "Docker container {id} liveness could not be confirmed (inspect {}): {}",
            inspected.status,
            String::from_utf8_lossy(&inspected.stderr).trim()
        )))
    }
}

pub fn container_removed(inspected: &std::process::Output) -> bool {
    let stderr = String::from_utf8_lossy(&inspected.stderr).to_ascii_lowercase();
    !inspected.status.success()
        && (stderr.contains("no such object:") || stderr.contains("no such container:"))
}
