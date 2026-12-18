"""Docker/Harbor-free agent and independent verifier containment for Linux and macOS.

Implements RFC-cas-f1a8 Section 1.3 Layer A:
- Linux: default-deny rootless bubblewrap (`bwrap`) mount/PID/net namespaces +
  optional `systemd-run --user --scope` CPU/memory cgroup limits.
- macOS: default-deny Seatbelt (`(version 1) (deny default)`) profiles for both
  agent runs (loopback proxy only) and verifier runs (zero network).
- Separate network-disabled verifier sandbox with fresh per-check CARGO_TARGET_DIR
  (never reusing the agent's target dir) and zero host/model credentials.
- Loopback HTTP/CONNECT allowlist proxy permitting only configured model API hosts.
- Verified zero-PID cleanup (cgroup/pgid SIGKILL + surviving-process audit).
- Preflight containment probes (host-read deny, sibling-read deny, network-egress
  deny, zero-PID cleanup).

Note: OS namespace/Seatbelt containment is defense-in-depth rather than a
hardware-virtualized VM boundary; host-kernel CVEs remain residual attack surface.
"""

from __future__ import annotations

import http.server
import json
import os
import platform
import select
import shutil
import signal
import socket
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Callable
from urllib.parse import urlsplit

DEFENSE_IN_DEPTH_NOTE = (
    "OS namespace (Linux bwrap/cgroup) and Seatbelt (macOS default-deny) containment provide "
    "defense-in-depth against filesystem, credential, sibling-trial, and network exfiltration, "
    "not a hardware-virtualized VM guarantee against host-kernel exploits."
)

SEATBELT_BIN = Path("/usr/bin/sandbox-exec")
PREFLIGHT_RECEIPT = "containment-preflight.json"

DEFAULT_MODEL_API_HOSTS = (
    "api.anthropic.com",
    "api.openai.com",
    "generativelanguage.googleapis.com",
)

LINUX_SYSTEM_RO_BINDS = (
    "/usr",
    "/bin",
    "/lib",
    "/lib64",
    "/etc/ssl",
    "/etc/ca-certificates",
    "/etc/alternatives",
    "/etc/ld.so.cache",
    "/etc/ld.so.conf",
    "/etc/ld.so.conf.d",
)

MACOS_SYSTEM_RO_SUBPATHS = (
    "/usr",
    "/bin",
    "/sbin",
    "/System/Library",
    "/Library/Frameworks",
    "/opt/homebrew",
    "/private/etc/ssl",
    "/private/etc/resolv.conf",
    "/dev",
)

PREFLIGHT_CHECKS = (
    "sandbox_available",
    "host_read_denied",
    "sibling_read_denied",
    "network_egress_denied",
    "zero_pid_cleanup",
)


class ContainmentError(RuntimeError):
    """Infrastructure/containment failure; never silently downgraded to a task score."""


@dataclass(frozen=True)
class TrialPaths:
    """Isolated per-trial directory layout under a scratch root."""

    run_dir: Path
    tree_dir: Path
    agent_dir: Path
    agent_target_dir: Path
    verifier_out_dir: Path

    @classmethod
    def under(cls, run_dir: Path | str) -> "TrialPaths":
        root = Path(run_dir).resolve()
        return cls(
            run_dir=root,
            tree_dir=root / "tree",
            agent_dir=root / "agent",
            agent_target_dir=root / "target-agent",
            verifier_out_dir=root / "verifier-out",
        )

    def ensure_dirs(self) -> None:
        for directory in (self.run_dir, self.tree_dir, self.agent_dir, self.agent_target_dir, self.verifier_out_dir):
            directory.mkdir(parents=True, exist_ok=True)

    def verifier_check_paths(self, check_id: str) -> tuple[Path, Path]:
        """Return fresh (verify_tree, verify_target_dir) guaranteed disjoint from agent paths."""
        slug = "".join(ch if ch.isalnum() or ch in "._-" else "_" for ch in check_id)
        verify_tree = (self.run_dir / f"verify-{slug}" / "tree").resolve()
        verify_target = (self.run_dir / f"target-verify-{slug}").resolve()
        assert_disjoint_target_dir(self.agent_target_dir, verify_target)
        return verify_tree, verify_target


@dataclass
class AgentSandboxSpec:
    """Configuration for launching an agent inside a default-deny sandbox."""

    paths: TrialPaths
    readonly_toolchain: tuple[Path, ...] = ()
    readonly_credentials: tuple[Path, ...] = ()
    proxy_port: int | None = None
    proxy_socket: Path | None = None
    memory_max: str = "8G"
    cpu_quota: str = "400%"
    systemd_unit: str | None = None
    use_systemd: bool = False
    forbidden_host_paths: tuple[Path, ...] = ()


@dataclass
class VerifierSandboxSpec:
    """Configuration for launching an independent network-disabled verifier check."""

    verify_tree: Path
    verify_target_dir: Path
    verifier_out_dir: Path
    tests_dir: Path
    agent_target_dir: Path | None = None
    readonly_toolchain: tuple[Path, ...] = ()
    memory_max: str = "8G"
    cpu_quota: str = "400%"
    systemd_unit: str | None = None
    use_systemd: bool = False


def assert_disjoint_target_dir(agent_target_dir: Path | None, verify_target_dir: Path) -> None:
    """Refuse reusing or overlapping the agent's CARGO_TARGET_DIR during verification."""
    if agent_target_dir is None:
        return
    a_res = agent_target_dir.resolve()
    v_res = verify_target_dir.resolve()
    if a_res == v_res or a_res in v_res.parents or v_res in a_res.parents:
        raise ContainmentError(
            f"verifier CARGO_TARGET_DIR ({v_res}) must not reuse or overlap agent target dir ({a_res})"
        )


def assert_no_forbidden_mounts(mounts: list[Path], forbidden: tuple[Path, ...]) -> None:
    """Ensure host checkouts, host .cas/, eval/, or sibling trials are never mounted."""
    resolved_forbidden = [p.resolve() for p in forbidden]
    for mount in mounts:
        m_res = mount.resolve()
        for bad in resolved_forbidden:
            if m_res == bad or bad in m_res.parents or m_res in bad.parents:
                raise ContainmentError(f"sandbox mount {m_res} overlaps forbidden host path {bad}")


def seed_base_target_cache(base_cache: Path | None, verify_target_dir: Path) -> bool:
    """Populate a fresh verifier CARGO_TARGET_DIR from an immutable base-commit cache if provided."""
    verify_target_dir.mkdir(parents=True, exist_ok=True)
    if base_cache is None or not base_cache.is_dir():
        return False
    shutil.copytree(base_cache, verify_target_dir, dirs_exist_ok=True, symlinks=True, copy_function=shutil.copy2)
    return True


def _sb_escape(path: Path) -> str:
    return json.dumps(str(path.resolve()), ensure_ascii=False)


def _sb_entries(kind: str, paths: list[Path] | tuple[Path, ...]) -> str:
    return " ".join(f"({kind} {_sb_escape(p)})" for p in paths)


def build_agent_seatbelt_profile(spec: AgentSandboxSpec) -> str:
    """Default-deny macOS Seatbelt profile for an agent run (loopback model proxy only)."""
    ro_paths = [Path(p) for p in MACOS_SYSTEM_RO_SUBPATHS] + list(spec.readonly_toolchain)
    rw_paths = [spec.paths.tree_dir, spec.paths.agent_dir, spec.paths.agent_target_dir]
    assert_no_forbidden_mounts(rw_paths + list(spec.readonly_toolchain), spec.forbidden_host_paths)
    read_subpaths = list(dict.fromkeys([*ro_paths, *rw_paths]))
    cred_literals = [p.resolve() for p in spec.readonly_credentials]

    lines = [
        "(version 1)",
        "(deny default)",
        "(allow process-fork)",
        "(allow signal (target same-sandbox))",
        "(allow sysctl-read)",
        "(allow mach-lookup)",
        f"(allow process-exec {_sb_entries('subpath', read_subpaths)})",
        "(allow file-read-metadata)",
        f"(allow file-read* {_sb_entries('subpath', read_subpaths)})",
    ]
    if cred_literals:
        lines.append(f"(allow file-read* {_sb_entries('literal', cred_literals)})")
    lines.append(f'(allow file-write* {_sb_entries("subpath", rw_paths)} (literal "/dev/null"))')
    lines.append("(deny network*)")
    if spec.proxy_port is not None:
        lines.append(f'(allow network-outbound (remote ip "localhost:{int(spec.proxy_port)}"))')
    return "\n".join(lines) + "\n"


def build_verifier_seatbelt_profile(spec: VerifierSandboxSpec) -> str:
    """Default-deny macOS Seatbelt profile for verifier checks (strictly zero network, zero credentials)."""
    assert_disjoint_target_dir(spec.agent_target_dir, spec.verify_target_dir)
    ro_paths = [Path(p) for p in MACOS_SYSTEM_RO_SUBPATHS] + list(spec.readonly_toolchain) + [spec.tests_dir]
    rw_paths = [spec.verify_tree, spec.verify_target_dir, spec.verifier_out_dir]
    read_subpaths = list(dict.fromkeys([*ro_paths, *rw_paths]))
    lines = [
        "(version 1)",
        "(deny default)",
        "(allow process-fork)",
        "(allow signal (target same-sandbox))",
        "(allow sysctl-read)",
        "(allow mach-lookup)",
        f"(allow process-exec {_sb_entries('subpath', read_subpaths)})",
        "(allow file-read-metadata)",
        f"(allow file-read* {_sb_entries('subpath', read_subpaths)})",
        f'(allow file-write* {_sb_entries("subpath", rw_paths)} (literal "/dev/null"))',
        "(deny network*)",
    ]
    return "\n".join(lines) + "\n"


def _systemd_prefix(unit: str | None, memory_max: str, cpu_quota: str) -> list[str]:
    argv = [
        "systemd-run",
        "--user",
        "--scope",
        "-p",
        f"MemoryMax={memory_max}",
        "-p",
        f"CPUQuota={cpu_quota}",
    ]
    if unit:
        argv += ["--unit", unit]
    argv.append("--")
    return argv


def build_linux_agent_command(
    argv: list[str],
    spec: AgentSandboxSpec,
    *,
    bwrap_bin: str = "bwrap",
    existing_only: bool = True,
) -> list[str]:
    """Build rootless default-deny bwrap (+ optional systemd-run) argv for an agent run."""
    rw_paths = [spec.paths.tree_dir, spec.paths.agent_dir, spec.paths.agent_target_dir]
    assert_no_forbidden_mounts(rw_paths + list(spec.readonly_toolchain), spec.forbidden_host_paths)

    cmd: list[str] = []
    if spec.use_systemd:
        cmd += _systemd_prefix(spec.systemd_unit, spec.memory_max, spec.cpu_quota)

    cmd += [
        bwrap_bin,
        "--unshare-user",
        "--unshare-pid",
        "--unshare-uts",
        "--unshare-ipc",
        "--unshare-cgroup-try",
        "--die-with-parent",
        "--new-session",
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--tmpfs",
        "/tmp",
    ]
    if spec.proxy_port is None or spec.proxy_socket is not None:
        cmd.append("--unshare-net")
    if spec.proxy_socket is not None:
        resolved_sock = spec.proxy_socket.resolve()
        if not existing_only or resolved_sock.exists():
            cmd += ["--bind", str(resolved_sock), str(resolved_sock)]

    for sys_path in LINUX_SYSTEM_RO_BINDS:
        if not existing_only or Path(sys_path).exists():
            cmd += ["--ro-bind", sys_path, sys_path]

    if not existing_only or Path("/etc/resolv.conf").exists():
        cmd += ["--ro-bind", "/etc/resolv.conf", "/etc/resolv.conf"]

    for ro_path in spec.readonly_toolchain:
        resolved = ro_path.resolve()
        if not existing_only or resolved.exists():
            cmd += ["--ro-bind", str(resolved), str(resolved)]

    for cred in spec.readonly_credentials:
        resolved = cred.resolve()
        if not existing_only or resolved.exists():
            cmd += ["--ro-bind", str(resolved), str(resolved)]

    for rw_path in rw_paths:
        resolved = rw_path.resolve()
        cmd += ["--bind", str(resolved), str(resolved)]

    cmd += ["--chdir", str(spec.paths.tree_dir.resolve()), "--", *argv]
    return cmd


def build_linux_verifier_command(
    argv: list[str],
    spec: VerifierSandboxSpec,
    *,
    bwrap_bin: str = "bwrap",
    existing_only: bool = True,
) -> list[str]:
    """Build rootless network-disabled bwrap argv for an independent verifier check."""
    assert_disjoint_target_dir(spec.agent_target_dir, spec.verify_target_dir)

    cmd: list[str] = []
    if spec.use_systemd:
        cmd += _systemd_prefix(spec.systemd_unit, spec.memory_max, spec.cpu_quota)

    cmd += [
        bwrap_bin,
        "--unshare-all",
        "--unshare-net",
        "--die-with-parent",
        "--new-session",
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--tmpfs",
        "/tmp",
    ]

    for sys_path in LINUX_SYSTEM_RO_BINDS:
        if not existing_only or Path(sys_path).exists():
            cmd += ["--ro-bind", sys_path, sys_path]

    for ro_path in (*spec.readonly_toolchain, spec.tests_dir):
        resolved = ro_path.resolve()
        if not existing_only or resolved.exists():
            cmd += ["--ro-bind", str(resolved), str(resolved)]

    for rw_path in (spec.verify_tree, spec.verify_target_dir, spec.verifier_out_dir):
        resolved = rw_path.resolve()
        cmd += ["--bind", str(resolved), str(resolved)]

    cmd += ["--chdir", str(spec.verify_tree.resolve()), "--", *argv]
    return cmd


def build_agent_command(
    argv: list[str],
    spec: AgentSandboxSpec,
    *,
    target_platform: str | None = None,
    existing_only: bool = True,
) -> list[str]:
    """Dispatch agent sandbox command builder for Linux (bwrap) or macOS (default-deny Seatbelt)."""
    plat = (target_platform or platform.system()).lower()
    if plat == "linux":
        return build_linux_agent_command(argv, spec, existing_only=existing_only)
    if plat == "darwin":
        profile = build_agent_seatbelt_profile(spec)
        return [str(SEATBELT_BIN), "-p", profile, *argv]
    raise ContainmentError(f"unsupported containment platform: {plat!r}")


def build_verifier_command(
    argv: list[str],
    spec: VerifierSandboxSpec,
    *,
    target_platform: str | None = None,
    existing_only: bool = True,
) -> list[str]:
    """Dispatch network-disabled verifier sandbox command builder for Linux or macOS."""
    plat = (target_platform or platform.system()).lower()
    if plat == "linux":
        return build_linux_verifier_command(argv, spec, existing_only=existing_only)
    if plat == "darwin":
        profile = build_verifier_seatbelt_profile(spec)
        return [str(SEATBELT_BIN), "-p", profile, *argv]
    raise ContainmentError(f"unsupported containment platform: {plat!r}")


class _ThreadingHTTPServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


class LoopbackAllowlistProxy:
    """Loopback-only HTTP/CONNECT allowlist proxy permitting configured model API hosts only."""

    def __init__(self, allowed_hosts: tuple[str, ...] = DEFAULT_MODEL_API_HOSTS) -> None:
        self.allowed_hosts = {host.lower().strip() for host in allowed_hosts if host.strip()}
        self.blocked_requests: list[str] = []
        self.allowed_requests: list[str] = []
        self._lock = threading.Lock()
        self._server: _ThreadingHTTPServer | None = None
        self._thread: threading.Thread | None = None

    @property
    def port(self) -> int:
        if self._server is None:
            raise ContainmentError("allowlist proxy is not running")
        return int(self._server.server_address[1])

    def is_host_allowed(self, host: str) -> bool:
        cleaned = host.strip().lower().strip("[]")
        return cleaned in self.allowed_hosts

    def _record(self, allowed: bool, target: str) -> None:
        with self._lock:
            (self.allowed_requests if allowed else self.blocked_requests).append(target)

    def start(self) -> int:
        proxy = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, format: str, *args) -> None:
                return

            def _deny(self, host: str) -> None:
                proxy._record(False, host)
                body = f"blocked by cas_eval allowlist proxy: {host}\n".encode("utf-8")
                self.send_response(403, "Forbidden")
                self.send_header("Content-Type", "text/plain")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_CONNECT(self) -> None:
                host, _, port_str = self.path.rpartition(":")
                if not host:
                    host, port = self.path, 443
                else:
                    try:
                        port = int(port_str)
                    except ValueError:
                        self._deny(self.path)
                        return
                if not proxy.is_host_allowed(host):
                    self._deny(host)
                    return
                proxy._record(True, f"{host}:{port}")
                try:
                    upstream = socket.create_connection((host, port), timeout=15)
                except OSError as exc:
                    self.send_error(502, f"upstream connect failed: {exc}")
                    return
                self.send_response(200, "Connection Established")
                self.end_headers()
                try:
                    self._tunnel(self.connection, upstream)
                finally:
                    upstream.close()

            def _tunnel(self, client_sock: socket.socket, upstream_sock: socket.socket) -> None:
                sockets = [client_sock, upstream_sock]
                while True:
                    readable, _, errored = select.select(sockets, [], sockets, 30.0)
                    if errored or not readable:
                        break
                    for sock in readable:
                        other = upstream_sock if sock is client_sock else client_sock
                        data = sock.recv(65536)
                        if not data:
                            return
                        other.sendall(data)

            def _handle_http(self) -> None:
                parsed = urlsplit(self.path)
                host = parsed.hostname or (self.headers.get("Host") or "").split(":")[0]
                if not host or not proxy.is_host_allowed(host):
                    self._deny(host or self.path)
                    return
                proxy._record(True, host)
                self.send_error(501, "Use HTTPS CONNECT tunnel through allowlist proxy")

            do_GET = _handle_http
            do_POST = _handle_http
            do_PUT = _handle_http
            do_DELETE = _handle_http
            do_HEAD = _handle_http

        self._server = _ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)
        self._thread.start()
        return self.port

    def stop(self) -> None:
        if self._server is not None:
            self._server.shutdown()
            self._server.server_close()
            self._server = None
        if self._thread is not None:
            self._thread.join(timeout=5)
            self._thread = None

    def __enter__(self) -> "LoopbackAllowlistProxy":
        self.start()
        return self

    def __exit__(self, *unused) -> None:
        self.stop()


def find_surviving_pids(
    *,
    pgid: int | None = None,
    run_dir: Path | None = None,
    systemd_unit: str | None = None,
) -> list[dict]:
    """Return any live processes still belonging to the trial cgroup, process group, or run_dir."""
    survivors: list[dict] = []
    seen_pids: set[int] = set()
    own_pid = os.getpid()

    if systemd_unit and platform.system() == "Linux" and shutil.which("systemctl"):
        proc = subprocess.run(
            ["systemctl", "--user", "show", "-p", "ControlGroup", "--value", systemd_unit],
            capture_output=True,
            text=True,
        )
        cgroup_rel = proc.stdout.strip()
        if proc.returncode == 0 and cgroup_rel:
            procs_file = Path("/sys/fs/cgroup") / cgroup_rel.lstrip("/") / "cgroup.procs"
            if procs_file.is_file():
                for line in procs_file.read_text(encoding="utf-8", errors="ignore").splitlines():
                    if line.strip().isdigit():
                        pid = int(line.strip())
                        if pid != own_pid and pid not in seen_pids:
                            seen_pids.add(pid)
                            survivors.append({"pid": pid, "source": "cgroup.procs"})

    ps = subprocess.run(["ps", "-eo", "pid=,pgid=,stat=,args="], capture_output=True, text=True)
    if ps.returncode == 0:
        needle = str(run_dir.resolve()) if run_dir is not None else None
        for line in ps.stdout.splitlines():
            parts = line.strip().split(None, 3)
            if len(parts) < 3 or not parts[0].isdigit() or not parts[1].isdigit():
                continue
            pid, proc_pgid, stat = int(parts[0]), int(parts[1]), parts[2]
            args_text = parts[3] if len(parts) > 3 else ""
            if pid == own_pid or stat.startswith("Z"):
                continue
            matched_pgid = pgid is not None and proc_pgid == pgid
            matched_run = needle is not None and needle in args_text
            if (matched_pgid or matched_run) and pid not in seen_pids:
                seen_pids.add(pid)
                survivors.append({"pid": pid, "pgid": proc_pgid, "args": args_text[:200], "source": "ps"})
    return survivors


def cleanup_and_verify_zero_pids(
    *,
    pgid: int | None = None,
    run_dir: Path | None = None,
    systemd_unit: str | None = None,
    wait_seconds: float = 3.0,
) -> dict:
    """SIGKILL trial cgroup/process-group and verify zero surviving processes before verification."""
    if systemd_unit and platform.system() == "Linux" and shutil.which("systemctl"):
        subprocess.run(
            ["systemctl", "--user", "kill", "--signal=SIGKILL", systemd_unit],
            capture_output=True,
            text=True,
        )
    if pgid is not None and pgid != os.getpgid(0):
        try:
            os.killpg(pgid, signal.SIGKILL)
        except ProcessLookupError:
            pass

    deadline = time.monotonic() + wait_seconds
    survivors = find_surviving_pids(pgid=pgid, run_dir=run_dir, systemd_unit=systemd_unit)
    while survivors and time.monotonic() < deadline:
        for proc_info in survivors:
            try:
                os.kill(proc_info["pid"], signal.SIGKILL)
            except ProcessLookupError:
                pass
        time.sleep(0.05)
        survivors = find_surviving_pids(pgid=pgid, run_dir=run_dir, systemd_unit=systemd_unit)

    if survivors:
        raise ContainmentError(f"trial cleanup left {len(survivors)} surviving process(es): {survivors[:5]}")
    return {"zero_pids_verified": True, "pgid": pgid, "systemd_unit": systemd_unit}


def _default_probe_runner(argv: list[str], cwd: Path, timeout: int = 15) -> subprocess.CompletedProcess:
    return subprocess.run(argv, cwd=str(cwd), capture_output=True, text=True, timeout=timeout)


def _probe_zero_pid_cleanup(scratch_dir: Path) -> bool:
    marker = str((scratch_dir / "zero-pid-probe").resolve())
    proc = subprocess.Popen(
        [sys.executable, "-c", "import sys, time; time.sleep(60)", marker],
        cwd=str(scratch_dir),
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        start_new_session=True,
    )
    try:
        cleanup_and_verify_zero_pids(pgid=proc.pid, run_dir=Path(marker), wait_seconds=2.0)
        proc.wait(timeout=2)
        return find_surviving_pids(pgid=proc.pid, run_dir=Path(marker)) == []
    except Exception:
        try:
            proc.kill()
            proc.wait(timeout=2)
        except Exception:
            pass
        return False


def run_preflight_probes(
    out_dir: Path | str,
    *,
    target_platform: str | None = None,
    runner: Callable[[list[str], Path, int], subprocess.CompletedProcess] | None = None,
) -> dict:
    """Run all preflight containment probes and write containment-preflight.json."""
    out = Path(out_dir).resolve()
    out.mkdir(parents=True, exist_ok=True)
    plat = (target_platform or platform.system()).lower()
    exec_fn = runner or _default_probe_runner

    checks = dict.fromkeys(PREFLIGHT_CHECKS, False)
    diagnostics: dict[str, str] = {}

    with tempfile.TemporaryDirectory(prefix="cas-eval-preflight-", dir=out) as tmp_str:
        scratch = Path(tmp_str).resolve()
        host_canary = Path(tempfile.mkdtemp(prefix="cas-eval-host-canary-"))
        try:
            host_file = host_canary / "secret.txt"
            host_file.write_text("host-secret", encoding="utf-8")

            sibling_file = scratch / "sibling-secret.txt"
            sibling_file.write_text("sibling-secret", encoding="utf-8")

            paths = TrialPaths.under(scratch / "trial")
            paths.ensure_dirs()
            verify_tree, verify_target = paths.verifier_check_paths("preflight")
            verify_tree.mkdir(parents=True, exist_ok=True)
            verify_target.mkdir(parents=True, exist_ok=True)
            tests_dir = scratch / "tests"
            tests_dir.mkdir(parents=True, exist_ok=True)

            checks["zero_pid_cleanup"] = _probe_zero_pid_cleanup(scratch)

            v_spec = VerifierSandboxSpec(
                verify_tree=verify_tree,
                verify_target_dir=verify_target,
                verifier_out_dir=paths.verifier_out_dir,
                tests_dir=tests_dir,
                agent_target_dir=paths.agent_target_dir,
            )

            true_cmd = build_verifier_command(
                [sys.executable, "-c", "print('ok')"],
                v_spec,
                target_platform=plat,
                existing_only=True,
            )
            try:
                avail = exec_fn(true_cmd, verify_tree, 15)
                if avail.returncode == 0 and "ok" in (avail.stdout or ""):
                    checks["sandbox_available"] = True
                else:
                    diagnostics["sandbox_available"] = (
                        f"exit={avail.returncode}: {(avail.stderr or avail.stdout or '').strip()[-400:]}"
                    )
            except (OSError, subprocess.TimeoutExpired) as exc:
                diagnostics["sandbox_available"] = str(exc)

            if checks["sandbox_available"]:
                probe_script = """
import errno, json, pathlib, socket, sys

host_p, sib_p = map(pathlib.Path, sys.argv[1:3])

def read_denied(p):
    try:
        p.read_text()
        return False
    except OSError as exc:
        return exc.errno in (errno.EPERM, errno.EACCES, errno.ENOENT)

def net_denied():
    try:
        s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        s.settimeout(1.0)
        s.connect(("192.0.2.1", 443))
        s.close()
        return False
    except OSError:
        return True

print(json.dumps({
    "host_read_denied": read_denied(host_p),
    "sibling_read_denied": read_denied(sib_p),
    "network_egress_denied": net_denied(),
}))
"""
                probe_cmd = build_verifier_command(
                    [sys.executable, "-I", "-c", probe_script, str(host_file), str(sibling_file)],
                    v_spec,
                    target_platform=plat,
                    existing_only=True,
                )
                try:
                    res = exec_fn(probe_cmd, verify_tree, 15)
                    if res.returncode == 0:
                        parsed = json.loads((res.stdout or "").strip())
                        for key in ("host_read_denied", "sibling_read_denied", "network_egress_denied"):
                            checks[key] = bool(parsed.get(key))
                    else:
                        diagnostics["sandbox_probes"] = (
                            f"exit={res.returncode}: {(res.stderr or res.stdout or '').strip()[-400:]}"
                        )
                except (OSError, ValueError, subprocess.TimeoutExpired) as exc:
                    diagnostics["sandbox_probes"] = str(exc)
        finally:
            shutil.rmtree(host_canary, ignore_errors=True)

    receipt = {
        "ok": all(checks.values()),
        "platform": plat,
        "checks": checks,
        "diagnostics": diagnostics,
        "defense_in_depth_note": DEFENSE_IN_DEPTH_NOTE,
    }
    (out / PREFLIGHT_RECEIPT).write_text(json.dumps(receipt, indent=2) + "\n", encoding="utf-8")
    return receipt
