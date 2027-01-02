# Slack posting runbook — publish through Violet

`docs/RELEASE_SLACK_RUBRIC.md` owns content and thread shape. Use only the
Violet hub/bot for Slack reads and writes: `violet.violet_read` and
`violet.violet_post`. A supervisor handoff uses the same hub.

**Target:** `#cassy-internal` (`C0B44GUKDK2`); pass the name `cassy-internal`.
Never use a production post as a transport probe. During an operational embargo,
use read-only preflight on the designated test channel or DM; any test write
needs explicit authorization.
A previous `Connected` result proves neither current access nor delivery.

## Preflight and transport

Use the builtin [violet](../cas-cli/src/builtins/skills/violet/SKILL.md)
for the live transport contract and its registration reference for setup.

1. Require authenticated `tools/list` to include `violet_read` and
   `violet_post`. An unauthenticated list or server
   status is insufficient.
2. Call `violet.violet_read` on the rubric channel with explicit RFC3339 `since` and
   bounded `max_messages` to prove membership and deduplicate. Allow at most
   three attempts with a 10-second timeout each; retry only `error.retryable`.
3. Preserve full redacted error envelopes (`code`, `message`, `retryable`, and
   any `detail` or `slack_error`). The hub skill's read-only outage procedure
   permits one hub write only after authenticated listing succeeds, all bounded
   reads end in retryable `upstream_unavailable`, no write was attempted, and
   the local POSTED ledger proves no duplicate. Never retry an uncertain write.
4. Use the Cassy proxy or configured direct Violet MCP. A proxy-less
   one-shot follows the same hub registration reference; it does not select a
   personal connector. If the hub cannot complete publication, save the draft
   and partial receipts and report the measured failure to the supervisor.

Configurations name environment variables only. Never print, log or commit
credentials, dump environment/config secrets, enable shell tracing or verbose
HTTP output. Record statuses, tool names and redacted failures only.

## Publication procedure

1. Save the exact reviewed bodies in
   `~/.cas/artifacts/release/<date>-<topic>-slack.md` (a release uses
   `v<version>-slack.md`), with each body in a fenced block. Never commit it.
   Follow the content rubric and lint Slack mrkdwn before any write. Send the
   fenced body verbatim, excluding fences or handoff separators.
2. If an earlier run died, deduplicate through the bounded read before retrying.
   Preserve every partial receipt; never retry an uncertain earlier write or
   invent a `dry_run` field.
3. Post User top-level → capture its first `message.part_ids` entry as
   `user_thread_id` → User reply with `reply_to=user_thread_id` → Dev top-level →
   capture its first `message.part_ids` entry as `dev_thread_id` → Dev reply with
   `reply_to=dev_thread_id`. Space same-channel writes at least one second.
   A reply's own ID is never its parent. Diary-only updates retain their
   separate parent + Grok, Claude, Codex replies in that order.
4. Upload and verify the report as below after its parent exists.
5. Append `## POSTED` with Eastern 12-hour posting time, channel, every returned
   message ID and permalink. Preserve every `message.part_ids` entry in order
   when Violet splits a logical reply; retain the singular ID too. Require `ok: true`; preserve `message.thread_id` to prove
   replies belong to their parents. Treat permalinks as opaque. A server
   listing, successful exit or missing receipt cannot establish publication.

## Release-report uploads

The report is a required publication artifact. After
`cas release report <version> --pdf` produces the committed Markdown, brief,
HTML, PDF and QA receipt, attach the exact PDF bytes to the User top-level
thread through `violet.violet_post` with `kind: file`, `reply_to=user_thread_id` and
`content_encoding: base64`. Read/encode the bytes programmatically from disk;
never transcribe base64 through agent context. Once the PDF is verified, attach
the exact HTML bytes to the Dev thread the same way (`reply_to=dev_thread_id`).

The adapter discovers the Violet token variable from Claude's registration or
Codex's `mcp_servers.violet.bearer_token_env_var` or
`mcp_servers.violet.env_http_headers.Authorization`. The latter's environment
variable must contain the complete header value, such as `Bearer <token>`;
`bearer_token_env_var` contains only the token. Codex uses
`CODEX_HOME/config.toml`, falling back to `~/.codex/config.toml`. It never
evaluates configuration or chooses between conflicting registrations: set
`VIOLET_SLACK_TOKEN_ENV` explicitly in that case. Missing registered credentials
still fail before network access, rather than using another available token.

The HTML attachment needs no published ref, so a report that has not reached
`main` or the tag is delivered as is, with no GitHub link. Leave
`CAS_RELEASE_TRAIN_REPORT_HTML_REF` and `CAS_RELEASE_TRAIN_REPORT_HTML_URL`
unset unless the report is already on a published ref: setting either adds that
link as the attachment's comment. `..._HTML_REF` may name `main` or the report's
release tag; temporary delivery refs are rejected before uploading the PDF.
Confirm the chosen published ref contains the HTML first. A manual
`CAS_RELEASE_TRAIN_REPORT_HTML_URL` must point to a `github.com/<repo>/blob/main/`
or `github.com/<repo>/blob/<release-tag>/` path and is checked before network
access.

Download the uploaded PDF and require source SHA-256 equality, successful PDF
decode and matching page count before accepting it. Apply the hub skill's
image decode/preview checks to image uploads. Byte count, `ok: true` or a
permalink alone never proves integrity; preserve partial receipts and stop on
the first weak receipt rather than changing or shrinking the artifact.

Save `release-report.receipt` under the release-train run directory with
`TAG`, `PDF_PATH`, `HTML_PATH`, `PDF_SHA256`, `PDF_SIZE_BYTES`,
`PDF_REMOTE_SHA256`, `PDF_REMOTE_SIZE_BYTES`, `PDF_REMOTE_PAGE_COUNT`,
`HTML_SHA256`, `HTML_SIZE_BYTES`, `HTML_REMOTE_SHA256`, `HTML_REMOTE_SIZE_BYTES`,
`PAGE_COUNT`, `PDF_FILE_PERMALINK`, `PDF_FILE_ID`, `PDF_MESSAGE_ID`,
`PDF_MESSAGE_PERMALINK`, `HTML_FILE_PERMALINK`, `HTML_FILE_ID`, `HTML_MESSAGE_ID`,
`HTML_MESSAGE_PERMALINK`, `USER_THREAD_TS` and `DEV_THREAD_TS`, alongside the returned
thread permalinks. The remote HTML fields are written only after the adapter
re-reads the uploaded HTML by its returned file ID through authenticated
`violet_read`, with `since` derived from the Dev root timestamp, and finds
exactly the local bytes. The remote PDF fields are written only after the adapter
downloads the transport-returned explicit `download_url`, or re-reads the
uploaded file by its returned ID through authenticated `violet_read` when the
current hub receipt omits a download URL, and proves exact bytes plus PDF
decode/page count. That fallback read uses an inclusive RFC3339 `since` derived
from the User root Slack timestamp, preserving its fractional precision so old
channel history is not scanned while replies to that root remain available. A
local-only hash, message permalink, or successful upload response is not
enough; if neither verified path is available, fail explicitly.
The adapter sends hub Authorization and Vercel
bypass headers only to the configured MCP origin (with the explicit same-origin
loopback exception used by tests). External signed or private-provider HTTPS
URLs receive no hub credentials, and cross-origin or scheme-changing redirects
are rejected before following them. The existing `*_THREAD_TS` adapter fields carry the returned hub parent
`message_id` values; Violet has no `ts` response field. Never mark the
release announced without all report and publication receipts.

## Worker handoff and one-shots

A worker without hub access saves the exact draft and sends its path, channel,
deploy target and receipt request to the supervisor. The posting owner repeats
authenticated preflight, uses Violet, and returns message IDs/permalinks for
the worker to record. If no hub route succeeds, report blocked; do not switch
accounts or claim `POSTED`.

For bounded one-shots, close stdin (`< /dev/null`), keep the prompt scoped to the
saved draft and rubric channel, and redirect complete output to a file rather
than piping through `tail`. Use low effort for transcription and retain the
exit status and JSON receipts. Follow the configured hub route's authorization;
CLI account eligibility does not authorize another Slack transport.

## Historical transport evidence

The following 2026-08-27 observations are retained as historical evidence only.
Their route decisions are superseded by the Violet-only policy above and
must never be used as current posting authorization.

| Transport | Measured state on 2026-08-27 | Decision |
| --- | --- | --- |
| Claude `claude.ai Slack` MCP on the approved `pippenz@gmail.com` profile (`~/.claude-alt`) | `claude auth status --json` passed the exact account gate and `claude mcp list` reported the Slack server connected. A normal noninteractive read was permission-blocked, while the explicit one-shot mode completed a read and a smoke DM write; receipt: `D076VR4ATTK`, ts `1787836424.011069`, <https://petra-stella.slack.com/archives/D076VR4ATTK/p1787836424011069>. | Superseded: `slack.transport=violet` denies it. |
| Codex `codex_apps` Slack plugin | A bounded `codex exec` probe called `list_mcp_resources(server="codex_apps")` and returned no Slack resource, plugin name, or callable Slack tools. | Not available to default Codex workers; do not spend a turn searching for it. |
| CAS Slack bridge (`cas-bridge-router`) | The router was inactive/not installed; `/etc/cas-bridge/config.json`, `/etc/cas-bridge/router.env`, its systemd unit, and `/opt/cas-bridge` were absent. | Not a configured route. |

## Managed mentions and claim failures

Factory claim and daemon claim reconciliation request `violet_read` with
`external_ref` and `include_threads:false`: they need verified thread identity,
not a thread digest. Message-body reads retain `include_threads:true`.

For managed activity, `route_kind=owner` is admitted only by the matching
`delivery.registration_id`; `unclaimed_fanout` retains its fan-out behavior.
Reading a mention does not proactively acquire a thread claim. If the
supervisor's subsequent factory claim fails, Cassy links the refusal to the
existing daemon-authenticated mention and records one `blocker` notice with its
code, thread and request identity. It addresses the claim owner directly, with
no fallback wake to another project supervisor. Repeating the same refusal for
that mention does not create another blocker, even after its wake was consumed.

Artifact and CLI upload refusals preserve `managed_reply_required` as a named
refusal, and expose `authority_unavailable` as retryable. A preflight refusal
allocates no upload; retryability never authorizes a new unmanaged reply or
changes the existing claim/request-ID requirements.
