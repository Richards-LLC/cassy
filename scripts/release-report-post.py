#!/usr/bin/env python3
"""Post a release report without routing report bytes through an agent context.

The release train passes paths and thread identifiers to this adapter.  The
adapter reads the files locally, speaks the authenticated Violet MCP HTTP
endpoint, and writes the receipt only after both posts have returned usable
receipts.  Credentials are resolved from the environment or the standard
0600 credentials file without sourcing or printing that file.
"""

from __future__ import annotations

import base64
import binascii
from datetime import datetime, timezone
import hashlib
import http.client
import ipaddress
import json
import os
import re
import shlex
import subprocess
import sys
import tempfile
import tomllib
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any, NoReturn


COMPATIBILITY = json.loads((Path(__file__).resolve().parents[1] / "crates/cas-types/src/violet-compatibility.json").read_text(encoding="utf-8"))
DEFAULT_MCP_URL = COMPATIBILITY["hub_url"]
LEGACY_TOKEN_PREFIX = COMPATIBILITY["legacy_token_prefix"]
LEGACY_BYPASS_ENV = COMPATIBILITY["legacy_bypass_env"]
LEGACY_TOKEN_SELECTOR_ENV = COMPATIBILITY["legacy_token_selector_env"]
LEGACY_TRAIN_SELECTOR_ENV = COMPATIBILITY["legacy_train_selector_env"]
TOKEN_SELECTOR_ENV_NAMES = (
    "VIOLET_SLACK_TOKEN_ENV",
    "CAS_RELEASE_TRAIN_VIOLET_TOKEN_ENV",
    LEGACY_TRAIN_SELECTOR_ENV,
    LEGACY_TOKEN_SELECTOR_ENV,
)
DEFAULT_CHANNEL = "cassy-internal"
DEFAULT_REPO = "Richards-LLC/cassy"
MCP_PROTOCOL_VERSION = "2025-06-18"
MAX_REMOTE_PDF_BYTES = 32 * 1024 * 1024
MAX_HUB_FILE_BYTES = 4 * 1024 * 1024
# The largest file Violet accepts through `violet_post kind=file` (GH #908).
# Larger uploads fail at the hub with HTTP 413 or `file_too_large`, so a
# report over this is refused before any network call. Raise it with
# CAS_RELEASE_TRAIN_REPORT_MAX_UPLOAD_BYTES only if the hub's limit changes.
MAX_HUB_UPLOAD_BYTES = 1024 * 1024
SLACK_TIMESTAMP = re.compile(r"^(\d+)(?:\.(\d{1,6}))?$")


class AdapterError(RuntimeError):
    """A safe-to-display adapter failure (never includes secret values)."""


def fail(message: str) -> NoReturn:
    raise AdapterError(message)


def human_size(size: int) -> str:
    """A byte count as the operator reads it, e.g. `3.9 MB (4089446 bytes)`."""

    if size >= 1000 * 1000:
        return f"{size / (1000 * 1000):.1f} MB ({size} bytes)"
    if size >= 1000:
        return f"{size / 1000:.1f} kB ({size} bytes)"
    return f"{size} bytes"


def hub_upload_limit() -> int:
    raw = os.environ.get("CAS_RELEASE_TRAIN_REPORT_MAX_UPLOAD_BYTES")
    if raw is None or not raw.strip():
        return MAX_HUB_UPLOAD_BYTES
    try:
        limit = int(raw)
    except ValueError:
        fail("CAS_RELEASE_TRAIN_REPORT_MAX_UPLOAD_BYTES must be a whole number of bytes")
    if limit <= 0:
        fail("CAS_RELEASE_TRAIN_REPORT_MAX_UPLOAD_BYTES must be positive")
    return limit


def upload_limit_message(label: str, size: int | None, limit: int) -> str:
    size_text = f" is {human_size(size)}," if size is not None else " is"
    return (
        f"{label}{size_text} over Violet's file upload limit of {human_size(limit)}; "
        "nothing was posted. Shrink or split the file and post again."
    )


def check_upload_size(label: str, size: int, limit: int) -> None:
    """Refuse a file the hub would reject, before any network call (GH #908)."""

    if size > limit:
        fail(upload_limit_message(label, size, limit))


def parsed_http_url(url: str, label: str) -> urllib.parse.SplitResult:
    try:
        parsed = urllib.parse.urlsplit(url)
        host = parsed.hostname
        parsed.port
    except ValueError:
        fail(f"{label} is not a valid HTTP(S) URL")
    if parsed.scheme.lower() not in {"http", "https"} or not host:
        fail(f"{label} is not a valid HTTP(S) URL")
    if parsed.username or parsed.password or parsed.fragment:
        fail(f"{label} has unsupported URL credentials or fragment")
    return parsed


def url_origin(parsed: urllib.parse.SplitResult) -> tuple[str, str, int]:
    return (
        parsed.scheme.lower(),
        (parsed.hostname or "").lower(),
        parsed.port or (443 if parsed.scheme.lower() == "https" else 80),
    )


def is_loopback(host: str) -> bool:
    if host.lower() == "localhost":
        return True
    try:
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return False


def slack_timestamp_since(value: str, label: str) -> str:
    match = SLACK_TIMESTAMP.fullmatch(value)
    if not match:
        fail(f"{label} must be a valid Slack timestamp (seconds[.fraction])")
    seconds, fraction = match.groups()
    try:
        timestamp = datetime.fromtimestamp(int(seconds), tz=timezone.utc)
    except (OverflowError, OSError, ValueError):
        fail(f"{label} must be a valid Slack timestamp (seconds[.fraction])")
    timestamp = timestamp.replace(microsecond=int((fraction or "").ljust(6, "0")))
    return timestamp.isoformat(timespec="microseconds").replace("+00:00", "Z")


class NoRedirectHandler(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *_args: Any, **_kwargs: Any) -> None:
        return None


def credential_file() -> Path:
    configured = os.environ.get("CAS_CREDENTIALS_FILE")
    if configured:
        return Path(configured).expanduser()
    xdg = os.environ.get("XDG_CONFIG_HOME")
    base = Path(xdg).expanduser() if xdg else Path.home() / ".config"
    return base / "cas" / "credentials.env"


def parse_credentials(path: Path) -> dict[str, str]:
    """Parse simple exported values, never execute a credentials file."""

    if not path.is_file():
        return {}
    values: dict[str, str] = {}
    assignment = re.compile(r"^\s*(?:export\s+)?([A-Z][A-Z0-9_]*)=(.*)\s*$")
    for line in path.read_text(encoding="utf-8").splitlines():
        match = assignment.match(line)
        if not match:
            continue
        name, raw = match.groups()
        try:
            values[name] = shlex.split(raw, comments=False, posix=True)[0] if raw else ""
        except (ValueError, IndexError):
            continue
    return values


def credential_names(name: str) -> tuple[str, ...]:
    """Canonical name first, matching legacy name second; custom names unchanged."""
    for prefix in ("VIOLET_SLACK_TOKEN", LEGACY_TOKEN_PREFIX):
        if name == prefix or name.startswith(prefix + "_"):
            suffix = name[len(prefix):]
            return ("VIOLET_SLACK_TOKEN" + suffix, LEGACY_TOKEN_PREFIX + suffix)
    if name in {"VIOLET_VERCEL_BYPASS", LEGACY_BYPASS_ENV}:
        return ("VIOLET_VERCEL_BYPASS", LEGACY_BYPASS_ENV)
    return (name,)


def resolve_secret(name: str, explicit_env: str | None, credentials: dict[str, str]) -> str:
    for candidate in credential_names(explicit_env or name):
        value = os.environ.get(candidate) or credentials.get(candidate, "")
        if value:
            return value
    if explicit_env:
        fail(f"credential variable {explicit_env} is unset or empty")
    return ""


def registered_claude_violet_token_env() -> str | None:
    """Read Claude's variable reference without evaluating a header or secret."""

    config_path = claude_config_path()
    try:
        document = json.loads(config_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError):
        return None
    if not isinstance(document, dict):
        return None
    servers = document.get("mcpServers")
    if not isinstance(servers, dict):
        return None
    server = servers.get("violet") or servers.get(COMPATIBILITY["retired_server"])
    if not isinstance(server, dict):
        return None
    headers = server.get("headers")
    if not isinstance(headers, dict):
        return None
    authorization = headers.get("Authorization")
    if not isinstance(authorization, str):
        return None
    match = re.fullmatch(
        r"\s*Bearer\s+\$\{((?:VIOLET_SLACK_TOKEN|" + re.escape(LEGACY_TOKEN_PREFIX) + r")_[A-Z0-9][A-Z0-9_]*)\}\s*",
        authorization,
    )
    return match.group(1) if match else None


def claude_config_path() -> Path:
    config_dir = os.environ.get("CLAUDE_CONFIG_DIR")
    return (Path(config_dir).expanduser() if config_dir else Path.home()) / ".claude.json"


def codex_config_path() -> Path:
    codex_home = os.environ.get("CODEX_HOME")
    return (Path(codex_home).expanduser() if codex_home else Path.home() / ".codex") / "config.toml"


def registered_codex_violet_token_env() -> tuple[str, Path, bool] | None:
    """Read the registered Codex bearer reference without evaluating a secret."""

    config_path = codex_config_path()
    try:
        document = tomllib.loads(config_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, tomllib.TOMLDecodeError):
        document = {}
    servers = document.get("mcp_servers", {})
    if not isinstance(servers, dict):
        return None
    server = servers.get("violet") or servers.get(COMPATIBILITY["retired_server"])
    if not isinstance(server, dict):
        return None

    name = server.get("bearer_token_env_var")
    is_authorization_header = False
    if name is None:
        env_headers = server.get("env_http_headers")
        if isinstance(env_headers, dict):
            name = env_headers.get("Authorization")
            is_authorization_header = name is not None
    if name is None:
        return None
    if not isinstance(name, str):
        fail(
            f"{config_path}: registered Violet bearer selector must name an environment variable; "
            "set VIOLET_SLACK_TOKEN_ENV or correct the Codex registration"
        )

    name = name.strip()
    if (not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", name)
            or name in {"VIOLET_SLACK_TOKEN_ENV", LEGACY_TOKEN_SELECTOR_ENV,
                        "VIOLET_VERCEL_BYPASS", LEGACY_BYPASS_ENV}):
        fail(
            f"{config_path}: registered Violet bearer selector must name a credential variable; "
            "set VIOLET_SLACK_TOKEN_ENV or correct the Codex registration"
        )
    return credential_names(name)[0], config_path, is_authorization_header


def registered_violet_token_registration() -> tuple[str, Path, bool] | None:
    """Discover Claude/Codex registration; conflicting identities need a selector."""

    claude = registered_claude_violet_token_env()
    registered = [(claude, claude_config_path(), False)] if claude else []
    codex = registered_codex_violet_token_env()
    if codex:
        registered.append(codex)
    if len({(credential_names(name)[0], is_header) for name, _, is_header in registered}) > 1:
        paths = ", ".join(str(path) for _, path, _ in registered)
        fail(f"conflicting Violet registrations in {paths}; set VIOLET_SLACK_TOKEN_ENV")
    return registered[0] if registered else None


def registered_violet_token_env() -> str | None:
    registration = registered_violet_token_registration()
    return registration[0] if registration else None


def select_token_env(candidates: set[str], registered_env: str | None) -> str | None:
    """Choose a token variable, preferring the machine's registration."""

    if registered_env:
        primary = credential_names(registered_env)[0]
        return primary if primary in candidates else registered_env
    canonical = {name for name in candidates if name.startswith("VIOLET_SLACK_TOKEN_")}
    if canonical:
        candidates = canonical
    if len(candidates) == 1:
        return next(iter(candidates))
    return None


def validated_token_selector(name: str, source_env: str) -> str:
    """Explicit bearer selectors may reference only Violet token credentials."""
    name = name.strip()
    canonical = credential_names(name)[0]
    if (not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", name)
            or not (canonical == "VIOLET_SLACK_TOKEN"
                    or canonical.startswith("VIOLET_SLACK_TOKEN_"))
            or canonical == "VIOLET_SLACK_TOKEN_ENV"):
        fail(
            f"{source_env} must name a Violet Slack token variable; "
            f"set {source_env} to a variable that contains the Violet token"
        )
    return canonical


def resolve_token(credentials: dict[str, str]) -> str:
    source_env = next((name for name in TOKEN_SELECTOR_ENV_NAMES if os.environ.get(name)), None)
    explicit = os.environ.get(source_env) if source_env else None
    if explicit:
        explicit = validated_token_selector(explicit, source_env)
    try:
        token = resolve_secret("VIOLET_SLACK_TOKEN", explicit, credentials)
    except AdapterError as exc:
        if not explicit:
            raise
        fail(
            f"{exc}; {source_env or 'VIOLET_SLACK_TOKEN_ENV'} must select an available Violet token variable"
        )
    if token:
        return token

    candidates = sorted(
        {
            name
            for name, value in list(os.environ.items()) + list(credentials.items())
            if name.startswith(("VIOLET_SLACK_TOKEN_", LEGACY_TOKEN_PREFIX + "_"))
            and not name.endswith("_ENV")
            and value
        }
    )
    registration = registered_violet_token_registration()
    registered_env = registration[0] if registration else None
    selected_env = select_token_env(set(candidates), registered_env)
    if selected_env:
        token = resolve_secret(selected_env, None, credentials)
        if token:
            return token
        if selected_env == registered_env:
            config_path = registration[1] if registration else codex_config_path()
            fail(
                f"registered Violet token variable {selected_env} in {config_path} is unset or empty; "
                "set VIOLET_SLACK_TOKEN_ENV or correct the registration"
            )
    if len(candidates) > 1:
        names = ", ".join(candidates)
        fail(
            f"multiple Violet token variables found ({names}); check {codex_config_path()} "
            "or set VIOLET_SLACK_TOKEN_ENV"
        )
    fail(
        f"no Violet token found; check {codex_config_path()}, set VIOLET_SLACK_TOKEN_ENV, "
        "or configure credentials.env"
    )


def request_json(
    url: str,
    headers: dict[str, str],
    payload: dict[str, Any],
    timeout: float,
    opener: urllib.request.OpenerDirector | None = None,
) -> tuple[dict[str, Any], dict[str, str]]:
    body = json.dumps(payload, separators=(",", ":")).encode("utf-8")
    request = urllib.request.Request(url, data=body, headers=headers, method="POST")
    try:
        request_open = (
            opener if opener is not None else urllib.request.build_opener(NoRedirectHandler())
        ).open
        with request_open(request, timeout=timeout) as response:
            raw = response.read()
            response_headers = {key.lower(): value for key, value in response.headers.items()}
    except urllib.error.HTTPError as exc:
        detail = exc.read(512).decode("utf-8", "replace").replace("\n", " ")
        if exc.code == 413:
            fail(
                "Violet rejected the request as too large (HTTP 413); its file upload "
                f"limit is {human_size(hub_upload_limit())}. Nothing was posted."
            )
        fail(f"Violet HTTP {exc.code}: {detail[:240]}")
    except urllib.error.URLError as exc:
        fail(f"Violet request failed: {exc.reason}")

    if not raw:
        return {}, response_headers
    content_type = response_headers.get("content-type", "")
    if "text/event-stream" in content_type:
        events = [
            line[5:].strip()
            for line in raw.decode("utf-8").splitlines()
            if line.startswith("data:")
        ]
        if not events:
            return {}, response_headers
        raw = events[-1].encode("utf-8")
    try:
        result = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        fail(f"Violet returned invalid JSON: {exc}")
    if not isinstance(result, dict):
        fail("Violet returned a non-object JSON response")
    return result, response_headers


class McpClient:
    def __init__(
        self,
        url: str,
        token: str,
        bypass: str,
        timeout: float,
    ) -> None:
        self.url = url
        self.timeout = timeout
        self.mcp_url = parsed_http_url(url, "Violet MCP URL")
        if self.mcp_url.scheme.lower() == "http" and not is_loopback(self.mcp_url.hostname or ""):
            fail("Violet MCP URL must use HTTPS outside a loopback test endpoint")
        self.opener = urllib.request.build_opener(NoRedirectHandler())
        self.headers = {
            "Authorization": token if token.lower().startswith("bearer ") else f"Bearer {token}",
            "Content-Type": "application/json",
            "Accept": "application/json, text/event-stream",
        }
        if bypass:
            self.headers["x-vercel-protection-bypass"] = bypass
        self.next_id = 1

    def call(self, method: str, params: dict[str, Any] | None = None) -> dict[str, Any]:
        request_id = self.next_id
        self.next_id += 1
        payload: dict[str, Any] = {"jsonrpc": "2.0", "id": request_id, "method": method}
        if params is not None:
            payload["params"] = params
        result, response_headers = request_json(
            self.url, self.headers, payload, self.timeout, self.opener
        )
        session_id = response_headers.get("mcp-session-id")
        if session_id:
            self.headers["Mcp-Session-Id"] = session_id
        if "error" in result:
            error = result["error"]
            if isinstance(error, dict):
                fail(
                    f"Violet MCP error {error.get('code', 'unknown')}: "
                    f"{error.get('message', 'unknown')}"
                )
            fail("Violet MCP returned an error")
        response = result.get("result")
        if not isinstance(response, dict):
            fail(f"Violet MCP response for {method} had no result")
        return response

    def notify_initialized(self) -> None:
        payload = {"jsonrpc": "2.0", "method": "notifications/initialized"}
        request_json(self.url, self.headers, payload, self.timeout, self.opener)

    def download(self, url: str) -> bytes:
        """Download a verified endpoint without crossing its credential boundary."""

        current_url = url
        opener = self.opener
        for redirect_count in range(4):
            current = parsed_http_url(current_url, "PDF download URL")
            current_origin = url_origin(current)
            mcp_origin = url_origin(self.mcp_url)
            same_origin = current_origin == mcp_origin
            if current.scheme.lower() == "http" and not (
                same_origin
                and self.mcp_url.scheme.lower() == "http"
                and is_loopback(current.hostname or "")
            ):
                fail("PDF download URL must use HTTPS outside a same-origin loopback test endpoint")
            authenticated = same_origin
            headers = {
                "Accept": "application/pdf, application/octet-stream",
            }
            if authenticated:
                headers["Authorization"] = self.headers["Authorization"]
                if "x-vercel-protection-bypass" in self.headers:
                    headers["x-vercel-protection-bypass"] = self.headers[
                        "x-vercel-protection-bypass"
                    ]
            request = urllib.request.Request(current_url, headers=headers, method="GET")
            try:
                response = opener.open(request, timeout=self.timeout)
            except urllib.error.HTTPError as exc:
                if 300 <= exc.code < 400:
                    headers = getattr(exc, "headers", None) or {}
                    exc.close()
                    current_url = self._redirect_url(
                        current_url,
                        current,
                        current_origin,
                        authenticated,
                        headers.get("Location", ""),
                    )
                    continue
                fail(f"Violet PDF download returned HTTP {exc.code}")
            except urllib.error.URLError as exc:
                fail(f"Violet PDF download failed: {exc.reason}")
            except (http.client.HTTPException, OSError) as exc:
                fail(f"Violet PDF download failed ({type(exc).__name__})")

            status = getattr(response, "status", None)
            if status is None:
                status = response.getcode()
            if status is not None and 300 <= status < 400:
                location = response.headers.get("Location", "")
                response.close()
                current_url = self._redirect_url(
                    current_url,
                    current,
                    current_origin,
                    authenticated,
                    location,
                )
                continue
            if status is not None and not 200 <= status < 300:
                response.close()
                fail(f"Violet PDF download returned HTTP {status}")
            try:
                raw = response.read(MAX_REMOTE_PDF_BYTES + 1)
            except (http.client.HTTPException, OSError) as exc:
                fail(f"Violet PDF download failed ({type(exc).__name__})")
            finally:
                response.close()
            if len(raw) > MAX_REMOTE_PDF_BYTES:
                fail("Violet PDF download exceeded the safety limit")
            if not raw:
                fail("Violet PDF download returned no bytes")
            return raw
        fail("PDF download followed too many same-origin redirects")

    def _redirect_url(
        self,
        current_url: str,
        current: urllib.parse.SplitResult,
        current_origin: tuple[str, str, int],
        authenticated: bool,
        location: str,
    ) -> str:
        if not location:
            fail("PDF download redirect had no Location")
        next_url = urllib.parse.urljoin(current_url, location)
        next_parsed = parsed_http_url(next_url, "PDF download redirect")
        next_origin = url_origin(next_parsed)
        if authenticated and next_origin != url_origin(self.mcp_url):
            fail("authenticated PDF download redirect left the MCP origin")
        if next_origin != current_origin:
            fail("PDF download redirect changed its origin")
        if next_parsed.scheme.lower() != current.scheme.lower():
            fail("PDF download redirect changed its scheme")
        return next_url

    def tool(self, name: str, arguments: dict[str, Any]) -> dict[str, Any]:
        result = self.call("tools/call", {"name": name, "arguments": arguments})
        if result.get("isError"):
            detail = " ".join(
                str(item.get("text", ""))
                for item in result.get("content", [])
                if isinstance(item, dict) and item.get("type") == "text"
            )
            if "file_too_large" in detail or "too large" in detail.lower():
                fail(
                    f"Violet tool {name} refused the file as too large (file_too_large); "
                    f"its file upload limit is {human_size(hub_upload_limit())}."
                )
            fail(f"Violet tool {name} returned an error")
        structured = result.get("structuredContent")
        if isinstance(structured, dict):
            return structured
        for item in result.get("content", []):
            if isinstance(item, dict) and item.get("type") == "text":
                try:
                    decoded = json.loads(item.get("text", ""))
                except json.JSONDecodeError:
                    continue
                if isinstance(decoded, dict):
                    return decoded
        fail(f"Violet tool {name} returned no JSON envelope")

    def read_file(self, channel: str, file_id: str, since: str, label: str = "PDF") -> bytes:
        """Read an uploaded file through the hub's authenticated file packer.

        ``file_id`` scopes the read to this file only (no history or channel
        directory); ``since`` is retained so an older hub stays bounded. A
        scripted verifier may request the explicit 8 MiB ``max_bytes`` budget.
        """

        result = self.tool(
            "violet_read",
            {
                "channel": channel,
                "file_id": file_id,
                "since": since,
                "include_files": True,
                "include_threads": True,
                "include_channels": False,
                "max_messages": 500,
                "max_files": 50,
                "max_file_bytes": MAX_HUB_FILE_BYTES,
                "max_bytes": 8 * 1024 * 1024,
            },
        )
        files = result.get("files")
        if not isinstance(files, list):
            fail("Violet file read returned no file receipts")
        for file in files:
            if not isinstance(file, dict) or file.get("file_id") != file_id:
                continue
            if file.get("skipped") is True:
                reason = file.get("skip_reason")
                fail(
                    f"Violet file read skipped the uploaded {label} content "
                    f"(skip_reason={reason if isinstance(reason, str) else 'unknown'})"
                )
            content = file.get("content_base64")
            if not isinstance(content, str) or not content:
                fail(f"Violet file read returned no uploaded {label} bytes")
            try:
                raw = base64.b64decode(content, validate=True)
            except (ValueError, binascii.Error):
                fail(f"Violet file read returned invalid uploaded {label} bytes")
            size = file.get("size_bytes")
            if not isinstance(size, int) or size != len(raw):
                fail(f"Violet file read returned inconsistent uploaded {label} size")
            return raw
        fail(f"Violet file read returned no receipt for the uploaded {label}")


def message_receipt(
    envelope: dict[str, Any], label: str, *, allow_unavailable_permalink: bool = False
) -> tuple[str, str | None]:
    message = envelope.get("message")
    if not isinstance(message, dict):
        fail(f"{label} post returned no message receipt")
    message_id = message.get("message_id") or message.get("id")
    permalink = message.get("permalink")
    if not isinstance(message_id, str) or not message_id.strip():
        fail(f"{label} post returned no message id")
    if permalink is None and allow_unavailable_permalink:
        return message_id, None
    if not isinstance(permalink, str) or not permalink.startswith("https://"):
        fail(f"{label} post returned no HTTPS permalink")
    return message_id, permalink


def file_receipt(envelope: dict[str, Any], label: str = "PDF") -> tuple[str, str, str | None]:
    message_id, message_permalink = message_receipt(envelope, label, allow_unavailable_permalink=True)
    file_block = envelope.get("file")
    if not isinstance(file_block, dict):
        files = envelope.get("files")
        if isinstance(files, list) and len(files) == 1:
            file_block = files[0]
    if not isinstance(file_block, dict):
        fail(f"{label} post returned no file id")
    file_id = file_block.get("file_id") or file_block.get("id")
    file_permalink = file_block.get("permalink") or file_block.get("url")
    if not isinstance(file_id, str) or not file_id.strip() or file_id == message_id:
        fail(f"{label} post returned no distinct file id")
    if not isinstance(file_permalink, str) or not file_permalink.startswith("https://"):
        fail(f"{label} post returned no HTTPS file permalink")
    if file_permalink == message_permalink:
        fail(f"{label} post returned no distinct file permalink")
    download_url = file_block.get("download_url")
    return file_id, file_permalink, checked_download_url(download_url) if download_url is not None else None


def checked_download_url(value: Any) -> str:
    if (
        not isinstance(value, str)
        or any(character.isspace() for character in value)
    ):
        fail("PDF post returned no usable HTTP(S) download URL")
    parsed_http_url(value, "PDF download URL")
    return value


def page_count(pdf_path: Path, pdf_bytes: bytes) -> int:
    if not pdf_bytes.startswith(b"%PDF-"):
        fail(f"PDF does not start with a PDF header: {pdf_path}")
    try:
        result = subprocess.run(
            ["pdfinfo", str(pdf_path)],
            check=True,
            capture_output=True,
            text=True,
            timeout=10,
        )
    except (FileNotFoundError, subprocess.CalledProcessError, subprocess.TimeoutExpired):
        result = None
    if result:
        for line in result.stdout.splitlines():
            if line.startswith("Pages:"):
                value = line.split(":", 1)[1].strip()
                if value.isdigit() and int(value) > 0:
                    return int(value)
    matches = re.findall(rb"/Type\s*/Page(?:[^A-Za-z0-9]|$)", pdf_bytes)
    if matches:
        return len(matches)
    fail(f"could not determine PDF page count: {pdf_path}")


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def require_same_bytes(
    label: str, remote_bytes: bytes, local_bytes: bytes, local_sha: str
) -> tuple[str, int]:
    """Fail unless the stored file is byte-identical to the local artifact."""

    remote_size = len(remote_bytes)
    if remote_size != len(local_bytes):
        fail(
            f"uploaded {label} byte count mismatch "
            f"(local={len(local_bytes)}, remote={remote_size})"
        )
    remote_sha = sha256(remote_bytes)
    if remote_sha != local_sha:
        fail(f"uploaded {label} SHA-256 does not match the local {label}")
    return remote_sha, remote_size


def verify_remote_pdf(
    client: McpClient,
    channel: str,
    file_id: str,
    download_url: str | None,
    since: str,
    local_bytes: bytes,
    local_sha: str,
    local_pages: int,
) -> tuple[str, int, int]:
    """Prove the transport's stored PDF is the exact local, decodable PDF."""

    remote_bytes = (
        client.download(download_url)
        if download_url
        else client.read_file(channel, file_id, since)
    )
    remote_sha, remote_size = require_same_bytes("PDF", remote_bytes, local_bytes, local_sha)

    with tempfile.NamedTemporaryFile(prefix="cassy-release-report-", suffix=".pdf") as remote_file:
        remote_file.write(remote_bytes)
        remote_file.flush()
        remote_pages = page_count(Path(remote_file.name), remote_bytes)
    if remote_pages != local_pages:
        fail(
            "uploaded PDF page count mismatch "
            f"(local={local_pages}, remote={remote_pages})"
        )
    return remote_sha, remote_size, remote_pages


def html_url(tag: str) -> str:
    repo = os.environ.get("CAS_RELEASE_TRAIN_REPO", DEFAULT_REPO).strip().strip("/")
    ref = os.environ.get("CAS_RELEASE_TRAIN_REPORT_HTML_REF", "main").strip() or "main"
    if ref not in {"main", tag}:
        fail("release report HTML ref must be main or the release tag; temporary delivery branches cannot be published")
    configured = os.environ.get("CAS_RELEASE_TRAIN_REPORT_HTML_URL")
    if configured:
        try:
            parsed = urllib.parse.urlsplit(configured)
            port = parsed.port
        except ValueError:
            fail("CAS_RELEASE_TRAIN_REPORT_HTML_URL must use a GitHub blob URL for main or the release tag")
        if any(segment in {".", ".."} for segment in urllib.parse.unquote(parsed.path).split("/")):
            fail("CAS_RELEASE_TRAIN_REPORT_HTML_URL cannot contain '.' or '..' path segments")
        path_prefix = f"/{repo}/blob/"
        ref_and_path = parsed.path[len(path_prefix):] if parsed.path.startswith(path_prefix) else ""
        configured_ref, separator, report_path = ref_and_path.partition("/")
        if (
            parsed.scheme.lower() != "https"
            or parsed.hostname is None
            or parsed.hostname.lower() != "github.com"
            or parsed.username is not None
            or parsed.password is not None
            or port not in {None, 443}
            or parsed.fragment
            or not separator
            or not report_path
            or configured_ref not in {"main", tag}
        ):
            fail(
                "CAS_RELEASE_TRAIN_REPORT_HTML_URL must use a GitHub blob URL for "
                "main or the release tag"
            )
        return configured
    return f"https://github.com/{repo}/blob/{ref}/docs/release-reports/{tag}.html"


def html_link(tag: str) -> str | None:
    """A report link only when the operator names a published ref or URL.

    The HTML is always attached, so a report that has not reached main or the
    tag needs no link; an explicit setting still obeys the html_url ref policy.
    """

    if not any(
        os.environ.get(name, "").strip()
        for name in ("CAS_RELEASE_TRAIN_REPORT_HTML_REF", "CAS_RELEASE_TRAIN_REPORT_HTML_URL")
    ):
        return None
    return html_url(tag)


def write_receipt(path: Path, fields: dict[str, str]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, temporary = tempfile.mkstemp(prefix=f".{path.name}.", dir=path.parent)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as stream:
            for key, value in fields.items():
                stream.write(f"{key}={value}\n")
            stream.flush()
            os.fsync(stream.fileno())
        os.chmod(temporary, 0o600)
        os.replace(temporary, path)
    finally:
        try:
            os.unlink(temporary)
        except FileNotFoundError:
            pass


def main(argv: list[str]) -> int:
    if len(argv) != 6:
        print(
            "usage: release-report-post.py TAG PDF_PATH HTML_PATH USER_THREAD_TS DEV_THREAD_TS",
            file=sys.stderr,
        )
        return 2
    tag, pdf_arg, html_arg, user_thread, dev_thread = argv[1:]
    if not tag.startswith("v") or not user_thread or not dev_thread:
        print(
            "error: TAG must start with v and both thread timestamps are required",
            file=sys.stderr,
        )
        return 2
    receipt_arg = os.environ.get("CAS_RELEASE_TRAIN_REPORT_RECEIPT")
    if not receipt_arg:
        print("error: CAS_RELEASE_TRAIN_REPORT_RECEIPT is required", file=sys.stderr)
        return 2
    pdf_path = Path(pdf_arg).expanduser().resolve()
    html_path = Path(html_arg).expanduser().resolve()
    receipt_path = Path(receipt_arg).expanduser().resolve()
    if not pdf_path.is_file() or not html_path.is_file():
        print("error: PDF_PATH and HTML_PATH must name existing files", file=sys.stderr)
        return 2
    worktree = os.environ.get("CAS_RELEASE_TRAIN_REPORT_WORKTREE")
    if worktree:
        root = Path(worktree).expanduser().resolve()
        if root not in pdf_path.parents or root not in html_path.parents:
            print(
                "error: report paths must remain inside CAS_RELEASE_TRAIN_REPORT_WORKTREE",
                file=sys.stderr,
            )
            return 2

    try:
        read_since = slack_timestamp_since(user_thread, "USER_THREAD_TS")
        html_since = slack_timestamp_since(dev_thread, "DEV_THREAD_TS")
        report_url = html_link(tag)
        pdf_bytes = pdf_path.read_bytes()
        upload_limit = hub_upload_limit()
        check_upload_size(f"PDF {pdf_path.name}", len(pdf_bytes), upload_limit)
        html_bytes = html_path.read_bytes()
        check_upload_size(f"HTML {html_path.name}", len(html_bytes), upload_limit)
        pdf_sha = sha256(pdf_bytes)
        html_sha = sha256(html_bytes)
        pages = page_count(pdf_path, pdf_bytes)
        credentials = parse_credentials(credential_file())
        token = resolve_token(credentials)
        bypass = resolve_secret("VIOLET_VERCEL_BYPASS", None, credentials)
        url = os.environ.get("CAS_RELEASE_TRAIN_REPORT_MCP_URL", DEFAULT_MCP_URL)
        channel = os.environ.get("CAS_RELEASE_TRAIN_REPORT_CHANNEL", DEFAULT_CHANNEL)
        timeout = float(os.environ.get("CAS_RELEASE_TRAIN_REPORT_TIMEOUT_SECS", "30"))
        client = McpClient(url, token, bypass, timeout)
        client.call(
            "initialize",
            {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": "cassy-release-report", "version": "1"},
            },
        )
        client.notify_initialized()
        tools = client.call("tools/list")
        tool_names = {
            tool.get("name")
            for tool in tools.get("tools", [])
            if isinstance(tool, dict) and isinstance(tool.get("name"), str)
        }
        for tool_name in ("violet_post", "violet_read"):
            if tool_name not in tool_names:
                fail(f"authenticated Violet tools/list does not expose {tool_name}")

        pdf_envelope = client.tool(
            "violet_post",
            {
                "channel": channel,
                "kind": "file",
                "reply_to": user_thread,
                "files": [{
                    "filename": pdf_path.name,
                    "title": f"Cassy {tag} release report",
                    "content": base64.b64encode(pdf_bytes).decode("ascii"),
                    "content_encoding": "base64",
                }],
            },
        )
        pdf_message_id, pdf_message_permalink = message_receipt(pdf_envelope, "PDF", allow_unavailable_permalink=True)
        pdf_file_id, pdf_permalink, pdf_download_url = file_receipt(pdf_envelope)
        remote_pdf_sha, remote_pdf_size, remote_pdf_pages = verify_remote_pdf(
            client, channel, pdf_file_id, pdf_download_url, read_since, pdf_bytes, pdf_sha, pages
        )
        html_post: dict[str, Any] = {
            "channel": channel,
            "kind": "file",
            "reply_to": dev_thread,
            "files": [{
                "filename": html_path.name,
                "title": f"Cassy {tag} release report (HTML)",
                "content": base64.b64encode(html_bytes).decode("ascii"),
                "content_encoding": "base64",
            }],
        }
        if report_url:
            html_post["initial_comment"] = f"Release report HTML: <{report_url}|open the standalone report>"
        html_envelope = client.tool("violet_post", html_post)
        html_message_id, html_message_permalink = message_receipt(
            html_envelope, "HTML", allow_unavailable_permalink=True
        )
        html_file_id, html_permalink, _html_download_url = file_receipt(html_envelope, "HTML")
        remote_html_sha, remote_html_size = require_same_bytes(
            "HTML",
            client.read_file(channel, html_file_id, html_since, "HTML"),
            html_bytes,
            html_sha,
        )
        write_receipt(
            receipt_path,
            {
                "TAG": tag,
                "PDF_PATH": str(pdf_path),
                "HTML_PATH": str(html_path),
                "PDF_SHA256": pdf_sha,
                "PDF_SIZE_BYTES": str(len(pdf_bytes)),
                "PDF_REMOTE_SHA256": remote_pdf_sha,
                "PDF_REMOTE_SIZE_BYTES": str(remote_pdf_size),
                "PDF_REMOTE_PAGE_COUNT": str(remote_pdf_pages),
                "HTML_SHA256": html_sha,
                "HTML_SIZE_BYTES": str(len(html_bytes)),
                "HTML_REMOTE_SHA256": remote_html_sha,
                "HTML_REMOTE_SIZE_BYTES": str(remote_html_size),
                "PAGE_COUNT": str(pages),
                "PDF_FILE_PERMALINK": pdf_permalink,
                "PDF_FILE_ID": pdf_file_id,
                "PDF_MESSAGE_ID": pdf_message_id,
                "PDF_MESSAGE_PERMALINK": pdf_message_permalink if pdf_message_permalink is not None else "unavailable",
                "HTML_FILE_PERMALINK": html_permalink,
                "HTML_FILE_ID": html_file_id,
                "HTML_MESSAGE_ID": html_message_id,
                "HTML_MESSAGE_PERMALINK": html_message_permalink if html_message_permalink is not None else "unavailable",
                "USER_THREAD_TS": user_thread,
                "DEV_THREAD_TS": dev_thread,
            },
        )
        print(f"release report posted: {tag} PDF_FILE_ID={pdf_file_id} HTML_FILE_ID={html_file_id}")
        return 0
    except (AdapterError, OSError, ValueError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1
    except Exception as exc:  # noqa: BLE001 - an operator sees a line, never a traceback
        print(f"error: unexpected {type(exc).__name__}: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
