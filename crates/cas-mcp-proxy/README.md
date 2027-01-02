# cas-mcp-proxy

MCP proxy engine for CAS. Connects to upstream MCP servers and exposes their tools through a unified search and execute interface.

## Configuration

Upstream servers are configured in `.cas/proxy.toml` (project-scoped) and `~/.config/code-mode-mcp/config.toml` (user-scoped). Project config takes precedence.

### Supported transports

**Stdio** — spawns a child process:

```toml
[servers.my-server]
transport = "stdio"
command = "npx"
args = ["mcp-server-git"]
env = { HOME = "/tmp" }
```

Stdio `args` and `env` values expand `${VAR}` and `${VAR:-default}` from the
proxy process environment when the child starts. An unset `${VAR}` prevents
the child from starting and records `missing_credential_env:VAR` in proxy
health and doctor output; it is never passed through as a literal placeholder.
The legacy `env:VAR` credential reference remains supported for HTTP/SSE
credentials and stdio environment values. A stdio argument that looks like an
API key or token refuses the launch: pass it in `env`, never in argv.

An upstream whose tool catalog is cached for its exact configuration starts on
its first call, and one unused for `idle_timeout_secs` (top level, default
600, `0` never) stops until its next call.

Stdio children whose command or args name `mcp-server-neon` or
`server-postgres` start with `TZ=UTC`. Their Node Postgres drivers read
`timestamp without time zone` values in the child's local zone and then print
them with a `Z` suffix, which shifted stored UTC values by the host offset.
A `TZ` set in the server's `env` takes precedence. Other stdio servers keep
the host zone.

**HTTP** — streamable HTTP connection:

```toml
[servers.sentry]
transport = "http"
url = "https://mcp.sentry.dev/mcp"
auth = "your-token"
```

**SSE** — server-sent events:

```toml
[servers.my-sse]
transport = "sse"
url = "https://example.com/sse"
```

### External dispatch policy

`cas serve` installs a parsed `(server, tool)` allowlist at startup and on hot
reload. The default is fail-closed: configuring a server makes its catalog
searchable, but an empty or omitted `allowlist` forwards no external calls.
Catalog results include `policy = "denied by policy"` for tools that are
visible but not admitted, so discovery cannot be mistaken for authorization.

```toml
allowlist = ["github.list_issues", "github.*"]
```

`allowlist` is a top-level key, so place it before any `[servers.<name>]`
tables in a combined file.

The canonical spelling is `server.tool`. `server:tool`, `server/tool`,
`mcp__server__tool`, bare tool names (matching any server), and the historical
`[[allowlist]]` tables remain accepted as compatibility input. A `server.*`
entry admits every tool from one server; `*.tool` admits one tool from every
server. Serialized configuration uses canonical strings. Denials identify the
exact canonical entry to add, for example `neon.run_sql`.

When `.cas/proxy.toml` exists its allowlist and delegation sections replace the
user-scoped values rather than unioning them. This prevents a broader personal
configuration from silently widening a project's external dispatch policy.

The exception is a user-scoped `supervisor:<server>.<tool>` route. It stays
callable by supervisors, never by workers, when the project allowlist is
non-empty, the user file defines that server, and the project file neither
defines the server nor names it in its allowlist. Set `allowlist = []` in the
project file to opt out. `supervisor:*.<tool>` routes are not inherited.

### Supervisor external verification gateway

The first receipted delegation flow is `verification action=external_verify`.
It is available only to a registered factory supervisor, requires a task in an
epic plus a non-secret local proof reference, and writes a budget reservation
to the project's `cas.db` before starting the upstream run. A timed-out run is
resumed by its recorded run ID; the gateway never starts a replacement run.

Both gateway tools must also appear in the allowlist:

```toml
allowlist = ["review.start_review", "review.wait_for_run"]

[delegation.external_production_verification]
server = "review"
start_tool = "start_review"
wait_tool = "wait_for_run"
reserved_amount = 1
max_per_run = 1
max_active_per_factory_session = 4
max_active_per_epic = 2
timeout_seconds = 120
```

The run-starting and wait routes cannot be called through generic
`mcp_execute`; the proxy admits them only when CAS marks the request as the
registered-supervisor gateway path. The provider credential remains in proxy
configuration and is never copied into tool arguments or model context.

## Search

`ProxyEngine::search(query, max_length)` filters the tool catalog:

- **Keywords**: case-insensitive substring match on tool name and description
- **Server filter**: `server:github issue` filters to the `github` server first
- **Empty query**: returns all tools

An explicit `server:<name>` query for a configured upstream that is disconnected returns an
`upstream ... is absent` error instead of an empty catalog. Inspect `proxy_health` and repair the
credential or connection before retrying a run-starting call.

When a stdio command or interpreter path no longer exists, `proxy_health` reports
`state = "executable_missing"`, `last_error_code = "executable_missing"`, and the
configured executable. This is terminal for the current daemon session and does
not enter retry backoff. `cas doctor` checks configured stdio commands before a
restart and names the registrations that need repair.

## Execute

`ProxyEngine::execute(caller, code, max_length)` dispatches tool calls. The
CAS MCP service derives `caller` from its registered agent row and active task
leases; it is never accepted from the dispatch payload. Before every upstream
request, the engine evaluates its `ProxyPolicy` hook and records a
request-free allow/deny audit entry. A denial is returned without forwarding
the request.

The proxy crate's standalone engine retains an allow-all compatibility default,
but `cas serve` always replaces it with the configured fail-closed policy.
Policies can
inspect the registered caller and arguments to enforce server/tool or
resource-specific rules without retaining arguments in the audit trail. Policy
deny reasons must be safe for the operator audit and MCP error; they must not
copy request arguments or upstream output.

The dispatch formats remain:

**JSON dispatch** (preferred):

```json
{ "server": "github", "tool": "list_issues", "args": { "repo": "myorg/app" } }
```

**Batch** (parallel execution):

```json
[
  { "server": "github", "tool": "list_issues", "args": { "repo": "app" } },
  { "server": "sentry", "tool": "list_errors", "args": { "project": "be" } }
]
```

**Dot-call syntax** (fallback):

```text
github.list_issues({"repo": "myorg/app"})
```

## Violet recovery

Violet's next call reconnects immediately after a live transport closes;
failed connection attempts keep the normal backoff. The same proxy session
and caller policy remain in force.

When the live catalog advertises `request_id` on `violet_post` and
`violet_reconcile_reply` accepts that ID alone, a `kind: "message"` post
receives a UUID `request_id` unless the caller supplied one. Older hubs keep
the original message arguments and outcome; no request-ID lookup is sent.
Reconnect refreshes the catalog before deciding which contract to use. A lost response or `outcome_unknown` result triggers a
read-only `violet_reconcile_reply` lookup using that same ID. A confirmed
posted receipt is returned to the caller; a definite `not_posted` result or
an unresolved outcome remains a failure with its request ID. The proxy resends
the post once, with the same request ID, only when the transport closed or
failed to send and the lookup reports `request_not_found`. A `not_posted` with
that reason stays retryable under the same request ID. Reconciliation goes
through the same authorization boundary; an unavailable or denied lookup
leaves the outcome unknown.

## Hot-reload

The daemon watches `.cas/proxy.toml` for changes. On config change,
`ProxyEngine::reload()` compares stored configs against new ones, disconnects
removed servers, reconnects changed ones, and leaves unchanged servers
connected. It then replaces the route/delegation policy from the same parsed
snapshot, so removing an allowlist entry takes effect without a restart.

## Feature flag

Enable with `cargo build --features mcp-proxy`. Without the feature, proxy commands return a helpful error message.
