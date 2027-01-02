use super::{crown, hold, probe_comm};
use clap::{Args, Subcommand};

/// Launch hierarchical multi-agent factory session
#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct FactoryArgs {
    /// Host workers for this train's owning supervisor on another machine.
    #[arg(long, global = true, value_name = "TRAIN")]
    pub worker_host: Option<String>,
    /// Factory subcommand
    #[command(subcommand)]
    pub command: Option<FactoryCommands>,

    /// Number of worker agents (default: 0 for supervisor-only startup)
    #[arg(long, short = 'w', default_value = "0", global = true)]
    pub workers: u8,

    /// Custom session name
    #[arg(long, short = 'n', global = true)]
    pub name: Option<String>,

    /// Start a new session instead of auto-attaching an existing one
    #[arg(long = "new", global = true)]
    pub start_new: bool,

    /// Attach to an existing session without prompting (skip confirmation)
    #[arg(long, global = true)]
    pub attach: bool,

    /// Disable worktree-based worker isolation (all agents share the same directory)
    #[arg(long, global = true)]
    pub no_worktrees: bool,

    /// Custom directory for worker worktrees (default: .cas/worktrees under project)
    #[arg(long, global = true)]
    pub worktree_root: Option<std::path::PathBuf>,

    /// Remove all worker worktree directories
    #[arg(long, conflicts_with = "workers")]
    pub cleanup: bool,

    /// Show what would be removed without actually deleting (use with --cleanup)
    #[arg(long, requires = "cleanup")]
    pub dry_run: bool,

    /// Force cleanup without confirmation (use with --cleanup)
    #[arg(long, short = 'f', requires = "cleanup")]
    pub force: bool,

    /// Run daemon in foreground (no fork) instead of attaching
    #[arg(long, hide = true)]
    pub legacy: bool,

    /// Enable desktop/terminal notifications for task events
    #[arg(long)]
    pub notify: bool,

    /// Also ring terminal bell on notifications (use with --notify)
    #[arg(long, requires = "notify")]
    pub bell: bool,

    /// Use tabbed worker view instead of side-by-side (default: side-by-side)
    #[arg(long, global = true)]
    pub tabbed: bool,

    /// Record terminal sessions for time-travel playback
    #[arg(long, global = true)]
    pub record: bool,

    /// Supervisor CLI to use (claude, codex, grok, opencode or agy). Default: [llm.supervisor]
    /// harness, else claude.
    #[arg(long, value_name = "CLI")]
    pub supervisor_cli: Option<String>,

    /// Worker CLI to use (claude, codex, grok, opencode or agy). Default: [llm.worker]
    /// harness, else the stock worker default.
    #[arg(long, value_name = "CLI")]
    pub worker_cli: Option<String>,

    /// Persist this supervisor provider as the default for future sessions.
    ///
    /// When set, writes `[llm.supervisor] harness = "<provider>"` to
    /// `~/.cas/config.toml` before launching, and prints a confirmation line.
    /// Use with `cas factory --supervisor-cli <provider> --default`.
    #[arg(long = "default")]
    pub set_default: bool,

    /// Internal: whether `supervisor_cli` was explicitly specified by the
    /// caller (provider shortcut or programmatic use) rather than left at the
    /// clap default. Set to `true` by provider shortcuts so that the
    /// config-harness override in `execute` does NOT clobber the explicit
    /// provider choice with the persisted default.
    ///
    /// NOT exposed as a CLI flag — callers that need to signal "explicit" set
    /// this field directly on the `FactoryArgs` value before calling execute.
    #[arg(skip)]
    pub supervisor_cli_explicit: bool,

    /// Internal account directory selected by a provider shortcut. Keeping
    /// this with the explicit harness choice makes supervisor availability
    /// checks use the account the spawned pane inherits.
    #[arg(skip)]
    pub supervisor_config_dir: Option<std::path::PathBuf>,

    /// Accepted for old scripts; the cloud stream it turned off is gone.
    #[arg(long, global = true, hide = true)]
    pub no_phone_home: bool,

    /// Per-worker spec override as a JSON object (repeatable).
    ///
    /// Each value is a JSON object with optional fields `name`, `cli`,
    /// `model`, `effort`.  Matched to worker slots by name first, then
    /// by sequential position.  Example:
    ///   --worker-spec '{"name":"alice","cli":"codex"}' \
    ///   --worker-spec '{"name":"bob","cli":"claude","effort":"high"}'
    #[arg(long = "worker-spec", value_name = "JSON")]
    pub worker_spec: Vec<String>,

    /// Use a named lane instead of explicit CLI/model/effort controls.
    // Names and account metadata may still be supplied with a lane.
    #[arg(long, global = true)]
    pub lane: Option<String>,

    /// Supervisor spec override as a JSON object (singular).
    ///
    /// A JSON object with optional fields `cli`, `model`, `effort`.
    /// Overrides `--supervisor-cli`/`--supervisor-model`/`--supervisor-effort`
    /// and `[factory.supervisor]` config.  Example:
    ///   --supervisor-spec '{"cli":"claude","model":"claude-opus-5","effort":"xhigh"}'
    #[arg(long = "supervisor-spec", value_name = "JSON")]
    pub supervisor_spec: Option<String>,

    /// Refuse unavailable Codex instead of falling back to Claude.
    // OR'd with factory.strict_cli; Codex availability includes its auth.json.
    #[arg(long = "strict-cli", global = true)]
    pub strict_cli: bool,

    /// cas-e719: stop at the launch boundary. Runs the terminal check and the
    /// operator-only launch gate exactly as a launch would, prints
    /// `launch check: ...` and exits without starting a factory. The release
    /// gate's operator launch smoke drives it from a clean operator shell.
    #[arg(long, hide = true)]
    pub check_launch: bool,
}

impl FactoryArgs {
    /// The `--supervisor-cli` value, or `claude` when the flag was not given.
    pub(crate) fn supervisor_cli_or_default(&self) -> &str {
        self.supervisor_cli.as_deref().unwrap_or("claude")
    }

    /// Whether the supervisor CLI was explicitly supplied via `--supervisor-cli`
    /// or a provider shortcut (`cas claude`, `cas codex`, `cas grok`, `cas agy`,
    /// `cas opencode`).
    pub(crate) fn supervisor_cli_is_explicit(&self) -> bool {
        self.supervisor_cli_explicit || self.supervisor_cli.is_some()
    }

    /// The `--worker-cli` value, or `claude` when the flag was not given.
    pub(crate) fn worker_cli_or_default(&self) -> &str {
        self.worker_cli.as_deref().unwrap_or("claude")
    }
}

impl Default for FactoryArgs {
    fn default() -> Self {
        Self {
            worker_host: None,
            command: None,
            workers: 0,
            name: None,
            start_new: false,
            attach: false,
            no_worktrees: false,
            worktree_root: None,
            cleanup: false,
            dry_run: false,
            force: false,
            legacy: false,
            notify: false,
            bell: false,
            tabbed: false,
            record: false,
            supervisor_cli: None,
            worker_cli: None,
            no_phone_home: false,
            worker_spec: vec![],
            lane: None,
            supervisor_spec: None,
            set_default: false,
            supervisor_cli_explicit: false,
            supervisor_config_dir: None,
            strict_cli: false,
            check_launch: false,
        }
    }
}

/// Arguments for `cas attach`
#[derive(Args, Debug, Clone)]
pub struct AttachArgs {
    /// Session name to attach to (default: most recent)
    pub name: Option<String>,

    /// Remote target over SSH: `device:factory-id`
    #[arg(long)]
    pub remote: Option<String>,

    /// Specific worker to focus on (used with --remote)
    #[arg(long)]
    pub worker: Option<String>,
}

/// Arguments for `cas kill`
#[derive(Args, Debug, Clone)]
pub struct KillArgs {
    /// Session name to kill (interactive picker if omitted)
    pub name: Option<String>,

    /// Skip confirmation prompts, including the --force-stale one
    #[arg(long, short = 'f')]
    pub force: bool,

    /// Clear a session whose recorded PID now runs another program, reaping its workers
    ///
    /// Use when `cas kill` reports the session's PID as running but could not
    /// confirm it is the factory daemon, and `ps -p <pid>` shows a different
    /// program. Removes the session record and reaps its recorded worker
    /// process groups (each checked against its recorded start time) without
    /// signalling that PID. Refuses when the PID has the daemon's recorded
    /// start time. Asks for confirmation unless --force is also given.
    #[arg(long)]
    pub force_stale: bool,
}

/// Arguments for `cas kill-all`
#[derive(Args, Debug, Clone)]
pub struct KillAllArgs {
    /// Force kill without confirmation
    #[arg(long, short = 'f')]
    pub force: bool,
}

/// Internal factory subcommands (hidden from help)
#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum FactoryCommands {
    /// Check whether this binary can adopt an inherited daemon manifest.
    #[command(hide = true)]
    HandoffCheck {
        #[arg(long)]
        schema: u32,
    },
    /// Load the installed build without stopping panes or changing the daemon PID.
    Reexec {
        #[arg(long)]
        session: Option<String>,
    },
    /// Operator: resume an epic after reviewing its design against the plan.
    DesignReviewLift {
        epic: String,
        /// Review outcome and why staffing can resume.
        #[arg(long)]
        reason: String,
    },
    /// Inspect or change the operator's project hold
    Hold {
        #[command(subcommand)]
        command: hold::HoldCommand,
    },
    /// Check the project crown before a lead-only action
    Crown {
        #[command(subcommand)]
        command: crown::CrownCommand,
    },
    /// Run the CI watcher's GitHub reads without persisting anything, at the
    /// daemon's cadence, and print the calls they spent (cas-c24e).
    #[command(hide = true)]
    CiWatchDryRun {
        /// How long to poll
        #[arg(long, default_value_t = 15)]
        minutes: u64,
        /// Factory session whose ci_completed reminders the poll reads
        #[arg(long, default_value = "")]
        session: String,
    },
    /// Internal JSON parity for the advisory verification shadow action.
    #[command(hide = true)]
    ShadowReview {
        #[arg(long)]
        request: std::path::PathBuf,
    },
    /// Publish a dead worker's explicit commit on the successor's own task ref.
    RecoverBranch {
        #[arg(long)]
        task_id: String,
        /// JSON request: branch, full head SHA, expected_remote (empty for absent).
        #[arg(long)]
        request: std::path::PathBuf,
    },
    /// Record an existing supervisor-run named test for an assigned task.
    RecordTestReceipt {
        #[arg(long)]
        task_id: String,
        /// Path to the JSON request file. Fields: head, repo, cargo_args (array of argv strings), log_path and exit_code.
        #[arg(long)]
        request: std::path::PathBuf,
    },
    /// Capped compile and named-test runner: a factory worker's only Cargo path (H-03).
    #[command(
        hide = true,
        after_help = "Examples:\n  cas factory worker-check --cas-root \"$CAS_ROOT\" -- nextest run -p <crate> --lib -E 'test(<name>)'\n  cas factory worker-check --cas-root \"$CAS_ROOT\" -- nextest run -p cas-hub -E 'test(machine_protocol_tests)' --and nextest run -p cas-project -E 'test(m316_commander_turn_receipts)'\n  cas factory worker-check --cas-root \"$CAS_ROOT\" -- jest path/to/file.test.ts\n\nIn the Cassy workspace, join named runs for distinct crates with --and to share build admission. Each crate needs a nonzero result.\nJavaScript runners: vitest, jest or playwright, then repository-relative test files."
    )]
    WorkerCheck {
        #[arg(long)]
        cas_root: std::path::PathBuf,
        /// Start the runner in its own session and return (backgrounded calls).
        #[arg(long)]
        detach: bool,
        /// Server-created run identity, inherited only by the detached producer.
        #[arg(long, hide = true, conflicts_with = "detach")]
        completion_id: Option<String>,
        /// Fixed provider credential scrub plus this private XDG directory, applied to tests only.
        #[arg(long)]
        isolated_test_env: Option<std::path::PathBuf>,
        /// Allowlisted child-only NAME=value or -NAME test input.
        #[arg(long, hide = true, allow_hyphen_values = true)]
        test_env: Vec<String>,
        /// Cargo arguments, or vitest|jest|playwright followed by test files
        #[arg(last = true, required = true, value_name = "RUNNER_ARGS")]
        cargo_args: Vec<String>,
    },
    /// Internal: the process in an ACP pane. It runs the harness's ACP server
    /// and passes prompts, cancels and permission requests between it and Cassy.
    #[command(hide = true)]
    AcpHost {
        #[arg(long)]
        harness: String,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        effort: Option<String>,
        /// First prompt, sent once the session is open.
        #[arg(long, allow_hyphen_values = true)]
        prompt: Option<String>,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Internal: record a proof script's run in a worker checkout so a task
    /// start waits for it; prints the run id, or nothing outside a worker checkout.
    #[command(hide = true)]
    WorkerRunBegin {
        #[arg(long)]
        cas_root: std::path::PathBuf,
        /// Any directory inside the checkout the script reads.
        #[arg(long)]
        repo: std::path::PathBuf,
        /// The script's own process; the run holds the checkout while it lives.
        #[arg(long)]
        pid: u32,
    },
    /// Internal: record the exit of a run from `worker-run-begin`.
    #[command(hide = true)]
    WorkerRunEnd {
        #[arg(long)]
        cas_root: std::path::PathBuf,
        #[arg(long)]
        id: String,
        #[arg(long, allow_hyphen_values = true)]
        code: i32,
    },
    /// Create a disposable task-owned detached checkout; print its absolute path.
    #[command(
        override_usage = "cas factory scratch-checkout [OPTIONS]\n       --cas-root <ROOT> --task-id <TASK> --head <SHA>"
    )]
    ScratchCheckout {
        #[arg(long)]
        cas_root: std::path::PathBuf,
        #[arg(long)]
        task_id: String,
        #[arg(long)]
        dispatch_id: Option<String>,
        #[arg(long)]
        head: String,
    },
    /// Run a task's named tests at a verification's bound head under the
    /// worker builder cap (task-verifier capped lane, cas-d95c)
    VerifierTest {
        #[arg(long)]
        cas_root: std::path::PathBuf,
        /// Task owning the disposable checkout
        #[arg(long)]
        task_id: String,
        #[arg(long)]
        dispatch_id: Option<String>,
        /// Full commit SHA of the verification's bound head
        #[arg(long)]
        head: String,
        /// `nextest run -p <crate> [--lib|--test <harness>] -E 'test(name)'`
        #[arg(last = true, required = true)]
        cargo_args: Vec<String>,
    },
    /// Report Claude, Codex, Grok, OpenCode and Antigravity readiness without spawning workers
    ///
    /// Claude, Codex, Grok and Antigravity: installed version and login, or the
    /// Home Gateway when it serves them. OpenCode: the flags Cassy starts it
    /// with, a model loaded on this machine, and the optional DeepSeek login.
    ///
    /// Cassy's MCP registration is checked for Codex only. Harnesses this launch
    /// would not use are listed but cannot fail the report.
    Doctor {
        /// Also retire an `extensions.worktreeConfig` an older Cassy build
        /// enabled, when every checkout keeps its hooks path without it.
        #[arg(long)]
        fix: bool,
    },

    /// Run the bounded unified factory readiness report without spawning workers
    Preflight {
        /// Explicit Cassy root (.cas directory)
        #[arg(long)]
        cas_root: Option<std::path::PathBuf>,
    },

    /// Inspect or clean factory-owned state using the MCP GC handlers.
    Gc {
        #[command(subcommand)]
        command: FactoryGcCommands,
    },

    /// Run as a factory daemon (internal use)
    #[command(hide = true)]
    Daemon(DaemonArgs),

    /// Check if worktree is behind its sync target (used as SessionStart hook)
    CheckStaleness {
        /// Target branch to check against (auto-detected if not specified)
        #[arg(long, short = 'b')]
        branch: Option<String>,

        /// Fetch from remote before checking
        #[arg(long)]
        fetch: bool,
    },

    /// Sync worktree to its sync target (fetches when target is remote-tracking)
    Sync {
        /// Target branch to sync to (auto-detected if not specified)
        #[arg(long, short = 'b')]
        branch: Option<String>,
    },

    /// List known sessions (JSON-friendly; prefer `cas list --json`)
    Sessions {
        /// Only show sessions that can currently be attached to
        #[arg(long)]
        attachable_only: bool,
    },

    /// Show agent status for a session (reads Cassy AgentStore; does not attach)
    Agents {
        /// Session name (default: most recent attachable session for this project)
        #[arg(long)]
        session: Option<String>,

        /// Project directory to scope session discovery (default: current directory)
        #[arg(long)]
        project_dir: Option<std::path::PathBuf>,

        /// Include all active agents in the project store (not just this session's agents)
        #[arg(long)]
        all: bool,

        /// Explicit Cassy root (.cas directory) to use instead of resolving from project_dir/session metadata
        #[arg(long)]
        cas_root: Option<std::path::PathBuf>,
    },

    /// Show recent activity events for a session (reads Cassy EventStore)
    Activity {
        /// Session name (default: most recent attachable session for this project)
        #[arg(long)]
        session: Option<String>,

        /// Project directory to scope session discovery (default: current directory)
        #[arg(long)]
        project_dir: Option<std::path::PathBuf>,

        /// Include all recent events in the project store (not just this session's agents)
        #[arg(long)]
        all: bool,

        /// Max events to return
        #[arg(long, default_value = "50")]
        limit: usize,

        /// Explicit Cassy root (.cas directory) to use instead of resolving from project_dir/session metadata
        #[arg(long)]
        cas_root: Option<std::path::PathBuf>,
    },

    /// Local worker execution evidence (same source as MCP worker_status)
    WorkerStatus {
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        cas_root: Option<std::path::PathBuf>,
        /// One liveness line per worker
        #[arg(long)]
        summary: bool,
    },

    /// Aggregated status snapshot for a session (ideal for external tools)
    Status {
        /// Session name (default: most recent attachable session for this project)
        #[arg(long)]
        session: Option<String>,

        /// Project directory to scope session discovery (default: current directory)
        #[arg(long)]
        project_dir: Option<std::path::PathBuf>,

        /// Max activity events to return
        #[arg(long, default_value = "20")]
        activity_limit: usize,

        /// Explicit Cassy root (.cas directory) to use instead of resolving from project_dir/session metadata
        #[arg(long)]
        cas_root: Option<std::path::PathBuf>,
    },

    /// List valid messaging targets for a session (supervisor/workers/all_workers)
    Targets {
        /// Session name (default: most recent attachable session for this project)
        #[arg(long)]
        session: Option<String>,

        /// Project directory to scope session discovery (default: current directory)
        #[arg(long)]
        project_dir: Option<std::path::PathBuf>,
    },

    /// Inject a message into supervisor/workers via the prompt queue (no PTY attach)
    Message(MessageArgs),

    /// Run the isolated supervisor/worker communication conformance probe
    /// Launched-agent skill + instruction parity conformance gate (cas-bd9d):
    /// emit a machine-readable 5×2 (Claude/Codex/Grok/OpenCode/agy × supervisor/worker) report
    /// proving required skills/agents, effective role clauses, and tool prefix
    /// from the real launch configuration. Non-zero exit if any cell fails.
    Parity {
        /// Optional path to also write the per-cell report as JSONL.
        #[arg(long)]
        jsonl: Option<std::path::PathBuf>,
    },

    ProbeComm(ProbeCommArgs),

    /// Classify a worker as alive / wedged / approval-hung / starved / dead (cas-4513).
    ///
    /// Exit codes (differentiated so supervisor scripts can branch without
    /// parsing stdout): 0=alive, 1=wedged, 2=starved, 3=dead, 5=approval-hung.
    IsWedged {
        /// Worker name (as shown in `cas factory agents`)
        worker: String,

        /// Emit structured JSON instead of the human-readable block
        #[arg(long)]
        json: bool,

        /// Explicit Cassy root (.cas directory) to use instead of the default
        #[arg(long)]
        cas_root: Option<std::path::PathBuf>,
    },

    /// Approve a worker's permission request that Claude Code parked for a
    /// team lead (cas-4143). Answers the oldest unread request from the
    /// worker, or the one named by `--request`.
    Approve {
        /// Worker name
        worker: String,

        /// Permission request id (perm-…) from the worker_approval_pending wake
        #[arg(long)]
        request: Option<String>,

        /// Explicit Cassy root
        #[arg(long)]
        cas_root: Option<std::path::PathBuf>,
    },

    /// Deny a worker's permission request that Claude Code parked for a team
    /// lead (cas-4143). The reason reaches the worker as the tool error.
    Deny {
        /// Worker name
        worker: String,

        /// Permission request id (perm-…) from the worker_approval_pending wake
        #[arg(long)]
        request: Option<String>,

        /// Why the call is denied (shown to the worker)
        #[arg(long)]
        reason: Option<String>,

        /// Explicit Cassy root
        #[arg(long)]
        cas_root: Option<std::path::PathBuf>,
    },

    /// Print the tail of a worker's transcript
    ///
    /// Claude, Codex, Grok and Antigravity workers: the transcript file's own
    /// lines. OpenCode workers: the end of the conversation, exported as text. A
    /// worker that failed to boot: its boot output.
    Debug {
        /// Worker name
        worker: String,

        /// Number of trailing lines to print
        #[arg(long, default_value = "20")]
        tail: usize,

        /// Explicit Cassy root
        #[arg(long)]
        cas_root: Option<std::path::PathBuf>,
    },

    /// SIGKILL a wedged worker and reset its tasks (cas-4513).
    ///
    /// SIGTERM is observed to not exit cleanly on the Bun-wedged Claude Code
    /// process, so this verb uses SIGKILL. Idempotent — an already-dead
    /// worker still runs the task-reset cleanup.
    ///
    /// By default refuses to SIGKILL a PID whose `/proc/<pid>/stat`
    /// starttime fingerprint does not match what was recorded at
    /// agent registration (= PID was recycled; killing would hit an
    /// unrelated process). Pass `--force` to override — only use that
    /// on legacy agents predating the fingerprint (cas-ea46) or when
    /// you've independently verified the PID is still the worker.
    Kill {
        /// Worker name
        worker: String,

        /// Override the PID-recycling fingerprint guard. Prints a
        /// warning in the summary when exercised.
        #[arg(long)]
        force: bool,

        /// Explicit Cassy root
        #[arg(long)]
        cas_root: Option<std::path::PathBuf>,
    },
}

// The widest subcommands keep their options in their own `Args` structs. Inline,
// every option's builder shares `FactoryCommands::augment_subcommands`' frame,
// which reached 1.2 MB unoptimized and overflowed 2 MiB threads in the hook classifier.
#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct DaemonArgs {
    /// Session name
    #[arg(long)]
    pub session: String,

    /// Working directory
    #[arg(long)]
    pub cwd: std::path::PathBuf,

    /// Number of workers
    #[arg(long, default_value = "0")]
    pub workers: u8,

    /// Disable worktree-based worker isolation
    #[arg(long)]
    pub no_worktrees: bool,

    /// Custom directory for worker worktrees
    #[arg(long)]
    pub worktree_root: Option<std::path::PathBuf>,

    /// Enable notifications
    #[arg(long)]
    pub notify: bool,

    /// Supervisor CLI to use (claude, codex, grok, opencode or agy)
    #[arg(long)]
    pub supervisor_cli: Option<String>,

    /// Worker CLI to use (claude, codex, grok, opencode or agy)
    #[arg(long)]
    pub worker_cli: Option<String>,

    /// Use tabbed worker view
    #[arg(long)]
    pub tabbed: bool,

    /// Record terminal sessions
    #[arg(long)]
    pub record: bool,

    /// Run in foreground
    #[arg(long)]
    pub foreground: bool,

    /// Accepted for old scripts; the cloud stream it turned off is gone.
    #[arg(long, hide = true)]
    pub no_phone_home: bool,

    /// Stream boot initialization progress via socket before attach (internal use)
    #[arg(long, hide = true)]
    pub boot_progress: bool,

    /// Explicit supervisor name (internal use)
    #[arg(long, hide = true)]
    pub supervisor_name: Option<String>,

    /// Explicit worker names (internal use, repeat per worker)
    #[arg(long = "worker-name", hide = true)]
    pub worker_names: Vec<String>,

    /// Per-worker spec JSON overrides (internal use, repeat per worker)
    #[arg(long = "worker-spec-json", hide = true)]
    pub worker_spec_jsons: Vec<String>,

    /// Supervisor spec JSON override (internal use, singular)
    #[arg(long = "supervisor-spec-json", hide = true)]
    pub supervisor_spec_json: Option<String>,
}

#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct MessageArgs {
    /// Session name (default: most recent attachable session for this project)
    #[arg(long)]
    pub session: Option<String>,

    /// Project directory to scope session discovery (default: current directory)
    #[arg(long)]
    pub project_dir: Option<std::path::PathBuf>,

    /// Target: supervisor | all_workers | <worker-name>
    #[arg(long)]
    pub target: String,

    /// Message text to enqueue
    #[arg(long)]
    pub message: String,

    /// Commander operator turn kind (requires --target operator)
    #[arg(long, value_parser = ["answer", "status", "receipt", "ask", "blocker"])]
    pub kind: Option<String>,

    /// Quick-reply label for --kind ask (repeat for each choice)
    #[arg(long = "option", requires = "kind")]
    pub options: Vec<String>,

    /// Source label for attribution in wrapped message (default: openclaw)
    #[arg(long, default_value = "openclaw")]
    pub from: String,

    /// Enqueue the raw message without wrapping in an XML `<message>` tag
    #[arg(long)]
    pub no_wrap: bool,

    /// Report whether a transport event is observed before the timeout
    #[arg(long)]
    pub wait_ack: bool,

    /// Timeout in milliseconds for --wait-ack
    #[arg(long, default_value = "5000")]
    pub timeout_ms: u64,

    /// Explicit Cassy root (.cas directory) to use instead of resolving from project_dir/session metadata
    #[arg(long)]
    pub cas_root: Option<std::path::PathBuf>,
}

#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct ProbeCommArgs {
    /// JSONL output path for per-scenario stage evidence
    #[arg(long)]
    pub jsonl: std::path::PathBuf,

    /// Disposable Cassy root to use for the probe; defaults to a temp root
    #[arg(long)]
    pub cas_root: Option<std::path::PathBuf>,

    /// Recorded harness artifact root for Claude/Codex/Grok/OpenCode adapters
    #[arg(long)]
    pub artifact_root: Option<std::path::PathBuf>,

    /// Explicitly permit using the active parent Cassy root
    #[arg(long)]
    pub allow_active_cas_root: bool,

    /// Probe adapter. Unit 6 ships only the deterministic fake adapter.
    #[arg(long, value_enum, default_value = "fake")]
    pub adapter: probe_comm::ProbeAdapterKind,

    /// Legacy per-sample delivery threshold in milliseconds (hidden; use aggregate transport gates)
    #[arg(long, default_value = "2000", hide = true)]
    pub delivery_slo_ms: u64,

    /// Legacy fake-runner selection threshold in milliseconds
    #[arg(long, default_value = "250", hide = true)]
    pub selection_slo_ms: u64,

    /// Normal transport p95 SLO threshold in milliseconds (epic contract: <=2000ms)
    #[arg(long, default_value = "2000")]
    pub normal_transport_p95_slo_ms: u64,

    /// Normal transport max SLO threshold in milliseconds (epic contract: <=10000ms)
    #[arg(long, default_value = "10000")]
    pub normal_transport_max_slo_ms: u64,

    /// Urgent transport p95 SLO threshold in milliseconds (epic contract: <=2000ms)
    #[arg(long, default_value = "2000")]
    pub urgent_transport_p95_slo_ms: u64,

    /// Urgent transport max SLO threshold in milliseconds (epic contract: <=5000ms)
    #[arg(long, default_value = "5000")]
    pub urgent_transport_max_slo_ms: u64,

    /// Worker wake p95 SLO threshold in milliseconds (epic contract: <=5000ms)
    #[arg(long, default_value = "5000")]
    pub wake_p95_slo_ms: u64,

    /// Visible reaction p95 SLO threshold in milliseconds when observable (epic contract: <=15000ms)
    #[arg(long, default_value = "15000")]
    pub reaction_p95_slo_ms: u64,

    /// Inject a transport failure as SCENARIO:MESSAGE_ID
    #[arg(long, value_name = "SCENARIO:MESSAGE_ID")]
    pub inject_transport_failure: Option<String>,

    /// Inject an SLO failure as SCENARIO:MESSAGE_ID:DELIVERED_AFTER_MS
    #[arg(long, value_name = "SCENARIO:MESSAGE_ID:MS")]
    pub inject_slo_failure: Option<String>,
}

/// Factory garbage-collection commands.
#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
#[command(next_line_help = true)]
pub enum FactoryGcCommands {
    /// Show the same factory GC report as the coordination gc_report action.
    Report,
    /// Inspect open files host-wide and reclaim one retired target (macOS only).
    /// Requires terminal confirmation and may cause macOS privacy prompts.
    #[cfg(target_os = "macos")]
    DeepReclaim {
        #[arg(required_unless_present = "target", conflicts_with = "target")]
        worker: Option<String>,
        #[arg(long, value_name = "ABSOLUTE_PATH", required_unless_present = "worker")]
        target: Option<std::path::PathBuf>,
    },
    /// Run the same cleanup as coordination gc_cleanup.
    ///
    /// Each run may mark stale agents and missing worktrees, purge dead agent
    /// records, clear gone or recycled process-group records, and remove stale
    /// skill markers.
    ///
    /// --force also reaps orphan worker process groups and prunes terminal
    /// prompt entries.
    ///
    /// Target-cache reclamation, orphan-process kills, and journey-recording
    /// cleanup require both --force and --no-dry-run.
    ///
    /// Expired host-wide artifacts, retired checkouts and scratch are swept
    /// automatically. --dry-run previews that retention without deleting files.
    Cleanup {
        /// Also reap orphan worker process groups and prune terminal prompts.
        #[arg(long, short = 'f')]
        force: bool,
        /// Preview host retention, cache, orphan-process, and journey cleanup.
        #[arg(long, conflicts_with = "no_dry_run")]
        dry_run: bool,
        /// Authorize cache, orphan-process, and journey cleanup with --force.
        #[arg(long = "no-dry-run", conflicts_with = "dry_run")]
        no_dry_run: bool,
    },
}
