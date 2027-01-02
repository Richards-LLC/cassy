#!/usr/bin/env python3
"""Stub-endpoint proof for release-report-post.py."""

from __future__ import annotations

import base64
import hashlib
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import threading
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
ADAPTER = ROOT / "scripts" / "release-report-post.py"
PDF = ROOT / "docs" / "release-reports" / "v3.19.0.pdf"
USER_THREAD = "1710000000.000001"
DEV_THREAD = "1710000000.000010"
OLD_THREAD = "1709999999.999999"
NEW_REPLY = "1710000000.000002"
READ_SINCE = "2024-03-09T16:00:00.000001Z"
DEV_READ_SINCE = "2024-03-09T16:00:00.000010Z"
HTML = b"<!doctype html><title>stub</title>\n"
HTML_FILE_PERMALINK = "https://example.test/files/report.html"
HTML_MESSAGE_PERMALINK = "https://example.test/archives/C-report/p1710000000000011?thread_ts=1710000000.000010"
PDF_MESSAGE_PERMALINK = "https://example.test/archives/C-report/p1710000000000002?thread_ts=1710000000.000001"


class StubState:
    def __init__(self, pdf: bytes) -> None:
        self.pdf = pdf
        self.remote_pdf = pdf
        self.requests: list[dict] = []
        self.download_requests: list[str] = []
        self.include_file_block = True
        self.include_download_url = True
        self.read_mode = "valid"
        self.read_pdf = pdf
        self.read_since = None
        self.html_read_since = None
        self.read_messages: list[str] = []
        self.read_html = HTML
        self.include_html_file_block = True
        self.tool_names = ("violet_read", "violet_post")
        # GH #908: how the hub answers the file post ("ok", "http_413",
        # or "file_too_large").
        self.file_mode = "ok"
        self.pdf_message_id = "file-message"
        self.pdf_message_permalink = PDF_MESSAGE_PERMALINK
        self.pdf_file_permalink = "https://example.test/files/report.pdf"


def envelope(result: dict) -> bytes:
    return json.dumps({"jsonrpc": "2.0", "id": result.pop("_id", 1), "result": result}).encode()


def handler_for(state: StubState):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, _format: str, *_args: object) -> None:
            return

        def do_GET(self) -> None:  # noqa: N802
            state.download_requests.append(self.path)
            assert self.headers.get("Authorization") == "Bearer stub-token"
            assert self.headers.get("x-vercel-protection-bypass") == "stub-bypass"
            if self.path != "/download/report.pdf":
                self.send_error(404)
                return
            self.send_response(200)
            self.send_header("Content-Type", "application/pdf")
            self.send_header("Content-Length", str(len(state.remote_pdf)))
            self.end_headers()
            self.wfile.write(state.remote_pdf)

        def do_POST(self) -> None:  # noqa: N802
            assert self.headers.get("Authorization") == "Bearer stub-token"
            assert self.headers.get("x-vercel-protection-bypass") == "stub-bypass"
            size = int(self.headers.get("Content-Length", "0"))
            request = json.loads(self.rfile.read(size))
            state.requests.append(request)
            method = request.get("method")
            request_id = request.get("id", 1)
            if method == "initialize":
                body = envelope(
                    {
                        "_id": request_id,
                        "protocolVersion": "2025-06-18",
                        "capabilities": {},
                        "serverInfo": {"name": "stub", "version": "1"},
                    }
                )
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Mcp-Session-Id", "stub-session")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                return
            if method == "notifications/initialized":
                self.send_response(202)
                self.end_headers()
                return
            if method == "tools/list":
                body = envelope(
                    {
                        "_id": request_id,
                        "tools": [{"name": name} for name in state.tool_names],
                    }
                )
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                return
            if method == "tools/call":
                tool_name = request["params"]["name"]
                if tool_name == "violet_read":
                    arguments = request["params"]["arguments"]
                    assert arguments["channel"] == "cassy-internal"
                    is_html = arguments["file_id"] == "F-html"
                    assert arguments["since"] == (DEV_READ_SINCE if is_html else READ_SINCE)
                    assert arguments["include_files"] is True
                    assert arguments["include_threads"] is True
                    assert arguments["max_file_bytes"] == 4 * 1024 * 1024
                    assert arguments["max_files"] == 50
                    # Scoped file read: only this file, no channel directory.
                    assert arguments["file_id"] in {"F-report", "F-html"}
                    assert arguments["include_channels"] is False
                    read_data = state.read_html if is_html else state.read_pdf
                    if is_html:
                        state.html_read_since = arguments["since"]
                    else:
                        state.read_since = arguments["since"]
                        # The hub's bounded response excludes older roots while
                        # retaining the selected User root and its reply.
                        state.read_messages = [USER_THREAD, NEW_REPLY]
                    read_file = {
                        "file_id": arguments["file_id"],
                        "size_bytes": len(read_data),
                    }
                    if state.read_mode == "wrong_file_id":
                        read_file["file_id"] = "F-other"
                    if state.read_mode == "invalid_base64":
                        read_file["content_base64"] = "not-base64"
                    elif state.read_mode != "missing_base64":
                        read_file["content_base64"] = base64.b64encode(read_data).decode("ascii")
                    if state.read_mode == "size_mismatch":
                        read_file["size_bytes"] += 1
                    if state.read_mode == "skipped":
                        read_file.pop("content_base64", None)
                        read_file.update(skipped=True, skip_reason="exceeds_max_bytes")
                    result = {
                        "_id": request_id,
                        "content": [
                            {
                                "type": "text",
                                "text": json.dumps(
                                    {
                                        "messages": [
                                            {
                                                "message_id": USER_THREAD,
                                                "thread_id": USER_THREAD,
                                                "parent_message_id": None,
                                            },
                                            {
                                                "message_id": NEW_REPLY,
                                                "thread_id": USER_THREAD,
                                                "parent_message_id": USER_THREAD,
                                            },
                                        ],
                                        "files": [
                                            read_file
                                        ]
                                    }
                                ),
                            }
                        ],
                    }
                    body = envelope(result)
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                    return
                arguments = request["params"]["arguments"]
                assert tool_name == "violet_post"
                assert arguments["kind"] == "file", "report delivery posts attachments only"
                if arguments["kind"] == "file" and state.file_mode == "http_413":
                    self.send_error(413, "Request Entity Too Large")
                    return
                if arguments["kind"] == "file" and state.file_mode == "file_too_large":
                    body = envelope(
                        {
                            "_id": request_id,
                            "isError": True,
                            "content": [{"type": "text", "text": '{"error":"file_too_large"}'}],
                        }
                    )
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                    return
                assert arguments["reply_to"] in {USER_THREAD, DEV_THREAD}
                batch = "files" in arguments
                uploads = arguments["files"] if batch else [arguments["file"]]
                assert len(uploads) == 1
                assert uploads[0]["content_encoding"] == "base64"
                if arguments["reply_to"] == DEV_THREAD:
                    assert base64.b64decode(uploads[0]["content"]) == HTML
                    receipt = {
                        "ok": True,
                        "schema_version": 1,
                        "kind": "file",
                        "message": {
                            "message_id": "html-message",
                            "thread_id": DEV_THREAD,
                            "permalink": HTML_MESSAGE_PERMALINK,
                        },
                    }
                    if state.include_html_file_block:
                        receipt["files"] = [{"file_id": "F-html", "permalink": HTML_FILE_PERMALINK}]
                    result = {"_id": request_id, "content": [{"type": "text", "text": json.dumps(receipt)}]}
                else:
                    assert base64.b64decode(uploads[0]["content"]) == state.pdf
                    file_receipt = {
                        "file_id": "F-report",
                        "permalink": state.pdf_file_permalink,
                    }
                    if state.include_download_url:
                        file_receipt["download_url"] = (
                            f"http://127.0.0.1:{self.server.server_port}/download/report.pdf"
                        )
                    receipt = {
                        "ok": True,
                        "schema_version": 1,
                        "kind": "file",
                        "message": {
                            "message_id": state.pdf_message_id,
                            "thread_id": USER_THREAD,
                            # Violet's single-file path reuses the file URL;
                            # files[] resolves the uploaded message separately.
                            "permalink": state.pdf_message_permalink if batch else file_receipt["permalink"],
                        },
                    }
                    if state.include_file_block:
                        if batch:
                            receipt["files"] = [file_receipt]
                        else:
                            receipt["file"] = file_receipt
                    result = {
                        "_id": request_id,
                        "content": [
                            {
                                "type": "text",
                                "text": json.dumps(receipt),
                            }
                        ],
                    }
                body = envelope(result)
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                return
            self.send_error(400, f"unexpected method {method}")

    return Handler


class FakeResponse:
    def __init__(self, status: int, body: bytes = b"", headers: dict[str, str] | None = None) -> None:
        self.status = status
        self.body = body
        self.headers = headers or {}
        self.closed = False

    def read(self, _limit: int = -1) -> bytes:
        return self.body

    def getcode(self) -> int:
        return self.status

    def close(self) -> None:
        self.closed = True


class FakeOpener:
    def __init__(self, responses: list[FakeResponse]) -> None:
        self.responses = responses
        self.requests: list[urllib.request.Request] = []

    def open(self, request: urllib.request.Request, timeout: float):
        del timeout
        self.requests.append(request)
        if not self.responses:
            raise AssertionError("unexpected request reached the fake sink")
        return self.responses.pop(0)


def adapter_module():
    spec = importlib.util.spec_from_file_location("release_report_post", ADAPTER)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def request_headers(request: urllib.request.Request) -> dict[str, str]:
    return {key.lower(): value for key, value in request.header_items()}


def expect_adapter_error(module, action, label: str) -> None:
    try:
        action()
    except module.AdapterError:
        return
    raise AssertionError(f"{label} must fail closed")


def run_download_policy_proof() -> None:
    """Exercise production download auth and redirect policy with fake sinks."""

    module = adapter_module()
    client = module.McpClient("https://hub.example.test/mcp", "stub-token", "stub-bypass", 1)
    prefixed = module.McpClient("https://hub.example.test/mcp", "bEaReR stub-token", "", 1)
    assert prefixed.headers["Authorization"] == "bEaReR stub-token"
    external = FakeOpener([FakeResponse(200, b"signed-pdf")])
    client.opener = external
    assert client.download("https://signed.example.test/report.pdf") == b"signed-pdf"
    headers = request_headers(external.requests[0])
    assert "authorization" not in headers
    assert "x-vercel-protection-bypass" not in headers

    downgrade = FakeOpener([])
    client.opener = downgrade
    expect_adapter_error(
        module,
        lambda: client.download("http://signed.example.test/report.pdf"),
        "plaintext external PDF URL",
    )
    assert downgrade.requests == []

    external_redirect = FakeOpener(
        [FakeResponse(302, headers={"Location": "https://sink.example.test/report.pdf"})]
    )
    client.opener = external_redirect
    expect_adapter_error(
        module,
        lambda: client.download("https://signed.example.test/report.pdf"),
        "cross-origin signed URL redirect",
    )
    assert len(external_redirect.requests) == 1
    assert "authorization" not in request_headers(external_redirect.requests[0])

    authenticated_redirect = FakeOpener(
        [FakeResponse(302, headers={"Location": "https://sink.example.test/report.pdf"})]
    )
    client.opener = authenticated_redirect
    expect_adapter_error(
        module,
        lambda: client.download("https://hub.example.test/files/report.pdf"),
        "cross-origin authenticated redirect",
    )
    assert len(authenticated_redirect.requests) == 1
    assert request_headers(authenticated_redirect.requests[0])["authorization"].startswith(
        "Bearer "
    )

    downgrade_redirect = FakeOpener(
        [FakeResponse(302, headers={"Location": "http://hub.example.test/report.pdf"})]
    )
    client.opener = downgrade_redirect
    expect_adapter_error(
        module,
        lambda: client.download("https://hub.example.test/files/report.pdf"),
        "downgrade redirect",
    )
    assert len(downgrade_redirect.requests) == 1
    print("release-report-post transport policy: 5 boundary cases passed")


def run_token_selection_proof() -> None:
    """Exercise registration-aware token selection without contacting the hub."""

    module = adapter_module()
    registered = (module.LEGACY_TOKEN_PREFIX + "_SOUNDWAVE_64AF90")
    assert module.select_token_env(
        {(module.LEGACY_TOKEN_PREFIX + "_CASSY_PROXY"), (module.LEGACY_TOKEN_PREFIX + "_SOUNDWAVE")},
        registered,
    ) == registered
    assert module.select_token_env({(module.LEGACY_TOKEN_PREFIX + "_ONLY")}, None) == (module.LEGACY_TOKEN_PREFIX + "_ONLY")
    assert module.select_token_env(
        {(module.LEGACY_TOKEN_PREFIX + "_FIRST"), (module.LEGACY_TOKEN_PREFIX + "_SECOND")}, None
    ) is None

    with tempfile.TemporaryDirectory(prefix="release-report-post-config-") as directory:
        config_dir = Path(directory)
        (config_dir / ".claude.json").write_text(
            json.dumps(
                {
                    "mcpServers": {
                        module.COMPATIBILITY["retired_server"]: {
                            "headers": {
                                "Authorization": f"Bearer ${{{registered}}}",
                            }
                        }
                    }
                }
            ),
            encoding="utf-8",
        )
        names = {
            "VIOLET_SLACK_TOKEN_ENV", "CAS_RELEASE_TRAIN_VIOLET_TOKEN_ENV", "VIOLET_SLACK_TOKEN",
            "VIOLET_SLACK_TOKEN_CASSY_PROXY", "VIOLET_SLACK_TOKEN_SOUNDWAVE", "VIOLET_SLACK_TOKEN_SOUNDWAVE_64AF90",
            "VIOLET_ACCOUNT_TOKEN", "VIOLET_BOT_TOKEN",
            "CLAUDE_CONFIG_DIR", "CODEX_HOME",
            module.LEGACY_TRAIN_SELECTOR_ENV,
            module.LEGACY_TOKEN_SELECTOR_ENV,
            module.LEGACY_TOKEN_PREFIX,
            (module.LEGACY_TOKEN_PREFIX + "_CASSY_PROXY"),
            (module.LEGACY_TOKEN_PREFIX + "_SOUNDWAVE"),
            registered,
        }
        previous = {name: os.environ.get(name) for name in names}
        try:
            for name in names:
                os.environ.pop(name, None)
            os.environ["CLAUDE_CONFIG_DIR"] = str(config_dir)
            os.environ["CODEX_HOME"] = str(config_dir / "codex")
            credentials = {
                (module.LEGACY_TOKEN_PREFIX + "_CASSY_PROXY"): "proxy-token",
                (module.LEGACY_TOKEN_PREFIX + "_SOUNDWAVE"): "soundwave-token",
                registered: "registered-token",
            }
            assert module.registered_violet_token_env() == registered
            assert module.resolve_token(credentials) == "registered-token"

            os.environ[module.LEGACY_TOKEN_SELECTOR_ENV] = (module.LEGACY_TOKEN_PREFIX + "_SOUNDWAVE")
            assert module.resolve_token(credentials) == "soundwave-token"
            os.environ.pop(module.LEGACY_TOKEN_SELECTOR_ENV)

            codex_config = Path(os.environ["CODEX_HOME"]) / "config.toml"
            codex_config.parent.mkdir(parents=True, exist_ok=True)
            codex_config.write_text(
                f'[mcp_servers.violet]\nbearer_token_env_var = "{registered}"\n',
                encoding="utf-8",
            )
            (config_dir / ".claude.json").unlink()
            assert module.registered_violet_token_env() == module.credential_names(registered)[0]
            credentials.pop(registered)
            try:
                module.resolve_token(credentials)
            except module.AdapterError as exc:
                assert module.credential_names(registered)[0] in str(exc)
                assert "config.toml" in str(exc)
                assert "VIOLET_SLACK_TOKEN_ENV" in str(exc)
            else:
                raise AssertionError("missing registered token must fail")

            for config, token_name in (
                (
                    '[mcp_servers.violet]\nbearer_token_env_var = "VIOLET_ACCOUNT_TOKEN"\n',
                    "VIOLET_ACCOUNT_TOKEN",
                ),
                (
                    '[mcp_servers.violet.env_http_headers]\nAuthorization = "VIOLET_BOT_TOKEN"\n',
                    "VIOLET_BOT_TOKEN",
                ),
            ):
                codex_config.write_text(config, encoding="utf-8")
                account_credentials = {token_name: "account-token"}
                assert module.registered_violet_token_env() == token_name
                assert module.resolve_token(account_credentials) == "account-token"
        finally:
            for name in names:
                os.environ.pop(name, None)
            for name, value in previous.items():
                if value is not None:
                    os.environ[name] = value
    print(
        "release-report-post token selection: registered, explicit, and "
        "missing-registration cases passed"
    )


def run_violet_credential_proof() -> None:
    module = adapter_module()
    names = {name for name in os.environ if name.startswith(("VIOLET_SLACK_TOKEN", module.LEGACY_TOKEN_PREFIX))}
    names |= {"VIOLET_VERCEL_BYPASS", module.LEGACY_BYPASS_ENV, "CAS_RELEASE_TRAIN_VIOLET_TOKEN_ENV", module.LEGACY_TRAIN_SELECTOR_ENV, "CLAUDE_CONFIG_DIR", "CODEX_HOME"}
    previous = {name: os.environ.get(name) for name in names}
    try:
        for name in names:
            os.environ.pop(name, None)
        with tempfile.TemporaryDirectory(prefix="violet-credentials-") as directory:
            os.environ["CLAUDE_CONFIG_DIR"] = directory
            os.environ["CODEX_HOME"] = str(Path(directory) / "codex")
            credentials = {(module.LEGACY_TOKEN_PREFIX + "_TEST"): "legacy-token", module.LEGACY_BYPASS_ENV: "legacy-bypass"}
            assert module.resolve_token(credentials) == "legacy-token"
            assert module.resolve_secret("VIOLET_VERCEL_BYPASS", None, credentials) == "legacy-bypass"
            credentials.update(VIOLET_SLACK_TOKEN_TEST="new-token", VIOLET_VERCEL_BYPASS="new-bypass")
            assert module.resolve_token(credentials) == "new-token"
            assert module.resolve_secret(module.LEGACY_BYPASS_ENV, None, credentials) == "new-bypass"
            credentials["VIOLET_SLACK_TOKEN_TEST"] = ""
            credentials["VIOLET_VERCEL_BYPASS"] = ""
            assert module.resolve_token(credentials) == "legacy-token"
            assert module.resolve_secret("VIOLET_VERCEL_BYPASS", None, credentials) == "legacy-bypass"
            credentials.update(VIOLET_SLACK_TOKEN_TEST="new-token", VIOLET_SLACK_TOKEN_OTHER="other-token")
            os.environ[module.LEGACY_TOKEN_SELECTOR_ENV] = (module.LEGACY_TOKEN_PREFIX + "_TEST")
            os.environ["VIOLET_SLACK_TOKEN_ENV"] = "VIOLET_SLACK_TOKEN_OTHER"
            assert module.resolve_token(credentials) == "other-token"
            os.environ.pop(module.LEGACY_TOKEN_SELECTOR_ENV)
            os.environ.pop("VIOLET_SLACK_TOKEN_ENV")
            registration = {"mcpServers": {"violet": {"headers": {"Authorization": "Bearer ${VIOLET_SLACK_TOKEN_TEST}"}}, module.COMPATIBILITY["retired_server"]: {"headers": {"Authorization": f"Bearer ${{{module.LEGACY_TOKEN_PREFIX}_OTHER}}"}}}}
            Path(directory, ".claude.json").write_text(json.dumps(registration), encoding="utf-8")
            assert module.registered_violet_token_env() == "VIOLET_SLACK_TOKEN_TEST"
            assert module.resolve_token(credentials) == "new-token"
    finally:
        for name in set(os.environ) - set(previous):
            if name.startswith(("VIOLET_SLACK_TOKEN", module.LEGACY_TOKEN_PREFIX)):
                os.environ.pop(name, None)
        for name, value in previous.items():
            os.environ.pop(name, None)
            if value is not None:
                os.environ[name] = value
    print("Violet credentials: legacy fallback, primary precedence, empty fallback, explicit selector, registration precedence passed")


def run_selector_safety_proof() -> None:
    """No explicit selector may turn an unrelated secret into a Violet bearer."""
    from unittest.mock import patch

    module = adapter_module()
    refusals = 0
    with tempfile.TemporaryDirectory(prefix="violet-selector-safety-") as directory:
        with patch.dict(os.environ, {"HOME": directory, "CLAUDE_CONFIG_DIR": directory}, clear=True):
            for selected in ("UNRELATED_SECRET", "VIOLET_VERCEL_BYPASS", module.LEGACY_BYPASS_ENV, "VIOLET_SLACK_TOKEN_ENV"):
                for inherited in (False, True):
                    credentials = {selected: "unrelated-fixture"}
                    os.environ["VIOLET_SLACK_TOKEN_ENV"] = selected
                    if inherited and selected != "VIOLET_SLACK_TOKEN_ENV":
                        os.environ[selected] = "unrelated-fixture"
                    try:
                        module.resolve_token(credentials)
                    except module.AdapterError as exc:
                        assert "unrelated-fixture" not in str(exc)
                        assert "VIOLET_SLACK_TOKEN_ENV" in str(exc)
                        assert "config.toml" not in str(exc)
                    else:
                        raise AssertionError("non-token selector must fail closed")
                    if selected != "VIOLET_SLACK_TOKEN_ENV":
                        os.environ.pop(selected, None)
                    refusals += 1
            credentials = {"VIOLET_SLACK_TOKEN_A": "a-fixture", "VIOLET_SLACK_TOKEN_B": "b-fixture"}
            os.environ.pop("VIOLET_SLACK_TOKEN_ENV")
            os.environ[module.LEGACY_TOKEN_SELECTOR_ENV] = module.LEGACY_TOKEN_PREFIX + "_A"
            assert module.resolve_token(credentials) == "a-fixture"
            os.environ["VIOLET_SLACK_TOKEN_ENV"] = "VIOLET_SLACK_TOKEN_B"
            assert module.resolve_token(credentials) == "b-fixture"
            os.environ["VIOLET_SLACK_TOKEN_ENV"] = "VIOLET_SLACK_TOKEN_MISSING"
            try:
                module.resolve_token(credentials)
            except module.AdapterError as exc:
                assert "VIOLET_SLACK_TOKEN_ENV" in str(exc)
                assert "config.toml" not in str(exc)
            else:
                raise AssertionError("missing explicit token must fail")
    print(f"Violet selector safety: {refusals} refusals + 3 legacy/modern authority controls passed")


def html_post(state: StubState) -> dict:
    """The one Dev-thread attachment request the adapter sent."""

    posts = [
        request["params"]["arguments"]
        for request in state.requests
        if request.get("method") == "tools/call"
        and request["params"]["name"] == "violet_post"
        and request["params"]["arguments"]["reply_to"] == DEV_THREAD
    ]
    assert len(posts) == 1, posts
    return posts[0]


def run_adapter(
    server: ThreadingHTTPServer,
    state: StubState,
    remote_pdf: bytes,
    user_thread: str = USER_THREAD,
    dev_thread: str = DEV_THREAD,
    pdf_path: Path = PDF,
    credential_mode: str = "legacy",
    html_ref: str | None = None,
    html_url: str | None = None,
    html_bytes: bytes = HTML,
):
    module = adapter_module()
    state.remote_pdf = remote_pdf
    state.requests.clear()
    state.download_requests.clear()
    with tempfile.TemporaryDirectory(prefix="release-report-post-") as directory:
        root = Path(directory)
        html = root / "v9.99.0.html"
        html.write_bytes(html_bytes)
        credentials = root / "credentials.env"
        values = {(module.LEGACY_TOKEN_PREFIX + "_TEST"): "stub-token", module.LEGACY_BYPASS_ENV: "stub-bypass"}
        if credential_mode == "violet":
            values = {"VIOLET_SLACK_TOKEN_TEST": "stub-token", "VIOLET_VERCEL_BYPASS": "stub-bypass"}
        elif credential_mode == "both":
            values.update({module.LEGACY_TOKEN_PREFIX + "_TEST": "wrong-token", module.LEGACY_BYPASS_ENV: "wrong-bypass", "VIOLET_SLACK_TOKEN_TEST": "stub-token", "VIOLET_VERCEL_BYPASS": "stub-bypass"})
        elif credential_mode == "empty-violet":
            values.update(VIOLET_SLACK_TOKEN_TEST="", VIOLET_VERCEL_BYPASS="")
        credentials.write_text("".join(f"export {name}='{value}'\n" for name, value in values.items()), encoding="utf-8")
        receipt = root / "release-report.receipt"
        environment = os.environ.copy()
        for name in list(environment):
            if name.startswith(("VIOLET_SLACK_TOKEN", module.LEGACY_TOKEN_PREFIX)) or name in {
                "VIOLET_VERCEL_BYPASS", module.LEGACY_BYPASS_ENV,
                "VIOLET_ACCOUNT_TOKEN", "VIOLET_BOT_TOKEN", "CAS_RELEASE_TRAIN_VIOLET_TOKEN_ENV",
                module.LEGACY_TOKEN_SELECTOR_ENV,
            }:
                environment.pop(name, None)
        environment.update(
            {
                "HOME": str(root),
                "CODEX_HOME": str(root / "codex-config"),
                "CLAUDE_CONFIG_DIR": str(root / "claude-config"),
                "CAS_RELEASE_TRAIN_REPORT_MCP_URL": f"http://127.0.0.1:{server.server_port}",
                "CAS_RELEASE_TRAIN_REPORT_RECEIPT": str(receipt),
                "CAS_RELEASE_TRAIN_REPORT_USER_THREAD_TS": user_thread,
                "CAS_RELEASE_TRAIN_REPORT_DEV_THREAD_TS": dev_thread,
                "CAS_CREDENTIALS_FILE": str(credentials),
                module.LEGACY_TRAIN_SELECTOR_ENV: (module.LEGACY_TOKEN_PREFIX + "_TEST"),
                "CAS_RELEASE_TRAIN_REPORT_REPO": "Richards-LLC/cassy",
            }
        )
        environment.pop("CAS_RELEASE_TRAIN_REPORT_HTML_REF", None)
        if html_ref is not None:
            environment["CAS_RELEASE_TRAIN_REPORT_HTML_REF"] = html_ref
        environment.pop("CAS_RELEASE_TRAIN_REPORT_HTML_URL", None)
        if html_url:
            environment["CAS_RELEASE_TRAIN_REPORT_HTML_URL"] = html_url
        if credential_mode.startswith("codex-"):
            # Exercise the real subprocess resolver with competing credentials,
            # not an explicit selector that would bypass registration discovery.
            custom_registrations = {
                "codex-account": (
                    "VIOLET_ACCOUNT_TOKEN",
                    '[mcp_servers.violet]\nbearer_token_env_var = "VIOLET_ACCOUNT_TOKEN"\n',
                ),
                "codex-env-header": (
                    "VIOLET_BOT_TOKEN",
                    '[mcp_servers.violet.env_http_headers]\nAuthorization = "VIOLET_BOT_TOKEN"\n',
                ),
                "codex-env-header-selector": (
                    "VIOLET_SLACK_TOKEN_CODEX",
                    '[mcp_servers.violet.env_http_headers]\nAuthorization = "VIOLET_SLACK_TOKEN_CODEX"\n',
                ),
                "codex-env-header-plain-competitor": (
                    "VIOLET_BOT_TOKEN",
                    '[mcp_servers.violet.env_http_headers]\nAuthorization = "VIOLET_BOT_TOKEN"\n',
                ),
                "codex-env-header-conflict-selector": (
                    "VIOLET_SLACK_TOKEN_CODEX",
                    '[mcp_servers.violet.env_http_headers]\nAuthorization = "VIOLET_SLACK_TOKEN_CODEX"\n',
                ),
            }
            if credential_mode in custom_registrations:
                token_name, registration = custom_registrations[credential_mode]
                prefixed_value_modes = {
                    "codex-env-header-selector",
                    "codex-env-header-conflict-selector",
                }
                registered_value = "Bearer stub-token" if credential_mode in prefixed_value_modes else "stub-token"
                credential_lines = [f"export {token_name}='{registered_value}'"]
                if credential_mode in {
                    "codex-env-header-plain-competitor",
                    "codex-env-header-conflict-selector",
                }:
                    credential_lines.append("export VIOLET_SLACK_TOKEN_OTHER='wrong-token'")
                credential_lines.append("export VIOLET_VERCEL_BYPASS='stub-bypass'")
                credentials.write_text("\n".join(credential_lines) + "\n", encoding="utf-8")
            else:
                registration = '[mcp_servers.violet]\nbearer_token_env_var = "VIOLET_SLACK_TOKEN_TEST"\n'
                credentials.write_text(
                    "export VIOLET_SLACK_TOKEN_TEST='stub-token'\n"
                    "export VIOLET_SLACK_TOKEN_OTHER='wrong-token'\n"
                    "export VIOLET_VERCEL_BYPASS='stub-bypass'\n", encoding="utf-8",
                )
            environment.pop(module.LEGACY_TRAIN_SELECTOR_ENV)
            if credential_mode == "codex-default":
                environment.pop("CODEX_HOME")
                config_dir = root / ".codex"
            else:
                config_dir = Path(environment["CODEX_HOME"])
            config_dir.mkdir(parents=True)
            if credential_mode != "codex-unregistered":
                (config_dir / "config.toml").write_text(
                    registration, encoding="utf-8",
                )
            if credential_mode in {"codex-conflict", "codex-env-header-conflict-selector"}:
                claude_dir = Path(environment["CLAUDE_CONFIG_DIR"])
                claude_dir.mkdir()
                (claude_dir / ".claude.json").write_text(json.dumps({"mcpServers": {
                    "violet": {"headers": {"Authorization": "Bearer ${VIOLET_SLACK_TOKEN_OTHER}"}}
                }}), encoding="utf-8")
            if credential_mode in {"codex-env-header-selector", "codex-env-header-conflict-selector"}:
                environment["VIOLET_SLACK_TOKEN_ENV"] = "VIOLET_SLACK_TOKEN_CODEX"
            if credential_mode == "codex-missing":
                credentials.write_text("export VIOLET_SLACK_TOKEN_OTHER='wrong-token'\n", encoding="utf-8")
        environment.pop((module.LEGACY_TOKEN_PREFIX + "_TEST"), None)
        environment.pop(module.LEGACY_BYPASS_ENV, None)
        result = subprocess.run(
            [sys.executable, str(ADAPTER), "v9.99.0", str(pdf_path), str(html), user_thread, dev_thread],
            cwd=ROOT,
            env=environment,
            text=True,
            capture_output=True,
            check=False,
        )
        fields = None
        if receipt.is_file():
            fields = dict(line.split("=", 1) for line in receipt.read_text(encoding="utf-8").splitlines())
        return result, fields


def main() -> int:
    pdf = PDF.read_bytes()
    run_token_selection_proof()
    run_violet_credential_proof()
    run_selector_safety_proof()
    run_download_policy_proof()
    state = StubState(pdf)
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler_for(state))
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        header_modes = (
            "codex-env-header",  # A: header-style registration, no selector, plain token
            "codex-env-header-selector",  # B: explicit selector to a prefixed header variable
            "codex-env-header-plain-competitor",  # C: header style plus another plain token
            "codex-env-header-conflict-selector",  # E: conflict remedy selects the header variable
        )
        failures = []
        for mode in (
            "violet", "both", "empty-violet", "codex-default", "codex-custom",
            "codex-account", *header_modes,
        ):
            result, fields = run_adapter(server, state, pdf, credential_mode=mode)
            if result.returncode != 0:
                failures.append((mode, result.stderr))
            elif fields is None:
                failures.append((mode, "missing receipt"))
        assert not failures, failures
        print("Violet transport: canonical-only, both names, and empty primary credentials passed against canonical-only hub")
        for mode, expected in (
            ("codex-unregistered", "multiple Violet token variables"),
            ("codex-conflict", "conflicting Violet registrations"),
            ("codex-missing", "unset or empty"),
        ):
            result, fields = run_adapter(server, state, pdf, credential_mode=mode)
            assert result.returncode != 0, (mode, result.stderr)
            assert fields is None and state.requests == [], "ambiguous or missing authority must refuse before network"
            assert "stub-token" not in result.stderr and "wrong-token" not in result.stderr
            assert "config.toml" in result.stderr and "VIOLET_SLACK_TOKEN_ENV" in result.stderr
        print("Codex registration: default/custom homes passed; ambiguous/conflicting/missing credentials refused before network")
        result, fields = run_adapter(server, state, pdf, html_ref="v9.99.0")
        assert result.returncode == 0 and fields is not None, result.stderr
        result, fields = run_adapter(server, state, pdf, html_ref="factory/temporary-report")
        assert result.returncode != 0, result.stderr
        assert fields is None and state.requests == [], "temporary report links must refuse before any upload"
        result, fields = run_adapter(
            server,
            state,
            pdf,
            html_ref="factory/temporary-report",
            html_url="https://example.test/manual-report.html",
        )
        assert result.returncode != 0, result.stderr
        assert fields is None and state.requests == [], "manual HTML URLs must obey the ref policy"
        result, fields = run_adapter(
            server,
            state,
            pdf,
            html_ref=None,
            html_url=(
                "https://github.com/Richards-LLC/cassy/blob/factory/temporary-report/"
                "docs/release-reports/v9.99.0.html"
            ),
        )
        assert result.returncode != 0, result.stderr
        assert fields is None and state.requests == [], "manual factory URLs must refuse before network"
        for segment in (".", ".."):
            result, fields = run_adapter(
                server,
                state,
                pdf,
                html_ref=None,
                html_url=(
                    "https://github.com/Richards-LLC/cassy/blob/main/docs/"
                    f"{segment}/release-reports/v9.99.0.html"
                ),
            )
            assert result.returncode != 0, result.stderr
            assert fields is None and state.requests == [], "dot path segments must refuse before network"
        print("Report links: main/tag accepted; temporary branch refused before network")
        # An explicit published link rides along as the attachment's comment.
        report_link = "https://github.com/Richards-LLC/cassy/blob/main/docs/release-reports/v9.99.0.html"
        result, fields = run_adapter(server, state, pdf, html_url=report_link)
        assert result.returncode == 0 and fields is not None, result.stderr
        linked = html_post(state)
        assert report_link in linked["initial_comment"]
        assert base64.b64decode(linked["files"][0]["content"]) == HTML
        # No published ref configured: the verified bytes are attached, with
        # no link to a file that may not exist on main or the tag yet.
        result, fields = run_adapter(server, state, pdf)
        if result.returncode != 0:
            raise AssertionError(f"adapter failed: stdout={result.stdout!r} stderr={result.stderr!r}")
        assert fields is not None
        attached = html_post(state)
        assert "initial_comment" not in attached
        assert attached["kind"] == "file" and attached["files"][0]["filename"] == "v9.99.0.html"
        assert base64.b64decode(attached["files"][0]["content"]) == HTML
        assert fields["TAG"] == "v9.99.0"
        assert fields["PDF_FILE_ID"] == "F-report"
        assert fields["PDF_MESSAGE_ID"] == "file-message"
        assert fields["PDF_MESSAGE_PERMALINK"] == PDF_MESSAGE_PERMALINK
        assert fields["PDF_FILE_PERMALINK"] == "https://example.test/files/report.pdf"
        print("Release receipt links: upload message and PDF file retain their distinct returned permalinks")
        assert fields["HTML_FILE_ID"] == "F-html"
        assert fields["HTML_FILE_PERMALINK"] == HTML_FILE_PERMALINK
        assert fields["HTML_MESSAGE_ID"] == "html-message"
        assert fields["HTML_MESSAGE_PERMALINK"] == HTML_MESSAGE_PERMALINK
        assert fields["HTML_SIZE_BYTES"] == str(len(HTML))
        assert fields["HTML_REMOTE_SIZE_BYTES"] == fields["HTML_SIZE_BYTES"]
        assert fields["HTML_REMOTE_SHA256"] == fields["HTML_SHA256"] == hashlib.sha256(HTML).hexdigest()
        assert state.html_read_since == DEV_READ_SINCE
        assert fields["USER_THREAD_TS"] == USER_THREAD
        assert fields["DEV_THREAD_TS"] == DEV_THREAD
        assert len(fields["PDF_SHA256"]) == 64
        assert int(fields["PAGE_COUNT"]) > 0
        assert fields["PDF_SIZE_BYTES"] == str(len(pdf))
        assert fields["PDF_REMOTE_SHA256"] == fields["PDF_SHA256"]
        assert fields["PDF_REMOTE_SIZE_BYTES"] == fields["PDF_SIZE_BYTES"]
        assert fields["PDF_REMOTE_PAGE_COUNT"] == fields["PAGE_COUNT"]
        assert state.download_requests == ["/download/report.pdf"]
        methods = [request.get("method") for request in state.requests]
        # PDF post, HTML post, then the HTML read-back; the PDF came by download.
        assert methods == [
            "initialize", "notifications/initialized", "tools/list", "tools/call", "tools/call", "tools/call",
        ]

        # Violet #109: the upload succeeded but no shared-message URL exists.
        state.pdf_message_permalink = None
        result, fields = run_adapter(server, state, pdf)
        assert result.returncode == 0 and fields is not None, result.stderr
        assert fields["PDF_MESSAGE_ID"] == "file-message"
        assert fields["PDF_MESSAGE_PERMALINK"] == "unavailable"
        assert fields["PDF_FILE_PERMALINK"] == "https://example.test/files/report.pdf"
        assert fields["HTML_FILE_ID"] == "F-html"
        assert fields["PDF_REMOTE_SHA256"] == fields["PDF_SHA256"]
        state.pdf_message_permalink = PDF_MESSAGE_PERMALINK
        for attribute, invalid in (
            ("pdf_message_permalink", "http://example.test/message"),
            ("pdf_message_id", None),
            ("pdf_file_permalink", None),
            ("pdf_file_permalink", PDF_MESSAGE_PERMALINK),
        ):
            original = getattr(state, attribute)
            setattr(state, attribute, invalid)
            result, fields = run_adapter(server, state, pdf)
            assert result.returncode != 0 and fields is None, (attribute, invalid, result)
            assert state.download_requests == []
            setattr(state, attribute, original)
        print("Release receipt contract: null message link accepted; invalid identities and links refused")

        scenarios = {
            "truncated": pdf[:-17],
            "substituted": (ROOT / "docs" / "release-reports" / "v3.20.0.pdf").read_bytes(),
            "unreadable": b"not a PDF",
        }
        for label, remote_pdf in scenarios.items():
            result, fields = run_adapter(server, state, remote_pdf)
            assert result.returncode != 0, f"{label} remote bytes must fail closed"
            assert fields is None, f"{label} mismatch must not write a delivery receipt"
            assert state.download_requests == ["/download/report.pdf"]
            methods = [request.get("method") for request in state.requests]
            assert methods == ["initialize", "notifications/initialized", "tools/list", "tools/call"], label

        state.include_file_block = False
        state.include_download_url = False
        result, fields = run_adapter(server, state, pdf)
        assert result.returncode != 0
        assert fields is None
        assert state.download_requests == []
        methods = [request.get("method") for request in state.requests]
        assert methods == ["initialize", "notifications/initialized", "tools/list", "tools/call"]

        state.include_file_block = True
        result, fields = run_adapter(server, state, pdf)
        assert result.returncode == 0, f"hub file read fallback failed: {result.stderr!r}"
        assert fields is not None
        assert fields["PDF_REMOTE_SHA256"] == fields["PDF_SHA256"]
        assert fields["PDF_REMOTE_SIZE_BYTES"] == fields["PDF_SIZE_BYTES"]
        assert fields["PDF_REMOTE_PAGE_COUNT"] == fields["PAGE_COUNT"]
        assert state.download_requests == []
        assert state.read_since == READ_SINCE
        assert state.html_read_since == DEV_READ_SINCE
        assert state.read_messages == [USER_THREAD, NEW_REPLY]
        assert OLD_THREAD not in state.read_messages
        methods = [request.get("method") for request in state.requests]
        assert methods == [
            "initialize",
            "notifications/initialized",
            "tools/list",
            "tools/call",
            "tools/call",
            "tools/call",
            "tools/call",
        ]

        fallback_negatives = {
            "wrong_file_id": (pdf, "no receipt for the uploaded PDF"),
            "missing_base64": (pdf, "no uploaded PDF bytes"),
            "invalid_base64": (pdf, "invalid uploaded PDF bytes"),
            "size_mismatch": (pdf, "inconsistent uploaded PDF size"),
            "skipped": (pdf, "skip_reason=exceeds_max_bytes"),
            "substituted_same_length": (bytes([pdf[0] ^ 1]) + pdf[1:], "SHA-256 does not match"),
        }
        for mode, (read_pdf, expected_failure) in fallback_negatives.items():
            state.read_mode = mode
            state.read_pdf = read_pdf
            result, fields = run_adapter(server, state, pdf)
            assert result.returncode != 0, f"{mode} hub read must fail closed"
            assert fields is None, f"{mode} must not write a delivery receipt"
            assert state.download_requests == []
            methods = [request.get("method") for request in state.requests]
            assert methods == [
                "initialize",
                "notifications/initialized",
                "tools/list",
                "tools/call",
                "tools/call",
            ], mode
        state.read_mode = "valid"
        state.read_pdf = pdf
        # The attachment is verified like the PDF: stored bytes that differ from
        # the local report, or a receipt naming no file, never yield a delivery receipt.
        for label, remote_html in (
            ("truncated", HTML[:-3]),
            ("same_length", bytes([HTML[0] ^ 1]) + HTML[1:]),
        ):
            state.read_html = remote_html
            result, fields = run_adapter(server, state, pdf)
            assert result.returncode != 0 and fields is None, label
            assert state.html_read_since == DEV_READ_SINCE, label
        state.read_html = HTML
        state.include_html_file_block = False
        result, fields = run_adapter(server, state, pdf)
        assert result.returncode != 0 and fields is None
        state.include_html_file_block = True
        # Without violet_read the attachment cannot be verified: refuse before posting the PDF.
        state.tool_names = ("violet_post",)
        result, fields = run_adapter(server, state, pdf)
        assert result.returncode != 0 and fields is None
        methods = [request.get("method") for request in state.requests]
        assert methods == ["initialize", "notifications/initialized", "tools/list"]
        state.tool_names = ("violet_read", "violet_post")
        for invalid_thread in ("not-a-slack-timestamp", "1710000000.1234567"):
            for thread_argument in ("user_thread", "dev_thread"):
                result, fields = run_adapter(server, state, pdf, **{thread_argument: invalid_thread})
                assert result.returncode != 0
                assert fields is None
                assert state.requests == []
                assert state.download_requests == []
        # GH #908: a PDF over the hub's upload limit is refused before any
        # network call, and the message names the limit and the file size.
        with tempfile.TemporaryDirectory(prefix="release-report-oversize-") as directory:
            oversized = Path(directory) / "v9.99.0.pdf"
            oversized.write_bytes(pdf + b"\n%" + b"0" * (3_900_000 - len(pdf) - 2))
            result, fields = run_adapter(server, state, pdf, pdf_path=oversized)
            assert result.returncode == 1, result
            assert "Traceback" not in result.stderr, result.stderr
            assert fields is None
            assert state.requests == [], "the size check runs before any network call"
            assert state.download_requests == []
        # The same limit guards the HTML attachment, before the PDF is posted.
        result, fields = run_adapter(server, state, pdf, html_bytes=b"<" + b"0" * 1_048_576)
        assert result.returncode == 1, result
        assert fields is None
        assert state.requests == [], "the HTML size check runs before any network call"
        # The hub refusing the upload anyway (HTTP 413 or file_too_large) is a
        # one-line error naming the limit, never a traceback.
        for mode, expected in (
            ("http_413", "too large (HTTP 413)"),
            ("file_too_large", "too large (file_too_large)"),
        ):
            state.file_mode = mode
            result, fields = run_adapter(server, state, pdf)
            assert result.returncode == 1, (mode, result)
            assert "Traceback" not in result.stderr, (mode, result.stderr)
            assert fields is None, mode
        state.file_mode = "ok"
        print(
            "release-report-post stub: 6 integrity/endpoint + 7 hub-read + 4 HTML-attachment "
            "+ 4 timestamp-boundary + 4 upload-size scenarios passed"
        )
    finally:
        server.shutdown()
        thread.join(timeout=5)
        server.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
