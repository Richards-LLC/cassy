"""Multi-harness headless execution adapters and recorded telemetry parsers.

Implements RFC-cas-f1a8 Section 1.3 Layer D.1 for:
- Claude Code (`claude -p --output-format stream-json --verbose`)
- Codex (`codex exec --ephemeral --json --sandbox workspace-write`) + rollout fallback
- Antigravity (`agy` isolated XDG_CONFIG_HOME transcript JSONL `PLANNER_RESPONSE`)

All adapters normalize raw tokens explicitly (`uncached_input`, `cached_input`,
`cache_creation_input`, `output`), compute USD from a versioned price table alongside
provider-reported cost, and emit agent-neutral `agent/trajectory.json` and `result.json`.
"""

from __future__ import annotations

import json
import os
import subprocess
import time
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from typing import Callable

PRICE_TABLE_VERSION = "2026-12-18"

PRICE_TABLE: dict[str, dict[str, float]] = {
    "claude-sonnet-4": {"uncached_input": 3.0, "cached_input": 0.30, "cache_creation_input": 3.75, "output": 15.0},
    "claude-opus-4": {"uncached_input": 15.0, "cached_input": 1.50, "cache_creation_input": 18.75, "output": 75.0},
    "claude-haiku-4": {"uncached_input": 0.80, "cached_input": 0.08, "cache_creation_input": 1.0, "output": 4.0},
    "gpt-5": {"uncached_input": 2.50, "cached_input": 0.25, "cache_creation_input": 0.0, "output": 10.0},
    "gpt-6": {"uncached_input": 2.50, "cached_input": 0.25, "cache_creation_input": 0.0, "output": 10.0},
    "o3": {"uncached_input": 2.00, "cached_input": 0.50, "cache_creation_input": 0.0, "output": 8.0},
    "o4-mini": {"uncached_input": 1.10, "cached_input": 0.275, "cache_creation_input": 0.0, "output": 4.40},
    "gemini-4": {"uncached_input": 1.25, "cached_input": 0.3125, "cache_creation_input": 0.0, "output": 10.0},
    "gemini-3-flash": {"uncached_input": 0.15, "cached_input": 0.0375, "cache_creation_input": 0.0, "output": 0.60},
    "gemini-2.5-pro": {"uncached_input": 1.25, "cached_input": 0.3125, "cache_creation_input": 0.0, "output": 10.0},
}

STRIPPED_ENV_PREFIXES = ("CAS_", "CASSY_", "CLAUDE_", "CODEX_", "ANTIGRAVITY_")

DEFAULT_MODELS: dict[str, str] = {
    "claude": "claude-sonnet-4",
    "codex": "gpt-5",
    "agy": "gemini-4-neon-xhigh",
}


class AdapterError(RuntimeError):
    """Raised when an adapter receives an unsupported harness or malformed stream."""


def default_model_for_harness(harness: str) -> str:
    key = harness.strip().lower()
    model = DEFAULT_MODELS.get(key)
    if model is None:
        raise AdapterError(f"unsupported harness {harness!r}; expected one of {tuple(DEFAULT_MODELS)}")
    return model


def lookup_price_rates(model: str | None) -> dict[str, float] | None:
    if not model:
        return None
    normalized = model.strip().lower()
    if normalized in PRICE_TABLE:
        return PRICE_TABLE[normalized]
    for prefix in sorted(PRICE_TABLE, key=len, reverse=True):
        if normalized.startswith(prefix):
            return PRICE_TABLE[prefix]
    return None


@dataclass
class TokenUsage:
    """Explicit normalized token counts and versioned USD cost accounting."""

    uncached_input: int = 0
    cached_input: int = 0
    cache_creation_input: int = 0
    output: int = 0
    provider_cost_usd: float | None = None
    price_table_version: str = PRICE_TABLE_VERSION

    @property
    def total_input(self) -> int:
        return self.uncached_input + self.cached_input + self.cache_creation_input

    def compute_cost_usd(self, model: str | None) -> float | None:
        rates = lookup_price_rates(model)
        if rates is None:
            return None
        usd = (
            (self.uncached_input * rates["uncached_input"])
            + (self.cached_input * rates["cached_input"])
            + (self.cache_creation_input * rates["cache_creation_input"])
            + (self.output * rates["output"])
        ) / 1_000_000.0
        return round(usd, 6)

    def effective_cost_usd(self, model: str | None) -> float | None:
        computed = self.compute_cost_usd(model)
        if computed is not None:
            return computed
        return self.provider_cost_usd

    def to_dict(self, model: str | None = None) -> dict:
        computed = self.compute_cost_usd(model)
        return {
            "uncached_input": self.uncached_input,
            "cached_input": self.cached_input,
            "cache_creation_input": self.cache_creation_input,
            "total_input": self.total_input,
            "output": self.output,
            "computed_cost_usd": computed,
            "provider_cost_usd": self.provider_cost_usd,
            "cost_usd": computed if computed is not None else self.provider_cost_usd,
            "price_table_version": self.price_table_version,
        }


@dataclass
class TrajectoryResult:
    """Agent-neutral normalized execution output for one trial."""

    harness: str
    model: str | None
    steps: list[dict] = field(default_factory=list)
    final_response: str = ""
    usage: TokenUsage = field(default_factory=TokenUsage)
    exit_code: int | None = 0
    elapsed_seconds: float | None = None
    error: str | None = None
    raw_events_count: int = 0

    def to_trajectory_dict(self) -> dict:
        return {
            "schema_version": "cas_eval.trajectory.v1",
            "harness": self.harness,
            "model": self.model,
            "exit_code": self.exit_code,
            "elapsed_seconds": self.elapsed_seconds,
            "error": self.error,
            "usage": self.usage.to_dict(self.model),
            "steps": self.steps,
            "final_response": self.final_response,
        }

    def to_agent_result_dict(self) -> dict:
        usage_dict = self.usage.to_dict(self.model)
        return {
            "n_input_tokens": self.usage.total_input,
            "n_uncached_input_tokens": self.usage.uncached_input,
            "n_cache_tokens": self.usage.cached_input,
            "n_cache_creation_tokens": self.usage.cache_creation_input,
            "n_output_tokens": self.usage.output,
            "cost_usd": usage_dict["cost_usd"],
            "computed_cost_usd": usage_dict["computed_cost_usd"],
            "provider_cost_usd": usage_dict["provider_cost_usd"],
            "price_table_version": self.usage.price_table_version,
        }


def isolated_agent_env(
    agent_dir: Path | str,
    *,
    proxy_port: int | None = None,
    base_env: dict[str, str] | None = None,
) -> dict[str, str]:
    """Return isolated harness environment stripped of host factory variables."""
    root = Path(agent_dir).resolve()
    root.mkdir(parents=True, exist_ok=True)
    source = dict(os.environ if base_env is None else base_env)
    env = {k: v for k, v in source.items() if not k.startswith(STRIPPED_ENV_PREFIXES)}
    env["HOME"] = str(root)
    env["XDG_CONFIG_HOME"] = str(root / "xdg")
    env["CODEX_HOME"] = str(root / "codex")
    env["CLAUDE_CONFIG_DIR"] = str(root / "claude")
    env["AGY_CLI_DISABLE_AUTO_UPDATE"] = "true"
    env["NO_COLOR"] = "1"
    if proxy_port is not None:
        proxy_url = f"http://127.0.0.1:{int(proxy_port)}"
        env["HTTP_PROXY"] = proxy_url
        env["HTTPS_PROXY"] = proxy_url
        env["http_proxy"] = proxy_url
        env["https_proxy"] = proxy_url
        env["NO_PROXY"] = "localhost,127.0.0.1"
    else:
        for key in ("HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"):
            env.pop(key, None)
    return env


def _iter_jsonl(text: str) -> list[dict]:
    events: list[dict] = []
    for line in text.splitlines():
        stripped = line.strip()
        if not stripped:
            continue
        try:
            parsed = json.loads(stripped)
        except json.JSONDecodeError:
            continue
        if isinstance(parsed, dict):
            events.append(parsed)
    return events


class ClaudeAdapter:
    """Headless adapter for Claude Code (`claude -p --output-format stream-json --verbose`)."""

    harness = "claude"

    def build_command(self, model: str, *, extra_args: tuple[str, ...] = ()) -> list[str]:
        return [
            "claude",
            "-p",
            "--model",
            model,
            "--output-format",
            "stream-json",
            "--verbose",
            "--permission-mode",
            "bypassPermissions",
            *extra_args,
        ]

    def parse_output(self, stream_text: str, *, model: str | None = None) -> TrajectoryResult:
        events = _iter_jsonl(stream_text)
        steps: list[dict] = []
        by_message_id: dict[str, tuple[int, int, int, int]] = {}
        observed_model = model
        final_response = ""
        result_usage: tuple[int, int, int, int] | None = None
        provider_cost: float | None = None
        error: str | None = None

        for idx, event in enumerate(events):
            etype = event.get("type")
            if etype == "assistant":
                msg = event.get("message") if isinstance(event.get("message"), dict) else {}
                if isinstance(msg.get("model"), str):
                    observed_model = msg["model"]
                usage = msg.get("usage") if isinstance(msg.get("usage"), dict) else None
                msg_id = str(msg.get("id") or f"msg-{idx}")
                if usage and "input_tokens" in usage and "output_tokens" in usage:
                    by_message_id[msg_id] = (
                        int(usage.get("input_tokens") or 0),
                        int(usage.get("cache_read_input_tokens") or 0),
                        int(usage.get("cache_creation_input_tokens") or 0),
                        int(usage.get("output_tokens") or 0),
                    )
                content = msg.get("content") if isinstance(msg.get("content"), list) else []
                text_parts: list[str] = []
                tool_calls: list[dict] = []
                for block in content:
                    if not isinstance(block, dict):
                        continue
                    btype = block.get("type")
                    if btype == "text" and isinstance(block.get("text"), str):
                        text_parts.append(block["text"])
                    elif btype == "tool_use":
                        tool_calls.append(
                            {
                                "id": block.get("id"),
                                "name": block.get("name"),
                                "input": block.get("input"),
                            }
                        )
                if text_parts or tool_calls:
                    joined = "\n".join(text_parts).strip()
                    if joined:
                        final_response = joined
                    steps.append({"role": "assistant", "text": joined, "tool_calls": tool_calls})
            elif etype == "user":
                msg = event.get("message") if isinstance(event.get("message"), dict) else {}
                content = msg.get("content") if isinstance(msg.get("content"), list) else []
                tool_results = [
                    {
                        "tool_use_id": b.get("tool_use_id"),
                        "is_error": bool(b.get("is_error")),
                        "content": b.get("content"),
                    }
                    for b in content
                    if isinstance(b, dict) and b.get("type") == "tool_result"
                ]
                if tool_results:
                    steps.append({"role": "tool", "tool_results": tool_results})
            elif etype == "result":
                if event.get("is_error"):
                    error = str(event.get("result") or event.get("error") or "claude result error")
                if isinstance(event.get("result"), str) and event["result"].strip():
                    final_response = event["result"].strip()
                if isinstance(event.get("total_cost_usd"), (int, float)):
                    provider_cost = float(event["total_cost_usd"])
                usage = event.get("usage") if isinstance(event.get("usage"), dict) else None
                if usage:
                    result_usage = (
                        int(usage.get("input_tokens") or 0),
                        int(usage.get("cache_read_input_tokens") or 0),
                        int(usage.get("cache_creation_input_tokens") or 0),
                        int(usage.get("output_tokens") or 0),
                    )

        if result_usage is not None and any(result_usage):
            uncached, cached, cache_create, output = result_usage
        else:
            uncached = sum(u[0] for u in by_message_id.values())
            cached = sum(u[1] for u in by_message_id.values())
            cache_create = sum(u[2] for u in by_message_id.values())
            output = sum(u[3] for u in by_message_id.values())

        return TrajectoryResult(
            harness=self.harness,
            model=observed_model,
            steps=steps,
            final_response=final_response,
            usage=TokenUsage(
                uncached_input=uncached,
                cached_input=cached,
                cache_creation_input=cache_create,
                output=output,
                provider_cost_usd=provider_cost,
            ),
            error=error,
            raw_events_count=len(events),
        )


class CodexAdapter:
    """Headless adapter for Codex CLI (`codex exec --ephemeral --json`) with rollout fallback."""

    harness = "codex"

    def build_command(
        self,
        model: str,
        tree_dir: Path | str,
        final_output_path: Path | str,
        *,
        sandbox: str = "workspace-write",
        extra_args: tuple[str, ...] = (),
    ) -> list[str]:
        return [
            "codex",
            "exec",
            "--ephemeral",
            "--json",
            "-m",
            model,
            "--sandbox",
            sandbox,
            "-C",
            str(tree_dir),
            "-o",
            str(final_output_path),
            *extra_args,
            "-",
        ]

    def parse_output(
        self,
        stream_text: str,
        *,
        rollout_text: str | None = None,
        final_text: str | None = None,
        model: str | None = None,
    ) -> TrajectoryResult:
        events = _iter_jsonl(stream_text)
        steps: list[dict] = []
        observed_model = model
        final_response = (final_text or "").strip()
        uncached_total = 0
        cached_total = 0
        output_total = 0
        saw_cli_usage = False
        error: str | None = None

        for event in events:
            if isinstance(event.get("model"), str):
                observed_model = event["model"]
            etype = event.get("type")
            if etype == "turn.completed" or ("usage" in event and isinstance(event["usage"], dict)):
                usage = event.get("usage")
                if isinstance(usage, dict) and "input_tokens" in usage and "output_tokens" in usage:
                    saw_cli_usage = True
                    inp = int(usage.get("input_tokens") or 0)
                    cached = int(usage.get("cached_input_tokens") or 0)
                    out = int(usage.get("output_tokens") or 0)
                    uncached_total += max(inp - cached, 0)
                    cached_total += cached
                    output_total += out
            elif etype in ("item.completed", "item.started"):
                item = event.get("item") if isinstance(event.get("item"), dict) else {}
                itype = item.get("type")
                if etype == "item.completed" and itype == "agent_message":
                    text = str(item.get("text") or "").strip()
                    if text:
                        final_response = text
                        steps.append({"role": "assistant", "text": text, "tool_calls": []})
                elif etype == "item.completed" and itype in ("command_execution", "mcp_tool_call", "file_change"):
                    steps.append(
                        {
                            "role": "tool",
                            "tool_type": itype,
                            "command": item.get("command"),
                            "exit_code": item.get("exit_code"),
                            "output": item.get("aggregated_output") or item.get("output"),
                        }
                    )
            elif etype in ("turn.failed", "error"):
                err_obj = event.get("error")
                error = err_obj.get("message") if isinstance(err_obj, dict) else str(err_obj or event.get("message") or "codex error")

        if not saw_cli_usage and rollout_text:
            rollout_events = _iter_jsonl(rollout_text)
            max_inp = max_cached = max_out = 0
            for rev in rollout_events:
                payload = rev.get("payload") if isinstance(rev.get("payload"), dict) else {}
                if rev.get("type") == "turn_context" and isinstance(payload.get("model"), str):
                    observed_model = payload["model"]
                if rev.get("type") == "event_msg" and payload.get("type") == "token_count":
                    info = payload.get("info") if isinstance(payload.get("info"), dict) else {}
                    tot = info.get("total_token_usage") if isinstance(info.get("total_token_usage"), dict) else {}
                    if "input_tokens" in tot and "output_tokens" in tot:
                        max_inp = max(max_inp, int(tot.get("input_tokens") or 0))
                        max_cached = max(max_cached, int(tot.get("cached_input_tokens") or 0))
                        max_out = max(max_out, int(tot.get("output_tokens") or 0))
            uncached_total = max(max_inp - max_cached, 0)
            cached_total = max_cached
            output_total = max_out

        return TrajectoryResult(
            harness=self.harness,
            model=observed_model,
            steps=steps,
            final_response=final_response,
            usage=TokenUsage(
                uncached_input=uncached_total,
                cached_input=cached_total,
                cache_creation_input=0,
                output=output_total,
            ),
            error=error,
            raw_events_count=len(events),
        )


def _parse_agy_usage(obj: dict | None) -> tuple[int, int, int, int] | None:
    if not isinstance(obj, dict):
        return None
    has_any = any(
        key in obj
        for key in (
            "input_tokens",
            "output_tokens",
            "cache_read_tokens",
            "cache_read_input_tokens",
            "cached_input_tokens",
            "cache_creation_tokens",
            "cache_creation_input_tokens",
        )
    )
    if not has_any:
        return None
    uncached = int(obj.get("input_tokens") or 0)
    cached = int(
        obj.get("cache_read_tokens")
        if obj.get("cache_read_tokens") is not None
        else (
            obj.get("cache_read_input_tokens")
            if obj.get("cache_read_input_tokens") is not None
            else (obj.get("cached_input_tokens") or 0)
        )
    )
    cache_create = int(
        obj.get("cache_creation_tokens")
        if obj.get("cache_creation_tokens") is not None
        else (obj.get("cache_creation_input_tokens") or 0)
    )
    output = int(obj.get("output_tokens") or 0)
    return (uncached, cached, cache_create, output)


def extract_agy_stream_info(stream_text: str) -> dict:
    """Extract conversation metadata, steps, usage, and terminal status from agy stream-json or json output."""
    events = _iter_jsonl(stream_text)
    if not events:
        stripped = stream_text.strip()
        if stripped.startswith("{"):
            try:
                parsed = json.loads(stripped)
            except json.JSONDecodeError:
                parsed = None
            if isinstance(parsed, dict):
                events = [parsed]

    is_stream = False
    has_result = False
    conversation_id: str | None = None
    observed_model: str | None = None
    status: str | None = None
    result_response = ""
    result_error: str | None = None
    result_usage: tuple[int, int, int, int] | None = None
    denied_actions: list = []

    step_order: list[int] = []
    step_records: dict[int, dict] = {}
    step_usage_by_index: dict[int, tuple[int, int, int, int]] = {}
    last_step_error: str | None = None

    for idx, event in enumerate(events):
        ev_kind = event.get("event")
        if isinstance(event.get("conversation_id"), str) and event["conversation_id"].strip():
            conversation_id = event["conversation_id"].strip()
        if isinstance(event.get("model"), str) and event["model"].strip():
            observed_model = event["model"].strip()

        if ev_kind == "init":
            is_stream = True
            init_obj = event.get("init") if isinstance(event.get("init"), dict) else {}
            if isinstance(init_obj.get("conversation_id"), str) and init_obj["conversation_id"].strip():
                conversation_id = init_obj["conversation_id"].strip()
            if isinstance(init_obj.get("model"), str) and init_obj["model"].strip():
                observed_model = init_obj["model"].strip()
            continue

        if ev_kind == "step_update":
            is_stream = True
            su = event.get("step_update") if isinstance(event.get("step_update"), dict) else event
            if isinstance(su.get("conversation_id"), str) and su["conversation_id"].strip():
                conversation_id = su["conversation_id"].strip()
            if isinstance(su.get("model"), str) and su["model"].strip():
                observed_model = su["model"].strip()
            raw_step_idx = su.get("step_index")
            step_idx = int(raw_step_idx) if isinstance(raw_step_idx, int) and not isinstance(raw_step_idx, bool) else idx
            rec = step_records.get(step_idx)
            if rec is None:
                rec = {
                    "step_index": step_idx,
                    "step_type": None,
                    "state": None,
                    "text_deltas": [],
                    "full_text": None,
                    "tool_name": None,
                    "tool_info": None,
                    "tool_calls": [],
                }
                step_records[step_idx] = rec
                step_order.append(step_idx)

            if isinstance(su.get("step_type"), str) and su["step_type"].strip():
                rec["step_type"] = su["step_type"].strip()
            raw_state = su.get("state") if su.get("state") is not None else su.get("status")
            if isinstance(raw_state, str) and raw_state.strip():
                rec["state"] = raw_state.strip()
            if isinstance(su.get("text_delta"), str) and su["text_delta"]:
                rec["text_deltas"].append(su["text_delta"])
            for text_key in ("text", "content"):
                if isinstance(su.get(text_key), str) and su[text_key]:
                    rec["full_text"] = su[text_key]
            if isinstance(su.get("tool_name"), str) and su["tool_name"].strip():
                rec["tool_name"] = su["tool_name"].strip()
            if su.get("tool_info") is not None:
                rec["tool_info"] = su["tool_info"]
            if isinstance(su.get("tool_calls"), list) and su["tool_calls"]:
                rec["tool_calls"] = list(su["tool_calls"])

            su_usage = _parse_agy_usage(su.get("usage") if isinstance(su.get("usage"), dict) else su)
            if su_usage is not None:
                step_usage_by_index[step_idx] = su_usage

            state_lower = (rec["state"] or "").lower()
            if su.get("error"):
                last_step_error = str(su["error"]).strip()
            elif state_lower in ("error", "failed"):
                last_step_error = f"agy step {step_idx} {rec['state']}"
            elif state_lower == "done":
                last_step_error = None
            continue

        is_result_event = ev_kind == "result"
        is_direct_envelope = (
            ev_kind is None
            and "conversation_id" in event
            and isinstance(event.get("status"), str)
        )
        if is_result_event or is_direct_envelope:
            is_stream = True
            has_result = True
            res = (
                event.get("result")
                if is_result_event and isinstance(event.get("result"), dict)
                else event
            )
            if isinstance(res.get("conversation_id"), str) and res["conversation_id"].strip():
                conversation_id = res["conversation_id"].strip()
            if isinstance(res.get("model"), str) and res["model"].strip():
                observed_model = res["model"].strip()
            if isinstance(res.get("status"), str) and res["status"].strip():
                status = res["status"].strip()
            if isinstance(res.get("response"), str) and res["response"].strip():
                result_response = res["response"].strip()
            if isinstance(res.get("denied_actions"), list) and res["denied_actions"]:
                denied_actions = list(res["denied_actions"])
            parsed_res_usage = _parse_agy_usage(res.get("usage") if isinstance(res.get("usage"), dict) else res)
            if parsed_res_usage is not None:
                result_usage = parsed_res_usage
            err_detail = str(res.get("error") or "").strip()
            if status is not None and status.upper() != "SUCCESS":
                result_error = err_detail or f"agy result status {status}"
            elif err_detail:
                result_error = err_detail
            else:
                result_error = None
            continue

    steps: list[dict] = []
    last_step_text = ""
    for step_idx in step_order:
        rec = step_records[step_idx]
        text = rec["full_text"] if rec["full_text"] is not None else "".join(rec["text_deltas"])
        step_type_upper = (rec["step_type"] or "").upper()
        is_tool = bool(
            rec["tool_name"]
            or rec["tool_info"] is not None
            or step_type_upper in ("GENERIC", "TOOL", "TOOL_CALL", "TOOL_RESULT")
        )
        if is_tool:
            step_entry: dict = {
                "role": "tool",
                "step_index": step_idx,
                "tool": rec["tool_name"] or rec["step_type"] or "tool",
            }
            if rec["step_type"]:
                step_entry["step_type"] = rec["step_type"]
            if rec["state"]:
                step_entry["state"] = rec["state"]
            if rec["tool_info"] is not None:
                step_entry["tool_info"] = rec["tool_info"]
            if text:
                step_entry["content"] = text
            steps.append(step_entry)
        else:
            if text.strip() and not rec["tool_calls"]:
                last_step_text = text.strip()
            step_entry = {
                "role": "assistant",
                "step_index": step_idx,
                "text": text,
                "tool_calls": rec["tool_calls"],
            }
            if rec["step_type"]:
                step_entry["step_type"] = rec["step_type"]
            if rec["state"]:
                step_entry["state"] = rec["state"]
            steps.append(step_entry)

    if denied_actions:
        steps.append({"role": "tool", "tool": "denied_actions", "denied_actions": denied_actions})

    if result_usage is not None and any(result_usage):
        usage_tuple = result_usage
    else:
        usage_tuple = (
            sum(u[0] for u in step_usage_by_index.values()),
            sum(u[1] for u in step_usage_by_index.values()),
            sum(u[2] for u in step_usage_by_index.values()),
            sum(u[3] for u in step_usage_by_index.values()),
        )

    if has_result:
        error = result_error
    elif is_stream:
        error = last_step_error or "incomplete agy stream-json output (missing result event)"
    else:
        error = None

    return {
        "is_stream": is_stream,
        "has_result": has_result,
        "conversation_id": conversation_id,
        "model": observed_model,
        "status": status,
        "response": result_response or last_step_text,
        "result_response": result_response,
        "error": error,
        "usage": usage_tuple,
        "steps": steps,
        "denied_actions": denied_actions,
        "raw_events_count": len(events),
    }


def _safe_agy_transcript_under(brain: Path, conv_dir: Path) -> Path | None:
    if conv_dir.is_symlink() or not conv_dir.is_dir():
        return None
    sys_gen = conv_dir / ".system_generated"
    logs = sys_gen / "logs"
    transcript = logs / "transcript.jsonl"
    for path in (conv_dir, sys_gen, logs, transcript):
        if path.is_symlink():
            return None
    if not transcript.is_file():
        return None
    try:
        resolved = transcript.resolve(strict=True)
    except OSError:
        return None
    if not resolved.is_relative_to(brain) or not resolved.is_file():
        return None
    return resolved


def find_agy_transcript(
    agent_home: Path | str,
    conversation_id: str | None = None,
) -> Path | None:
    """Locate `<HOME>/.gemini/antigravity-cli/brain/<conv_id>/.system_generated/logs/transcript.jsonl`.

    Enforces strict resolve() containment under `brain/` and rejects symlinks or path traversal.
    When `conversation_id` is absent, falls back to the newest regular transcript under `brain/`.
    """
    home = Path(agent_home)
    gemini_dir = home / ".gemini"
    state_dir = gemini_dir / "antigravity-cli"
    brain_raw = state_dir / "brain"
    for path in (gemini_dir, state_dir, brain_raw):
        if path.is_symlink():
            return None
    if not brain_raw.is_dir():
        return None
    try:
        brain = brain_raw.resolve(strict=True)
    except OSError:
        return None

    if conversation_id is not None and conversation_id != "":
        cid = str(conversation_id).strip()
        if not cid or cid in (".", "..") or "/" in cid or "\\" in cid or "\x00" in cid:
            return None
        return _safe_agy_transcript_under(brain, brain / cid)

    candidates: list[tuple[int, str, Path]] = []
    try:
        entries = list(brain.iterdir())
    except OSError:
        return None
    for entry in entries:
        resolved = _safe_agy_transcript_under(brain, entry)
        if resolved is None:
            continue
        try:
            mtime_ns = resolved.stat().st_mtime_ns
        except OSError:
            continue
        candidates.append((mtime_ns, str(resolved), resolved))
    if not candidates:
        return None
    candidates.sort(key=lambda item: (item[0], item[1]))
    return candidates[-1][2]


class AgyAdapter:
    """Headless adapter for Antigravity (`agy` print mode + transcript JSONL `PLANNER_RESPONSE`)."""

    harness = "agy"

    def build_command(
        self,
        model: str,
        *,
        prompt: str | None = None,
        extra_args: tuple[str, ...] = (),
    ) -> list[str]:
        cmd = [
            "agy",
            "--model",
            model,
            "--no-server",
            "--output-format",
            "stream-json",
            "--dangerously-skip-permissions",
        ]
        if prompt is not None:
            cmd.append(f"-p={prompt}")
        cmd.extend(extra_args)
        return cmd

    def parse_output(
        self,
        transcript_text: str,
        *,
        stream_text: str | None = None,
        model: str | None = None,
    ) -> TrajectoryResult:
        """Parse Antigravity transcript.jsonl (PLANNER_RESPONSE & GENERIC) and/or stream-json NDJSON.

        Matches crates/cas-factory-runtime/src/factory/daemon/runtime/quality_turns.rs:1029-1033
        and status_tests.rs:1414-1419 where `input_tokens` and `cache_read_tokens` are separate
        fields on PLANNER_RESPONSE (so total_input = input_tokens + cache_read_tokens).
        """
        events = _iter_jsonl(transcript_text)
        steps: list[dict] = []
        observed_model: str | None = None
        final_response = ""
        by_step_index: dict[int, tuple[int, int, int]] = {}
        error: str | None = None
        saw_transcript_event = False

        for idx, event in enumerate(events):
            etype = event.get("type")
            status = str(event.get("status") or "")
            if etype in ("ERROR_MESSAGE", "ERROR", "error"):
                saw_transcript_event = True
                error = str(event.get("error") or event.get("content") or "agy error")
                continue
            if etype == "PLANNER_RESPONSE":
                saw_transcript_event = True
                if status.lower() in ("error", "failed") or event.get("error"):
                    error = str(event.get("error") or event.get("content") or f"agy planner {status}")
                elif status == "DONE":
                    error = None
                if isinstance(event.get("model"), str) and event["model"].strip():
                    observed_model = event["model"].strip()
                step_idx = int(event.get("step_index") if event.get("step_index") is not None else idx)
                if "input_tokens" in event and "output_tokens" in event:
                    uncached = int(event.get("input_tokens") or 0)
                    cached = int(event.get("cache_read_tokens") or 0)
                    out = int(event.get("output_tokens") or 0)
                    by_step_index[step_idx] = (uncached, cached, out)
                content = event.get("content")
                text = content if isinstance(content, str) else ""
                tool_calls = event.get("tool_calls") if isinstance(event.get("tool_calls"), list) else []
                if text.strip() and not tool_calls:
                    final_response = text.strip()
                steps.append(
                    {
                        "role": "assistant",
                        "step_index": step_idx,
                        "text": text,
                        "tool_calls": tool_calls,
                        "created_at": event.get("created_at"),
                    }
                )
            elif etype == "GENERIC" and status == "DONE":
                saw_transcript_event = True
                steps.append(
                    {
                        "role": "tool",
                        "step_index": event.get("step_index"),
                        "tool": event.get("tool") or event.get("name"),
                        "content": event.get("content"),
                    }
                )

        if not saw_transcript_event:
            primary_stream_text = stream_text if stream_text is not None else transcript_text
            stream_info = extract_agy_stream_info(primary_stream_text)
            if stream_info["is_stream"]:
                uncached_s, cached_s, cache_create_s, output_s = stream_info["usage"]
                return TrajectoryResult(
                    harness=self.harness,
                    model=stream_info["model"] or model,
                    steps=stream_info["steps"],
                    final_response=stream_info["response"],
                    usage=TokenUsage(
                        uncached_input=uncached_s,
                        cached_input=cached_s,
                        cache_creation_input=cache_create_s,
                        output=output_s,
                    ),
                    error=stream_info["error"],
                    raw_events_count=stream_info["raw_events_count"],
                )

        uncached_total = sum(v[0] for v in by_step_index.values())
        cached_total = sum(v[1] for v in by_step_index.values())
        cache_create_total = 0
        output_total = sum(v[2] for v in by_step_index.values())
        raw_events_count = len(events)

        if stream_text is not None:
            stream_info = extract_agy_stream_info(stream_text)
            if stream_info["is_stream"]:
                raw_events_count += stream_info["raw_events_count"]
                if observed_model is None and stream_info["model"]:
                    observed_model = stream_info["model"]
                if stream_info["error"]:
                    error = stream_info["error"]
                if stream_info["result_response"]:
                    final_response = stream_info["result_response"]
                elif not final_response and stream_info["response"]:
                    final_response = stream_info["response"]
                if uncached_total == 0 and cached_total == 0 and output_total == 0 and any(stream_info["usage"]):
                    uncached_total, cached_total, cache_create_total, output_total = stream_info["usage"]
                if not steps and stream_info["steps"]:
                    steps = list(stream_info["steps"])
                elif stream_info["denied_actions"]:
                    steps.append({"role": "tool", "tool": "denied_actions", "denied_actions": stream_info["denied_actions"]})

        return TrajectoryResult(
            harness=self.harness,
            model=observed_model or model,
            steps=steps,
            final_response=final_response,
            usage=TokenUsage(
                uncached_input=uncached_total,
                cached_input=cached_total,
                cache_creation_input=cache_create_total,
                output=output_total,
            ),
            error=error,
            raw_events_count=raw_events_count,
        )


ADAPTERS = {
    "claude": ClaudeAdapter,
    "codex": CodexAdapter,
    "agy": AgyAdapter,
}


def get_adapter(harness: str):
    key = harness.strip().lower()
    cls = ADAPTERS.get(key)
    if cls is None:
        raise AdapterError(f"unsupported harness {harness!r}; expected one of {tuple(ADAPTERS)}")
    return cls()


def run_adapter_command(
    harness: str,
    argv: list[str],
    *,
    prompt: str,
    cwd: Path,
    env: dict[str, str],
    timeout_sec: int = 1800,
    model: str | None = None,
    transcript_path: Path | None = None,
    final_output_path: Path | None = None,
    runner: Callable[..., subprocess.CompletedProcess] | None = None,
) -> TrajectoryResult:
    """Execute a harness CLI (typically wrapped by containment.build_agent_command) and parse telemetry."""
    adapter = get_adapter(harness)
    harness_key = adapter.harness
    started = time.monotonic()
    exec_fn = runner or subprocess.run
    has_inline_prompt = any(isinstance(arg, str) and arg.startswith("-p=") for arg in argv)
    stdin_input = None if (harness_key == "agy" and has_inline_prompt) else prompt
    try:
        proc = exec_fn(
            argv,
            input=stdin_input,
            cwd=str(cwd),
            env=env,
            capture_output=True,
            text=True,
            timeout=timeout_sec,
        )
        elapsed = round(time.monotonic() - started, 3)
        stdout = proc.stdout or ""
        if harness_key == "agy":
            resolved_transcript = transcript_path
            if resolved_transcript is None:
                stream_info = extract_agy_stream_info(stdout)
                agent_home = env.get("HOME")
                if agent_home:
                    resolved_transcript = find_agy_transcript(
                        agent_home,
                        conversation_id=stream_info["conversation_id"],
                    )
            if resolved_transcript is not None and resolved_transcript.is_file():
                result = adapter.parse_output(
                    resolved_transcript.read_text(encoding="utf-8", errors="replace"),
                    stream_text=stdout,
                    model=model,
                )
            else:
                result = adapter.parse_output(stdout, model=model)
        elif harness_key == "codex":
            final_txt = (
                final_output_path.read_text(encoding="utf-8", errors="replace")
                if final_output_path is not None and final_output_path.is_file()
                else None
            )
            result = adapter.parse_output(stdout, final_text=final_txt, model=model)
        else:
            result = adapter.parse_output(stdout, model=model)
        result.exit_code = proc.returncode
        result.elapsed_seconds = elapsed
        if proc.returncode != 0 and not result.error:
            result.error = f"exit {proc.returncode}: {(proc.stderr or stdout).strip()[-400:]}"
        return result
    except subprocess.TimeoutExpired:
        return TrajectoryResult(
            harness=harness,
            model=model,
            exit_code=None,
            elapsed_seconds=round(time.monotonic() - started, 3),
            error=f"timeout after {timeout_sec} s",
        )


def write_trial_artifacts(
    trial_dir: Path | str,
    *,
    trial_name: str,
    task_name: str,
    task_path: Path | str,
    task_checksum: str,
    trajectory: TrajectoryResult,
    verifier_rewards: dict[str, float] | None = None,
    evaluator_definitions: list[dict] | None = None,
    setup_name: str | None = None,
    started_at: str | None = None,
    finished_at: str | None = None,
) -> dict:
    """Write agent-neutral agent/trajectory.json and result.json for verdict.py and judges.py."""
    root = Path(trial_dir).resolve()
    (root / "agent").mkdir(parents=True, exist_ok=True)
    (root / "verifier").mkdir(parents=True, exist_ok=True)

    traj_doc = trajectory.to_trajectory_dict()
    (root / "agent" / "trajectory.json").write_text(json.dumps(traj_doc, indent=2) + "\n", encoding="utf-8")

    now = datetime.now(timezone.utc).isoformat(timespec="seconds")
    result = {
        "trial_name": trial_name,
        "task_name": task_name,
        "task_id": {"path": str(task_path)},
        "task_checksum": task_checksum,
        "runner": "native",
        "runner_id": f"cas_eval:{trajectory.harness}",
        "setup": setup_name,
        "started_at": started_at or now,
        "finished_at": finished_at or now,
        "agent_info": {"name": trajectory.harness, "model": trajectory.model},
        "agent_result": trajectory.to_agent_result_dict(),
        "agent_execution": {
            "started_at": started_at or now,
            "finished_at": finished_at or now,
            "elapsed_seconds": trajectory.elapsed_seconds,
        },
        "exception_info": {"exception_type": "AgentError", "message": trajectory.error} if trajectory.error else None,
        "verifier_result": {"rewards": verifier_rewards} if verifier_rewards is not None else None,
        "evaluator_definitions": evaluator_definitions,
    }
    (root / "result.json").write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    return result
