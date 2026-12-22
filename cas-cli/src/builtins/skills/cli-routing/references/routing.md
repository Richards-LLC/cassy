# One-shot CLI routing reference

## Capacity is runtime state

There is no reliable quota preflight for either CLI in this environment. Start
with Codex, and treat only a completed one-shot's nonzero exit plus its captured
stderr as capacity/auth evidence. We found no reproducible local Codex
out-of-tokens text and no reproducible Claude over-limit text; do **not** invent
either signature. Save the exact observed output before routing or reporting a
blocker.

## Codex first

What routing adds on top of that recipe: reads stay `-s read-only`; a small
write needs a narrowly scoped prompt and `-s workspace-write` (add
`--add-dir <dir>` for each extra writable directory). Never use
`--dangerously-bypass-approvals-and-sandbox` for this. Prefer `-c model_reasoning_effort="low"` for mechanical or
transcription work. Keep the captured output file and its exit status; they are
the only admissible evidence if routing falls through to Claude.

For non-Slack plugin tools, use the session's tool-discovery surface; do not
infer availability from `~/.codex/config.toml`. This CLI fallback never
authorizes a personal Slack connector.

When using `--output-schema <FILE>`, the schema is strict: at **every** object
nesting level, `required` must list every key present in `properties`. Validate
the schema before the call; an optional-looking property omitted from `required`
is rejected by Codex's strict schema handling.

## Claude hard account gate

`claude -p` / `claude --print` is the one-shot mode. Before every Claude call,
probe the exact profile that would make the call:

```bash
CLAUDE_CONFIG_DIR="$HOME/.claude-alt" \
  claude auth status --json < /dev/null | jq '{loggedIn, authMethod, apiProvider, email, subscriptionType}'
```

The gate passes only when the probe reports `loggedIn: true`, `authMethod:
"claude.ai"`, `apiProvider: "firstParty"`, and an address on that allowlist
(compared case-insensitively). A credential-free passing probe has this shape:

```json
{"loggedIn":true,"authMethod":"claude.ai","apiProvider":"firstParty","email":"<allowlisted address>","subscriptionType":"max"}
```

The list is empty by default and the gate fails closed, so a project that has
not configured it approves no Claude account at all. An address outside the
allowlist is an unapproved account and hard-fails the gate even when
`loggedIn` is true. A missing profile, false `loggedIn`, wrong auth method or
provider, malformed JSON, or a failed probe also fails closed. Do not inspect
or copy credential tokens from config files; the status command is the account
authority.

Only after a passing probe may a one-shot run:

```bash
CLAUDE_CONFIG_DIR="$HOME/.claude-alt" \
  claude -p --output-format text "Perform only the bounded request described here." \
  < /dev/null > /tmp/claude-one-shot.out 2>&1
status=$?
```

If the probe is ambiguous or the call reports a rate/capacity failure, do not
try another Claude profile. Return to Codex when it remains usable; otherwise
report blocked with both captured receipts.

## Gemini Neon one-shot

For a read-only question, run this from the directory it may read:

```bash
answer=$(/usr/bin/timeout 600 agy --model gemini-4-neon-high --mode plan --sandbox \
  --add-dir "$PWD" \
  --settings '{"permissions":{"allow":["command(ls)","command(cat)","command(head)","command(tail)","command(wc)","command(grep)"]}}' \
  -p "<question> Run only these shell commands: ls, cat, head, tail, wc, grep." \
  < /dev/null)
status=$?
printf '%s\n' "$answer"
if [ "$status" -ne 0 ] || [ -z "$answer" ] || [[ "$answer" == *"jetski: no output produced"* ]]; then
  echo "FAILED: Gemini Neon gave no answer (exit $status)" >&2
fi
```

Empty output or `no output produced` is a failure even at exit 0: headless mode
cannot ask for permission, so one command outside the allow list ends the run
without an answer. Add the read-only command it needed to both lists and rerun.
