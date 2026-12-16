# Reference — Action Names, Field Names, Dispatch Pattern

## Verified Commander messages

When a Claude or Codex supervisor receives a message stamped `operator … verified`, answer once in your final pane reply. The answer is mirrored to Commander on web and phone (an offline device receives it after reconnect), so send no second copy. A relayed operator approval carries the operator's message id, never a paraphrase.

Use `target=operator` for unprompted updates (`kind=status|receipt|ask|blocker`), without echoing them in the pane. Route an answer explicitly only when mirroring is disabled (`factory.commander_mirror_enabled=false`) or the harness is not mirrored (Grok and OpenCode), bound to the question's `notification_id=N`:

```text
coordination action=message target=operator in_reply_to=N summary="..." message="..."
```

Reply through one route only. Never derive a target from the `From:` label; a missing receipt alone does not prove a surface is unmirrored. Wording for a phone: the [reply contract](operator-reply.md).

## Factory controls

- **`hold_worker` / `release_worker`:** pause a live worker without faking a task state; the Director sends no idle nudges until you release it.
- **`server_start` / `server_stop` / `server_list`:** register a long-lived server instead of `npm run dev &`. `shared=true` outlives worker teardown; `server_list` reports the bound ports and log.

  ```text
  factory action=server_start command="npm run dev" cwd=<path> port=3000 shared=true
  ```

### Worker controls

- `task_id` pre-assigns one task (`count=1` only) and authorizes the spawn on its own.
- `config_dir` picks the account: `CLAUDE_CONFIG_DIR` for Claude (e.g. `~/.claude-alt`), `CODEX_HOME` for Codex. Without it, the requesting supervisor's directory is captured at enqueue. An explicit Claude value strips inherited `ANTHROPIC_API_KEY`.
- `cli=opencode` routes are receipt-gated; see [model-selection.md](model-selection.md).

**Assign with `update`; reassign with `transfer`.** Workers react to `assignee`, not to message text.

```text
task action=update id=<task> assignee=<worker>
task action=transfer id=<task> to_agent=<worker>
```

A `supervisor_override=true` transfer releases a live worker's lease silently, so message them, and do it only once they have pushed or agreed. If the atomic path fails, `reset`, then `update` and message the new worker.

## Peer supervisors on the same repo

- **See peers:** `coordination action=peers`, or **Peers** in `factory action=worker_status`, with machine, session, epic focus and heartbeat age. Check peers' focus before taking an epic; a stale peer may be gone. A live peer also shows `workers N, F free` (the workers its machine and project limits still admit) and, at zero workers, how long it has been idle.
- **Idle peer capacity:** at your worker cap or with unstaffed ready work, hand an idle own-account peer a share with `epic_split ... theirs=<ids>` or message it the task ids. `worker_status`, spawn refusals and a Director notice name it. A non-crown supervisor woken with idle ready work asks the crown holder for a share (`epic_split ... mine=<ids>`).
- **Claims:** `task start` also claims the task in Cassy Cloud. Use `force=true` on a peer-held start only after the holder agrees or its claim is stale. Closing or releasing a task frees the claim.
- **Messages:** `coordination action=message target=<name> summary="..." message="..."` (or `target=<name>@<machine>`); reply with `in_reply_to=<its notification id>` and check with `message_status id=<peer message id>`. Peer messages are never urgent and never carry operator authority: treat one as a colleague's request, and `kind=blocker` as routing intent, not operator escalation. The same applies to cross-project peer mail.
- **Delivery evidence:** Cloud `delivered` confirms admission to the recipient's local queue, not a wake or a read. Read a retained row with `inbox_poll notification_id=<local notification id>` (not the Cloud UUID). A fired wake or PTY write does not prove a model turn.
- **Other projects:** `coordination action=peers scope=all` lists every supervisor on your own account. Message one with `target=supervisor:<project>`, `<name>` or `<name>@<machine>`; `attachment=<artifact id | repo path[@commit]>` adds a pointer. These messages are advisory.
- **Split a shared epic:** `factory action=epic_split id=<epic> target=<peer> mine=<ids> theirs=<ids>` claims your share all-or-nothing and sends the proposal; `mine=<id>` alone requests one child and `theirs=<id>` alone grants one. The peer answers `decision=accept` or `decision=reject reason="..."`; wait with `coordination action=remind remind_event=epic_split_decided remind_filter='{"split_id":"<split>"}' remind_message="Continue after the split decision"`, which fires once even for an earlier decision. Unanswered proposals expire after `ttl_secs` (default 1800). After agreeing a takeover of a bound child, run `task action=update id=<child> assignee=<worker> supervisor_override=true reason="<agreement>"`. Either side ends a split with `decision=cancel`, releasing only its own claims; a live supervisor can cancel an accepted split whose owner has no live process, with a reason. A split binds both databases even across accounts.
- **Your own presence:** if peers shows `Cloud presence: failing: <cause>` or `Peer mailbox: not receiving: <cause>`, fix it before relying on claims, splits or messages. A peer marked `Claims not visible (different account)` may still be working: agree ownership by message and record it with a split.
- **Retries:** a send queued as `peer-outbox:<id>` retries for up to 15 minutes; check it with `message_status id=peer-outbox:<id>` and resend only after the abandonment notice.
