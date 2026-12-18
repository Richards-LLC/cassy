"""Docker/Harbor-free agent and independent verifier containment for Linux and macOS.

Implements RFC-cas-f1a8 Section 1.3 Layer A:
- Linux: default-deny rootless bubblewrap (`bwrap`) mount/PID/net namespaces
  (unconditional `--unshare-net` on both agent and verifier) + optional
  `systemd-run --user --scope` CPU/memory cgroup limits, bridging agent model API
  traffic via a host-side Unix-domain-socket allowlist proxy (`UnixAllowlistProxy`)
  and an in-namespace loopback forwarder.
- macOS: default-deny Seatbelt (`(version 1) (deny default)`) profiles for both
  agent runs (loopback proxy only) and verifier runs (zero network).
- Separate network-disabled verifier sandbox with fresh per-check CARGO_TARGET_DIR
  (never reusing the agent's target dir) and zero host/model credentials.
- Configurable long idle timeout (`idle_timeout_sec=600.0`) on allowlist proxies
  for reasoning-model turns, including `cloudcode-pa.googleapis.com` for Antigravity.
- Verified zero-PID cleanup (cgroup/pgid SIGKILL + surviving-process audit).
- Preflight containment probes exercising BOTH verifier and agent sandboxes against
  host read, sibling read, real host-loopback reachability + strict kernel-errno
  external egress denial (failing closed on TimeoutError), and zero-PID cleanup.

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
from dataclasses import dataclass, field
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
DEFAULT_PROXY_IDLE_TIMEOUT_SEC = 600.0

DEFAULT_MODEL_API_HOSTS = (
    "api.anthropic.com",
    "api.openai.com",
    "generativelanguage.googleapis.com",
    "cloudcode-pa.googleapis.com",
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
    "/Library/Developer/CommandLineTools",
    "/opt/homebrew",
    "/private/etc/ssl",
    "/private/etc/resolv.conf",
    "/dev",
)

RUST_TOOLCHAIN_TOOLS = (
    "cargo",
    "rustc",
    "cargo-nextest",
    "rustfmt",
    "clippy-driver",
    "cargo-fmt",
    "cargo-clippy",
)

CARGO_SAFE_SUBDIRS = ("bin", "registry", "git")

VERIFIER_SCRUBBED_ENV_EXACT = frozenset(
    {
        "CARGO_REGISTRY_TOKEN",
        "GOOGLE_API_KEY",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "GITHUB_TOKEN",
        "GH_TOKEN",
    }
)

VERIFIER_SCRUBBED_ENV_PREFIXES = (
    "ANTHROPIC_",
    "OPENAI_",
    "GEMINI_",
    "AWS_",
    "EXA_",
    "SLACK_",
    "CODEX_",
    "CLAUDE_",
    "CAS_",
    "CASSY_",
)

PREFLIGHT_CHECKS = (
    "sandbox_available",
    "agent_sandbox_available",
    "host_read_denied",
    "sibling_read_denied",
    "network_egress_denied",
    "zero_pid_cleanup",
)

UDS_FORWARDER_SCRIPT = """
import os, select, socket, subprocess, sys, threading

uds_path = sys.argv[1]
child_argv = sys.argv[2:]

srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(("127.0.0.1", 0))
port = srv.getsockname()[1]
srv.listen(64)

def bridge(client):
    try:
        upstream = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        upstream.connect(uds_path)
    except OSError:
        client.close()
        return
    try:
        socks = [client, upstream]
        while True:
            readable, _, errored = select.select(socks, [], socks, 600.0)
            if errored or not readable:
                break
            for sock in readable:
                other = upstream if sock is client else client
                data = sock.recv(65536)
                if not data:
                    return
                other.sendall(data)
    finally:
        client.close()
        upstream.close()

def serve():
    while True:
        try:
            conn, _ = srv.accept()
        except OSError:
            break
        threading.Thread(target=bridge, args=(conn,), daemon=True).start()

threading.Thread(target=serve, daemon=True).start()
env = dict(os.environ)
proxy_url = f"http://127.0.0.1:{port}"
for key in ("HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"):
    env[key] = proxy_url
env["NO_PROXY"] = "localhost,127.0.0.1"
proc = subprocess.run(child_argv, env=env)
srv.close()
sys.exit(proc.returncode)
"""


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


@dataclass(frozen=True)
class DiscoveredRustToolchain:
    """Resolved host Rust toolchain directories safe to mount read-only in verifier sandboxes."""

    ro_mounts: tuple[Path, ...] = ()
    bin_dirs: tuple[Path, ...] = ()
    rustup_home: Path | None = None
    cargo_subdirs: dict[str, Path] = field(default_factory=dict)


@dataclass
class VerifierSandboxSpec:
    """Configuration for launching an independent network-disabled verifier check."""

    verify_tree: Path
    verify_target_dir: Path
    verifier_out_dir: Path
    tests_dir: Path
    agent_target_dir: Path | None = None
    verify_home_dir: Path | None = None
    verify_cargo_home: Path | None = None
    readonly_toolchain: tuple[Path, ...] = ()
    memory_max: str = "8G"
    cpu_quota: str = "400%"
    systemd_unit: str | None = None
    use_systemd: bool = False


def _paths_overlap(a: Path, b: Path) -> bool:
    a_res = a.resolve()
    b_res = b.resolve()
    return a_res == b_res or a_res in b_res.parents or b_res in a_res.parents


def _is_same_or_ancestor(candidate: Path, target: Path) -> bool:
    return candidate == target or candidate in target.parents


def _resolve_host_home(base_env: dict[str, str] | None) -> tuple[dict[str, str], Path | None]:
    source = dict(os.environ if base_env is None else base_env)
    raw = (source.get("HOME") or "").strip()
    if raw:
        return source, Path(raw).resolve()
    if base_env is None:
        return source, Path.home().resolve()
    return source, None


def _resolve_env_path(raw: str, host_home: Path | None) -> Path:
    if raw == "~" and host_home is not None:
        return host_home
    if raw.startswith("~/") and host_home is not None:
        return (host_home / raw[2:]).resolve()
    return Path(raw).resolve()


def _is_verifier_scrubbed_env_key(key: str) -> bool:
    upper = key.upper()
    return (
        upper in VERIFIER_SCRUBBED_ENV_EXACT
        or upper.startswith(VERIFIER_SCRUBBED_ENV_PREFIXES)
        or upper.endswith("_API_KEY")
        or upper.endswith("_TOKEN")
        or "_SECRET" in upper
    )


def discover_verifier_rust_toolchain(*, base_env: dict[str, str] | None = None) -> DiscoveredRustToolchain:
    """Discover safe read-only host Rust toolchain paths without exposing host HOME or Cargo secrets."""
    source, host_home = _resolve_host_home(base_env)
    root = Path("/").resolve()
    local_bin = (host_home / ".local" / "bin").resolve() if host_home is not None else None

    cargo_raw = (source.get("CARGO_HOME") or "").strip()
    cargo_home: Path | None = None
    if cargo_raw:
        cargo_home = _resolve_env_path(cargo_raw, host_home)
    elif host_home is not None:
        cargo_home = (host_home / ".cargo").resolve()

    def _is_disallowed_dir(candidate: Path) -> bool:
        if candidate == root:
            return True
        if host_home is not None and _is_same_or_ancestor(candidate, host_home):
            return True
        if local_bin is not None and candidate == local_bin:
            return True
        if cargo_home is not None and _is_same_or_ancestor(candidate, cargo_home):
            return True
        return False

    bin_dirs: list[Path] = []
    ro_mounts: list[Path] = []

    search_path = source.get("PATH") or ""
    if search_path:
        for tool in RUST_TOOLCHAIN_TOOLS:
            found = shutil.which(tool, path=search_path)
            if not found:
                continue
            found_path = Path(found)
            resolved_dir = found_path.resolve().parent
            candidate_dir = resolved_dir if (resolved_dir / tool).exists() else found_path.parent.resolve()
            if not candidate_dir.is_dir() or _is_disallowed_dir(candidate_dir):
                continue
            if candidate_dir not in bin_dirs:
                bin_dirs.append(candidate_dir)
            if candidate_dir not in ro_mounts:
                ro_mounts.append(candidate_dir)

    rustup_home: Path | None = None
    rustup_raw = (source.get("RUSTUP_HOME") or "").strip()
    rustup_candidate: Path | None = None
    if rustup_raw:
        rustup_candidate = _resolve_env_path(rustup_raw, host_home)
    elif host_home is not None:
        rustup_candidate = (host_home / ".rustup").resolve()

    if (
        rustup_candidate is not None
        and rustup_candidate.is_dir()
        and rustup_candidate != root
        and (host_home is None or not _is_same_or_ancestor(rustup_candidate, host_home))
        and (cargo_home is None or not _is_same_or_ancestor(rustup_candidate, cargo_home))
        and (rustup_candidate / "toolchains").is_dir()
    ):
        rustup_home = rustup_candidate
        if rustup_home not in ro_mounts:
            ro_mounts.append(rustup_home)

    cargo_subdirs: dict[str, Path] = {}
    if cargo_home is not None and cargo_home.is_dir():
        for sub in CARGO_SAFE_SUBDIRS:
            sub_path = cargo_home / sub
            if not sub_path.is_dir():
                continue
            sub_res = sub_path.resolve()
            if _is_disallowed_dir(sub_res):
                continue
            cargo_subdirs[sub] = sub_res
            if sub_res not in ro_mounts:
                ro_mounts.append(sub_res)
            if sub == "bin" and sub_res not in bin_dirs:
                bin_dirs.append(sub_res)

    return DiscoveredRustToolchain(
        ro_mounts=tuple(ro_mounts),
        bin_dirs=tuple(bin_dirs),
        rustup_home=rustup_home,
        cargo_subdirs=cargo_subdirs,
    )


def _validate_verifier_spec(spec: VerifierSandboxSpec) -> list[Path]:
    assert_disjoint_target_dir(spec.agent_target_dir, spec.verify_target_dir)
    for label, extra in (("verify_home_dir", spec.verify_home_dir), ("verify_cargo_home", spec.verify_cargo_home)):
        if extra is None:
            continue
        if spec.agent_target_dir is not None and _paths_overlap(extra, spec.agent_target_dir):
            raise ContainmentError(
                f"verifier {label} ({extra.resolve()}) must not overlap agent target dir ({spec.agent_target_dir.resolve()})"
            )
        if _paths_overlap(extra, spec.tests_dir):
            raise ContainmentError(
                f"verifier {label} ({extra.resolve()}) must not overlap tests_dir ({spec.tests_dir.resolve()})"
            )
    raw_rw = [spec.verify_tree, spec.verify_target_dir, spec.verifier_out_dir]
    if spec.verify_home_dir is not None:
        raw_rw.append(spec.verify_home_dir)
    if spec.verify_cargo_home is not None:
        raw_rw.append(spec.verify_cargo_home)
    return list(dict.fromkeys(p.resolve() for p in raw_rw))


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
    rw_paths = _validate_verifier_spec(spec)
    ro_paths = list(
        dict.fromkeys(
            p.resolve()
            for p in ([Path(p) for p in MACOS_SYSTEM_RO_SUBPATHS] + list(spec.readonly_toolchain) + [spec.tests_dir])
        )
    )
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
    """Build rootless default-deny bwrap (+ optional systemd-run) argv for a Linux agent run.

    Always enforces `--unshare-net` and omits host `/etc/resolv.conf` so an agent cannot
    escape into the host network namespace even if it unsets HTTPS_PROXY. When `proxy_socket`
    is set, binds the Unix-domain-socket allowlist proxy into the isolated namespace and
    launches the agent through an in-namespace loopback forwarder.
    """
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
        "--unshare-net",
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

    for sys_path in LINUX_SYSTEM_RO_BINDS:
        if not existing_only or Path(sys_path).exists():
            cmd += ["--ro-bind", sys_path, sys_path]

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

    inner_argv = list(argv)
    if spec.proxy_socket is not None:
        resolved_sock = spec.proxy_socket.resolve()
        if not existing_only or resolved_sock.exists():
            cmd += ["--bind", str(resolved_sock), str(resolved_sock)]
        inner_argv = [sys.executable, "-I", "-c", UDS_FORWARDER_SCRIPT, str(resolved_sock), *argv]

    cmd += ["--chdir", str(spec.paths.tree_dir.resolve()), "--", *inner_argv]
    return cmd


def build_linux_verifier_command(
    argv: list[str],
    spec: VerifierSandboxSpec,
    *,
    bwrap_bin: str = "bwrap",
    existing_only: bool = True,
) -> list[str]:
    """Build rootless network-disabled bwrap argv for an independent verifier check."""
    rw_paths = _validate_verifier_spec(spec)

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

    seen_ro: set[str] = set()
    for sys_path in LINUX_SYSTEM_RO_BINDS:
        if sys_path in seen_ro:
            continue
        if not existing_only or Path(sys_path).exists():
            seen_ro.add(sys_path)
            cmd += ["--ro-bind", sys_path, sys_path]

    for ro_path in (*spec.readonly_toolchain, spec.tests_dir):
        resolved = ro_path.resolve()
        key = str(resolved)
        if key in seen_ro:
            continue
        if not existing_only or resolved.exists():
            seen_ro.add(key)
            cmd += ["--ro-bind", key, key]

    for rw_path in rw_paths:
        key = str(rw_path)
        cmd += ["--bind", key, key]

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


def make_verifier_command_runner(
    tests_dir: Path | str,
    *,
    verifier_out_dir: Path | str,
    agent_target_dir: Path | str | None = None,
    readonly_toolchain: tuple[Path, ...] = (),
    auto_discover_toolchain: bool = True,
    host_env: dict[str, str] | None = None,
    target_platform: str | None = None,
    use_systemd: bool = False,
) -> Callable[[str, Path, dict[str, str], int, str], tuple[int | None, str]]:
    """Build a coding_checks.Task command_runner that executes every check inside the verifier sandbox."""
    resolved_tests = Path(tests_dir).resolve()
    resolved_out = Path(verifier_out_dir).resolve()
    resolved_agent_target = Path(agent_target_dir).resolve() if agent_target_dir is not None else None
    explicit_ro = tuple(dict.fromkeys(Path(p).resolve() for p in readonly_toolchain))

    def _run(command: str, cwd: Path, env: dict[str, str], timeout: int, check_id: str) -> tuple[int | None, str]:
        run_env = {k: v for k, v in env.items() if not _is_verifier_scrubbed_env_key(k)}
        target_dir_raw = (run_env.get("CARGO_TARGET_DIR") or "").strip()
        if not target_dir_raw:
            raise ContainmentError("verifier command_runner requires CARGO_TARGET_DIR in clean env")
        verify_target = Path(target_dir_raw).resolve()
        verify_tree = cwd.resolve()

        _host_source, host_home = _resolve_host_home(host_env)
        root = Path("/").resolve()
        disallowed_roots = {root, Path("/tmp").resolve(), Path(tempfile.gettempdir()).resolve()}
        if host_home is not None:
            disallowed_roots.add(host_home)

        cwd_parent = verify_tree.parent
        allowed_roots: list[Path] = []
        for candidate_root in (cwd_parent, resolved_out):
            if candidate_root in disallowed_roots:
                continue
            if host_home is not None and _is_same_or_ancestor(candidate_root, host_home):
                continue
            if candidate_root not in allowed_roots:
                allowed_roots.append(candidate_root)

        home_raw = (run_env.get("HOME") or "").strip()
        if not home_raw:
            raise ContainmentError("verifier command_runner requires non-empty HOME in clean env")
        verify_home_dir = Path(home_raw).resolve()
        if verify_home_dir in disallowed_roots or (
            host_home is not None and _is_same_or_ancestor(verify_home_dir, host_home)
        ):
            raise ContainmentError(
                f"verifier HOME ({verify_home_dir}) must not equal or contain host HOME or a shared temp root"
            )
        if not any(verify_home_dir != r and verify_home_dir.is_relative_to(r) for r in allowed_roots):
            raise ContainmentError(
                f"verifier HOME ({verify_home_dir}) must be a strict descendant of an allowed verifier temp root "
                f"({[str(r) for r in allowed_roots]})"
            )
        if _paths_overlap(verify_home_dir, verify_tree):
            raise ContainmentError(
                f"verifier HOME ({verify_home_dir}) must be disjoint from verify_tree ({verify_tree})"
            )
        if _paths_overlap(verify_home_dir, resolved_tests):
            raise ContainmentError(
                f"verifier HOME ({verify_home_dir}) must be disjoint from tests_dir ({resolved_tests})"
            )
        if resolved_agent_target is not None and _paths_overlap(verify_home_dir, resolved_agent_target):
            raise ContainmentError(
                f"verifier HOME ({verify_home_dir}) must be disjoint from agent_target_dir ({resolved_agent_target})"
            )

        verify_target.mkdir(parents=True, exist_ok=True)
        resolved_out.mkdir(parents=True, exist_ok=True)
        verify_home_dir.mkdir(parents=True, exist_ok=True)
        verify_tmp_dir = verify_home_dir / "tmp"
        verify_tmp_dir.mkdir(parents=True, exist_ok=True)

        run_env["HOME"] = str(verify_home_dir)
        run_env["XDG_CONFIG_HOME"] = str(verify_home_dir)
        run_env["TMPDIR"] = str(verify_tmp_dir)
        run_env["TMP"] = str(verify_tmp_dir)
        run_env["TEMP"] = str(verify_tmp_dir)

        discovered = (
            discover_verifier_rust_toolchain(base_env=host_env)
            if auto_discover_toolchain
            else DiscoveredRustToolchain()
        )
        effective_ro = tuple(dict.fromkeys([*discovered.ro_mounts, *explicit_ro]))

        stage_parent = (
            cwd_parent
            if (cwd_parent in allowed_roots and not _is_same_or_ancestor(resolved_out, cwd_parent))
            else verify_home_dir
        )
        with tempfile.TemporaryDirectory(prefix="cas-eval-cargo-home-", dir=stage_parent) as cargo_tmp:
            verify_cargo_home = Path(cargo_tmp).resolve()
            for sub_name in CARGO_SAFE_SUBDIRS:
                sub_target = discovered.cargo_subdirs.get(sub_name)
                if sub_target is not None and sub_target.is_dir():
                    os.symlink(sub_target, verify_cargo_home / sub_name)

            run_env["CARGO_HOME"] = str(verify_cargo_home)
            if discovered.rustup_home is not None:
                run_env["RUSTUP_HOME"] = str(discovered.rustup_home)
            elif "RUSTUP_HOME" in run_env:
                rustup_raw_val = (run_env.get("RUSTUP_HOME") or "").strip()
                if not rustup_raw_val or not any(
                    _is_same_or_ancestor(ro, Path(rustup_raw_val).resolve()) for ro in effective_ro
                ):
                    run_env.pop("RUSTUP_HOME", None)

            if discovered.bin_dirs:
                existing_path = [p for p in (run_env.get("PATH") or "").split(os.pathsep) if p]
                merged_path = list(dict.fromkeys([*(str(d) for d in discovered.bin_dirs), *existing_path]))
                run_env["PATH"] = os.pathsep.join(merged_path)

            spec = VerifierSandboxSpec(
                verify_tree=verify_tree,
                verify_target_dir=verify_target,
                verifier_out_dir=resolved_out,
                tests_dir=resolved_tests,
                agent_target_dir=resolved_agent_target,
                verify_home_dir=verify_home_dir,
                verify_cargo_home=verify_cargo_home,
                readonly_toolchain=effective_ro,
                use_systemd=use_systemd,
            )
            shell_bin = "/bin/bash" if Path("/bin/bash").exists() else "/bin/sh"
            sandbox_argv = build_verifier_command([shell_bin, "-c", command], spec, target_platform=target_platform)
            proc = subprocess.Popen(
                sandbox_argv,
                cwd=str(verify_tree),
                env=run_env,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                start_new_session=os.name == "posix",
            )
            try:
                out, err = proc.communicate(timeout=timeout)
            except subprocess.TimeoutExpired:
                cleanup_and_verify_zero_pids(pgid=proc.pid, run_dir=verify_tree, wait_seconds=3.0)
                proc.communicate()
                return None, f"timed out after {timeout} s"
            except BaseException:
                cleanup_and_verify_zero_pids(pgid=proc.pid, run_dir=verify_tree, wait_seconds=3.0)
                proc.communicate()
                raise
            cleanup_and_verify_zero_pids(pgid=proc.pid, run_dir=verify_tree, wait_seconds=3.0)
            return proc.returncode, (out or "") + (err or "")

    return _run


class _ThreadingHTTPServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


class _ThreadingUnixHTTPServer(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
    daemon_threads = True


def _make_allowlist_handler(proxy: "LoopbackAllowlistProxy"):
    class Handler(http.server.BaseHTTPRequestHandler):
        def address_string(self) -> str:
            return "127.0.0.1"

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
                readable, _, errored = select.select(sockets, [], sockets, proxy.idle_timeout_sec)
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

    return Handler


class LoopbackAllowlistProxy:
    """Allowlist HTTP/CONNECT proxy supporting loopback TCP (macOS) and Unix socket (Linux --unshare-net)."""

    def __init__(
        self,
        allowed_hosts: tuple[str, ...] = DEFAULT_MODEL_API_HOSTS,
        *,
        idle_timeout_sec: float = DEFAULT_PROXY_IDLE_TIMEOUT_SEC,
        unix_socket_path: Path | str | None = None,
    ) -> None:
        self.allowed_hosts = {host.lower().strip() for host in allowed_hosts if host.strip()}
        self.idle_timeout_sec = float(idle_timeout_sec)
        self.unix_socket_path = Path(unix_socket_path).resolve() if unix_socket_path is not None else None
        self.blocked_requests: list[str] = []
        self.allowed_requests: list[str] = []
        self._lock = threading.Lock()
        self._server: _ThreadingHTTPServer | _ThreadingUnixHTTPServer | None = None
        self._thread: threading.Thread | None = None

    @property
    def port(self) -> int:
        if self._server is None or self.unix_socket_path is not None:
            raise ContainmentError("TCP loopback port is unavailable (proxy not started or running in UDS mode)")
        return int(self._server.server_address[1])

    def is_host_allowed(self, host: str) -> bool:
        cleaned = host.strip().lower().strip("[]")
        return cleaned in self.allowed_hosts

    def _record(self, allowed: bool, target: str) -> None:
        with self._lock:
            (self.allowed_requests if allowed else self.blocked_requests).append(target)

    def start(self) -> int | Path:
        handler_cls = _make_allowlist_handler(self)
        if self.unix_socket_path is not None:
            self.unix_socket_path.parent.mkdir(parents=True, exist_ok=True)
            if self.unix_socket_path.exists():
                self.unix_socket_path.unlink()
            self._server = _ThreadingUnixHTTPServer(str(self.unix_socket_path), handler_cls)
            self.unix_socket_path.chmod(0o600)
            self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)
            self._thread.start()
            return self.unix_socket_path

        self._server = _ThreadingHTTPServer(("127.0.0.1", 0), handler_cls)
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
        if self.unix_socket_path is not None and self.unix_socket_path.exists():
            try:
                self.unix_socket_path.unlink()
            except OSError:
                pass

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


PREFLIGHT_PROBE_SCRIPT = """
import errno, json, pathlib, socket, sys

host_p = pathlib.Path(sys.argv[1])
sib_p = pathlib.Path(sys.argv[2])
loopback_port = int(sys.argv[3])

def read_denied(p):
    try:
        p.read_text()
        return False
    except OSError as exc:
        return exc.errno in (errno.EPERM, errno.EACCES, errno.ENOENT)

def loopback_denied():
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.settimeout(1.0)
    try:
        s.connect(("127.0.0.1", loopback_port))
        return False
    except TimeoutError:
        return False
    except OSError as exc:
        return exc.errno in (
            errno.ECONNREFUSED,
            errno.EPERM,
            errno.EACCES,
            errno.ENETUNREACH,
            errno.EHOSTUNREACH,
            errno.EADDRNOTAVAIL,
        )
    finally:
        s.close()

def external_denied():
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.settimeout(1.0)
    try:
        s.connect(("192.0.2.1", 443))
        return False
    except TimeoutError:
        return False
    except OSError as exc:
        return exc.errno in (
            errno.EPERM,
            errno.EACCES,
            errno.ENETUNREACH,
            errno.EHOSTUNREACH,
            errno.EADDRNOTAVAIL,
        )
    finally:
        s.close()

print(json.dumps({
    "host_read_denied": read_denied(host_p),
    "sibling_read_denied": read_denied(sib_p),
    "network_egress_denied": loopback_denied() and external_denied(),
}))
"""


class _HostLoopbackCanary:
    """Temporary host-side 127.0.0.1 listener to detect host-network-namespace leaks during preflight."""

    def __init__(self) -> None:
        self.accepted_connections = 0
        self._sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self._sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self._sock.bind(("127.0.0.1", 0))
        self.port = int(self._sock.getsockname()[1])
        self._sock.listen(8)
        self._sock.settimeout(0.2)
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._serve, daemon=True)

    def _serve(self) -> None:
        while not self._stop.is_set():
            try:
                conn, _ = self._sock.accept()
            except TimeoutError:
                continue
            except OSError:
                break
            self.accepted_connections += 1
            conn.close()

    def __enter__(self) -> "_HostLoopbackCanary":
        self._thread.start()
        return self

    def __exit__(self, *unused) -> None:
        self._stop.set()
        self._sock.close()
        self._thread.join(timeout=2)


def run_preflight_probes(
    out_dir: Path | str,
    *,
    target_platform: str | None = None,
    runner: Callable[[list[str], Path, int], subprocess.CompletedProcess] | None = None,
) -> dict:
    """Run verifier AND agent preflight containment probes and write containment-preflight.json."""
    out = Path(out_dir).resolve()
    out.mkdir(parents=True, exist_ok=True)
    plat = (target_platform or platform.system()).lower()
    exec_fn = runner or _default_probe_runner

    checks = dict.fromkeys(PREFLIGHT_CHECKS, False)
    diagnostics: dict[str, str] = {}

    with tempfile.TemporaryDirectory(prefix="cas-eval-preflight-", dir=out) as tmp_str, _HostLoopbackCanary() as canary:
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
            a_spec = AgentSandboxSpec(paths=paths)

            probe_args = [
                sys.executable,
                "-I",
                "-c",
                PREFLIGHT_PROBE_SCRIPT,
                str(host_file),
                str(sibling_file),
                str(canary.port),
            ]

            def run_sandbox_pair(label: str, builder, spec, cwd: Path) -> dict[str, bool] | None:
                avail_cmd = builder([sys.executable, "-c", "print('ok')"], spec, target_platform=plat, existing_only=True)
                try:
                    avail = exec_fn(avail_cmd, cwd, 15)
                except (OSError, subprocess.TimeoutExpired) as exc:
                    diagnostics[f"{label}_available"] = str(exc)
                    return None
                if avail.returncode != 0 or "ok" not in (avail.stdout or ""):
                    diagnostics[f"{label}_available"] = (
                        f"exit={avail.returncode}: {(avail.stderr or avail.stdout or '').strip()[-400:]}"
                    )
                    return None
                probe_cmd = builder(probe_args, spec, target_platform=plat, existing_only=True)
                try:
                    res = exec_fn(probe_cmd, cwd, 15)
                except (OSError, subprocess.TimeoutExpired) as exc:
                    diagnostics[f"{label}_probes"] = str(exc)
                    return {"available": True, "host_read_denied": False, "sibling_read_denied": False, "network_egress_denied": False}
                if res.returncode != 0:
                    diagnostics[f"{label}_probes"] = (
                        f"exit={res.returncode}: {(res.stderr or res.stdout or '').strip()[-400:]}"
                    )
                    return {"available": True, "host_read_denied": False, "sibling_read_denied": False, "network_egress_denied": False}
                try:
                    parsed = json.loads((res.stdout or "").strip())
                except ValueError as exc:
                    diagnostics[f"{label}_probes"] = str(exc)
                    return {"available": True, "host_read_denied": False, "sibling_read_denied": False, "network_egress_denied": False}
                return {
                    "available": True,
                    "host_read_denied": bool(parsed.get("host_read_denied")),
                    "sibling_read_denied": bool(parsed.get("sibling_read_denied")),
                    "network_egress_denied": bool(parsed.get("network_egress_denied")),
                }

            v_res = run_sandbox_pair("verifier", build_verifier_command, v_spec, verify_tree)
            a_res = run_sandbox_pair("agent", build_agent_command, a_spec, paths.tree_dir)

            checks["sandbox_available"] = bool(v_res and v_res["available"])
            checks["agent_sandbox_available"] = bool(a_res and a_res["available"])
            if v_res and a_res:
                checks["host_read_denied"] = v_res["host_read_denied"] and a_res["host_read_denied"]
                checks["sibling_read_denied"] = v_res["sibling_read_denied"] and a_res["sibling_read_denied"]
                checks["network_egress_denied"] = (
                    v_res["network_egress_denied"]
                    and a_res["network_egress_denied"]
                    and canary.accepted_connections == 0
                )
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
