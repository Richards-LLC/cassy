//! Process construction and successful-spawn accounting. Keep native commands
//! private: fluent setters must return the counted command, never a raw builder.
#![allow(
    clippy::disallowed_methods,
    reason = "the counted process construction seam"
)]

use std::ffi::OsStr;
use std::io;
use std::ops::Deref;
use std::path::Path;
use std::process::{Child, ExitStatus, Output, Stdio};

fn spawned<T>(result: io::Result<T>) -> io::Result<T> {
    if result.is_ok() {
        crate::footprint_watchdog::note_spawn();
    }
    result
}

macro_rules! builders {
    () => {
        pub fn arg<S: AsRef<OsStr>>(&mut self, arg: S) -> &mut Self {
            self.inner.arg(arg);
            self
        }
        pub fn args<I, S>(&mut self, args: I) -> &mut Self
        where
            I: IntoIterator<Item = S>,
            S: AsRef<OsStr>,
        {
            self.inner.args(args);
            self
        }
        pub fn env<K: AsRef<OsStr>, V: AsRef<OsStr>>(&mut self, key: K, val: V) -> &mut Self {
            self.inner.env(key, val);
            self
        }
        pub fn envs<I, K, V>(&mut self, vars: I) -> &mut Self
        where
            I: IntoIterator<Item = (K, V)>,
            K: AsRef<OsStr>,
            V: AsRef<OsStr>,
        {
            self.inner.envs(vars);
            self
        }
        pub fn env_remove<K: AsRef<OsStr>>(&mut self, key: K) -> &mut Self {
            self.inner.env_remove(key);
            self
        }
    };
}

#[derive(Debug)]
pub struct Command {
    inner: std::process::Command,
    explicit_stdio: [bool; 3],
}

impl Command {
    pub fn new<S: AsRef<OsStr>>(program: S) -> Self {
        Self {
            inner: std::process::Command::new(program),
            explicit_stdio: [false; 3],
        }
    }

    builders!();

    pub fn current_dir<P: AsRef<Path>>(&mut self, dir: P) -> &mut Self {
        self.inner.current_dir(dir);
        self
    }

    pub fn env_clear(&mut self) -> &mut Self {
        self.inner.env_clear();
        self
    }

    pub fn stdin<T: Into<Stdio>>(&mut self, io: T) -> &mut Self {
        self.explicit_stdio[0] = true;
        self.inner.stdin(io);
        self
    }
    pub fn stdout<T: Into<Stdio>>(&mut self, io: T) -> &mut Self {
        self.explicit_stdio[1] = true;
        self.inner.stdout(io);
        self
    }
    pub fn stderr<T: Into<Stdio>>(&mut self, io: T) -> &mut Self {
        self.explicit_stdio[2] = true;
        self.inner.stderr(io);
        self
    }
    pub fn spawn(&mut self) -> io::Result<Child> {
        spawned(self.inner.spawn())
    }
    pub fn status(&mut self) -> io::Result<ExitStatus> {
        self.spawn()?.wait()
    }
    pub fn output(&mut self) -> io::Result<Output> {
        // std output supplies defaults only for streams the caller did not set.
        // Restore them after spawning, including on failure, for command reuse.
        if !self.explicit_stdio[0] {
            self.inner.stdin(Stdio::null());
        }
        if !self.explicit_stdio[1] {
            self.inner.stdout(Stdio::piped());
        }
        if !self.explicit_stdio[2] {
            self.inner.stderr(Stdio::piped());
        }
        let child = self.spawn();
        if !self.explicit_stdio[0] {
            self.inner.stdin(Stdio::inherit());
        }
        if !self.explicit_stdio[1] {
            self.inner.stdout(Stdio::inherit());
        }
        if !self.explicit_stdio[2] {
            self.inner.stderr(Stdio::inherit());
        }
        child?.wait_with_output()
    }

    /// Hydration only changes environment variables, never process or stdio state.
    pub(crate) fn configure_violet(&mut self, harness: &str) {
        cas_pty::violet_env::configure_command(&mut self.inner, harness);
    }

    #[cfg(unix)]
    pub fn process_group(&mut self, pgroup: i32) -> &mut Self {
        use std::os::unix::process::CommandExt;
        self.inner.process_group(pgroup);
        self
    }
    #[cfg(unix)]
    pub fn arg0<S: AsRef<OsStr>>(&mut self, arg: S) -> &mut Self {
        use std::os::unix::process::CommandExt;
        self.inner.arg0(arg);
        self
    }
    #[cfg(unix)]
    pub unsafe fn pre_exec<F>(&mut self, f: F) -> &mut Self
    where
        F: FnMut() -> io::Result<()> + Send + Sync + 'static,
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: the caller must uphold the native pre_exec contract.
        unsafe {
            self.inner.pre_exec(f);
        }
        self
    }
    #[cfg(unix)]
    pub fn exec(&mut self) -> io::Error {
        use std::os::unix::process::CommandExt;
        // exec replaces this process; it does not create a child.
        self.inner.exec()
    }
}

impl Deref for Command {
    type Target = std::process::Command;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

#[derive(Debug)]
pub struct AsyncCommand {
    inner: tokio::process::Command,
}

impl AsyncCommand {
    pub fn new<S: AsRef<OsStr>>(program: S) -> Self {
        Self {
            inner: tokio::process::Command::new(program),
        }
    }

    builders!();

    pub fn stdin<T: Into<Stdio>>(&mut self, io: T) -> &mut Self {
        self.inner.stdin(io);
        self
    }
    pub fn stdout<T: Into<Stdio>>(&mut self, io: T) -> &mut Self {
        self.inner.stdout(io);
        self
    }
    pub fn stderr<T: Into<Stdio>>(&mut self, io: T) -> &mut Self {
        self.inner.stderr(io);
        self
    }
    pub fn kill_on_drop(&mut self, kill: bool) -> &mut Self {
        self.inner.kill_on_drop(kill);
        self
    }
    pub fn spawn(&mut self) -> io::Result<tokio::process::Child> {
        spawned(self.inner.spawn())
    }
    pub fn status(&mut self) -> impl Future<Output = io::Result<ExitStatus>> + use<> {
        // Tokio starts the process before the returned future is polled.
        let child = self.spawn();
        async move {
            let mut child = child?;
            child.stdin.take();
            child.stdout.take();
            child.stderr.take();
            child.wait().await
        }
    }
    pub fn output(&mut self) -> impl Future<Output = io::Result<Output>> + use<> {
        // Unlike std, Tokio always replaces stdout/stderr with pipes.
        self.inner.stdout(Stdio::piped()).stderr(Stdio::piped());
        let child = self.spawn();
        async move { child?.wait_with_output().await }
    }
    #[cfg(unix)]
    pub unsafe fn pre_exec<F>(&mut self, f: F) -> &mut Self
    where
        F: FnMut() -> io::Result<()> + Send + Sync + 'static,
    {
        // SAFETY: the caller must uphold the native pre_exec contract.
        unsafe {
            self.inner.pre_exec(f);
        }
        self
    }
}

impl From<Command> for AsyncCommand {
    fn from(command: Command) -> Self {
        Self {
            inner: tokio::process::Command::from(command.inner),
        }
    }
}

impl Deref for AsyncCommand {
    type Target = tokio::process::Command;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}
