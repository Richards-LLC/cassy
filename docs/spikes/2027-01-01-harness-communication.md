# How each harness handles a message to a busy supervisor

January 1, 2027. Covers Claude Code 2.1.358, Codex CLI 0.179.0, Antigravity CLI (`agy`) 1.6.7 and OpenCode 2.7.0, all on Linux, with Cassy 5.48.1 and 5.48.2. Grok has [a short section](#grok-not-covered).

**Getting the message to the harness is not the problem; waiting for the supervisor is.** Long waits come from long turns **[M]**, and each harness needs a different fix:

- **Codex** has the message in about a second, but Cassy's own prompt tells it to hold the answer until the turn ends. **[M, D]**
- **Antigravity** held the message until the turn ended, because of a default setting. **[M, D]**
- **Claude Code** posts a first line quickly, then works for minutes before the final answer. **[M]**
- **OpenCode on a local model** spends more time re-reading long conversations than writing **[M]**, most likely because parallel sessions push each other out of the server's prompt cache **[I]**.

The target is a real answer within 30 seconds typically, and within 60 seconds nine times in ten, while work is running.

Every claim carries a label: **[M]** measured, **[D]** documented or read in source, **[I]** inferred. A label at the end of a paragraph, bullet or table caption covers all of it unless a part has its own.

## What Cassy should change

The order is a judgement across harnesses, by expected effect on waiting time **[I]**. Status is as of the evening of January 1, 2027; it comes from GitHub and `main` **[D]**, and the issues hold the current state.

| Rank | Change | Harness | Why | Status |
| --- | --- | --- | --- | --- |
| 1 | Answer an operator message in commentary before the next tool call, and stay silent on worker and CI notices. Role line in `crates/cas-pty/src/pty.rs`, message text in `crates/cas-notices/src/provenance.rs` | Codex | First answer fell from 137–138 s to 2.4–2.8 s, and every job still finished correctly **[M]** | In progress, no issue of its own |
| 2 | Deliver messages during a turn and show the answer that sits beside a tool call | Antigravity | 144 of 145 traced waits of a minute or more were held to the end of the turn **[M]** | On `main` after v5.48.2 ([#3065](https://github.com/Richards-LLC/cassy/pull/3065)), part of [#3050](https://github.com/Richards-LLC/cassy/issues/3050) |
| 3 | Fix the model server's prompt-cache settings, so parallel sessions stop pushing each other out. This is a server setting, not Cassy code | OpenCode, local models | Reading prompts took 7,353 s, against 5,210 s of writing **[M]** | **Not tested yet**, [#3059](https://github.com/Richards-LLC/cassy/issues/3059) |
| 4 | Front desk: Cassy answers from facts it already holds while the model is busy | OpenCode, local models | 17 of 24 messages arrived during a model step, reading or writing **[M]**. Measure again after rank 3, which may remove most of the need **[I]** | Design proof in progress, [#3059](https://github.com/Richards-LLC/cassy/issues/3059) |
| 5 | Move a supervisor's foreground command to the background after 15 s, and tell the model about background work | OpenCode | Real status answer in 6–9 s, where there was none before the job ended **[M]** | Open, [#3058](https://github.com/Richards-LLC/cassy/issues/3058) |
| 6 | Send mid-turn messages through `_session/steering` over ACP | OpenCode | Cassy's ACP path holds a message to the end of the turn **[D]**, so switching to ACP would make OpenCode slower to reach than the terminal **[I]** | In progress, [#3057](https://github.com/Richards-LLC/cassy/issues/3057) |
| 7 | Use ACP by default where the harness has it. Needs rank 6 for OpenCode, and no lost messages or killed background work for Antigravity | Antigravity, OpenCode | ACP takes messages mid-turn on both **[M]** | In progress, [#3050](https://github.com/Richards-LLC/cassy/issues/3050). The lost-message fix is on `main` ([#3061](https://github.com/Richards-LLC/cassy/pull/3061)) |
| 8 | Hand long questions to a background agent (Claude), wake on a finished job (Codex), reply before working (Antigravity), and use Claude's send-now key while a tool runs | Claude, Codex, Antigravity | See [each harness](#each-harness) | In progress, [#3060](https://github.com/Richards-LLC/cassy/issues/3060) |
| 9 | Link progress notes to the question they answer. `mirror_note` in `commander_mirror.rs` always sends `reply_to: null` | Claude, Codex | Early replies reach Commander, but the question stays open **[M, D]** | No issue found |
| 10 | Keep the conversation and the Cassy tools across a reload | OpenCode | A restart loses the conversation every time **[M]** | In progress, [#3056](https://github.com/Richards-LLC/cassy/issues/3056) |
| 11 | Offer thinking levels for a running OpenCode supervisor | OpenCode | Cassy's choice, not an OpenCode limit **[D]**. Control, not speed | In progress, [#3054](https://github.com/Richards-LLC/cassy/issues/3054) |

Claude Code and Codex should stay on the terminal. Neither has ACP of its own **[M]**. An adapter would probably not answer sooner **[I]**; neither adapter was run.

## Comparison

| | Claude Code | Codex | Antigravity | OpenCode |
| --- | --- | --- | --- | --- |
| **Message during a turn** | Waits for the running tool, then joins the same turn **[M, D]**. If Claude is only writing, it waits for the turn to end **[D]** | Joins the running turn, even during a shell command **[M]**. Cassy's own tool calls hold it until they return **[M]** | Terminal default: held to the end of the turn. With `send-immediately`, Alt+M or ACP: read at the next model step **[M, D]** | Terminal and HTTP: joins at the next step. Never interrupts a tool or a generation **[D, M]**. Cassy's ACP path holds it to the end of the turn **[D]** |
| **What an interrupt loses** | The rest of the reply being written **[M]**. Effect on a running tool not tested | The unfinished reply **[I]**. The one shell job tested kept running **[M]** | The running step. ACP cancel also killed a background command that survived Esc on the terminal, one run each **[M]** | The running command stops and returns its output so far. The interrupt tool also stops subagents and background commands **[D]** |
| **Subagents** | Background by default. Completion starts a new turn **[M]** | Background. Results arrive during a turn, but **an idle parent is not woken** **[M]** | Background **[M]**. The report wakes the parent **[M, D]** | Always background. Completion wakes the parent **[D]** |
| **Message or stop a subagent** | `SendMessage`, `TaskStop` **[D]** | Message, re-task, wait for or stop **[D]** | Message, or stop with `manage_subagents` **[D]** | Message by session ID, or stop **[D]** |
| **Subagent limits** | 64 at once on machines with over 4 GB. A fork cannot fork **[D]** | `agents.max_concurrent_threads_per_session` **[D]** | 10 levels deep **[D]** | 2 levels deep in code; the docs say 1 **[D]** |
| **Background commands** | `run_in_background`, Ctrl+B or a timeout **[D]**. Finishing wakes an idle agent **[M]** | A command that outlives its yield time becomes a background terminal. **Finishing does not wake an idle agent** **[M]** | Automatic after 10 s at most. Finishing wakes an idle agent **[M]** | After 120 s, or the model's own timeout of up to 600 s. Finishing wakes the model **[D, M]** |
| **ACP in the harness** | None found; needs an adapter **[M]** | None; needs an adapter **[M]** | Yes, `agy acp` **[M]** | Yes, `opencode acp` **[M]** |
| **ACP in Cassy** | Not available **[D]** | Not available **[D]** | Opt-in, **off by default** **[D]** | Opt-in, **off by default** **[D]** |
| **Keep this strength** | Send-now moves running work to the background; forks carry full context **[M, D]** | Replies have a `commentary` phase, so it can answer and keep working **[M]** | Steering cancels nothing; commands background themselves **[M]** | A plugin can rewrite a tool call; a running command can be backgrounded from outside **[M]** |

To opt in to ACP today, set `transport = "acp"` under `[harness.antigravity]` or `[harness.opencode]` in `config.toml` **[D]**.

## Measurements

### Real messages

Operator messages to supervisors from December 18, 2026 to January 1, 2027, across all projects on one machine **[M]**.

| Harness | Messages | Seen, median / 90th percentile | Final answer, median / 90th percentile | Over 5 min |
| --- | --- | --- | --- | --- |
| Antigravity | 621 | 9 s / 153 s | 50 s / 217 s | 39 |
| Claude Code | 123 | 1 s / 4 s | 49 s / 277 s | 7 |
| Codex | 1,020 | 1 s / 2 s | 67 s / 348 s | 136 |
| OpenCode | 28 | 0 s / 63 s | 260 s / 1,166 s | 13 |

**Correction: these answer times overstate silence.** They count only final answers, not the progress notes that Commander already shows. **[M]**

- **Claude Code:** with progress notes, the first visible text comes after 19 s at the median, 71 s at the 90th percentile and 134 s at worst. None is over 5 minutes.
- **Codex:** of 97 traced answers over 5 minutes, 52 had no text at all for more than 5 minutes. In 42, Codex had written early commentary.
- **OpenCode:** the 260 s median follows the end of the turn. In 24 messages to two local-model supervisors, first text came after 119 s at the median and 311 s at the 90th percentile.

**"Seen" is also too kind for two harnesses.** Claude's transcript keeps the time a message was queued, not when the model read it: 0.4 s against 159.5 s in the live test. OpenCode's local models read the message after 43 s at the median and 89 s at the 90th percentile. **[M]**

### Live tests

"status?" was sent about 20 s into a running job. Seconds are counted from that message. **[M]**

| Harness | Setup | Runs | First answer |
| --- | --- | --- | --- |
| Claude Code | 3-minute job, foreground | 1 | 161.0 s |
| | Same, then send-now (Ctrl+X Ctrl+S) | 1 | 2.9 s, and the job kept running |
| | 3-minute job, background | 1 | 1.4 s |
| | Background subagent | 1 | 1.6 s |
| | SDK stream, foreground, default priority | 1 | 161.8 s |
| | SDK stream, foreground, priority `now` | 1 | 1.4 s |
| Codex (app server) | 3-minute job, foreground | 1 | 2.0 s |
| | 3-minute job, background | 1 | 1.8 s ("checking"); real status at 15.7 s |
| | 10 steps, Cassy's wording today | 2 | 137 s, 138 s |
| | 10 steps, role line and message text both changed | 2 | 2.5 s, 2.8 s |
| | 10 steps, recommended role line only | 1 | 2.4 s |
| Antigravity | 3-minute job, foreground or background, terminal or ACP | 1 each | 2–3 s |
| | 18 short commands, terminal default | 1 | about 172 s |
| | Same, `send-immediately` or ACP | 1 each | 8–10 s |
| OpenCode, local 30B model | 3-minute job, extra-high effort | 3 | 163, 163, 171 s; no real status before the job ended |
| | Same, medium effort | 3 | 162, 163, 170 s; no real status before the job ended |
| | Same, medium effort and a 15 s foreground limit | 3 | 3, 3, 2 s ("Checking..."); real status at 9, 7, 6 s |

**Limits.** Most cells are one run. None ran inside a live Cassy supervisor; Antigravity was also tried through Cassy's ACP host, with the same result. The harnesses used different models, so compare setups within a harness, not harnesses with each other. The OpenCode test used a 5,397-token prompt, against 27,000–29,500 in real use. The 15 s limit had already moved the job when the message arrived; a message sent at the start could wait up to 15 s longer **[I]**.

## Each harness

Cassy paths were read at `23cb62899c`, and the reload paths at `8ce2e47d5b`.

### Claude Code

- **Cause.** In all 7 answers over 5 minutes, the supervisor was idle when the message arrived. It wrote a first line within 5 to 68 s, then made 35 to 147 tool calls before the final answer. **[M]**
- **Delegation is rare.** Four slow sessions used 2 agents and 14 background commands, against 854 foreground ones **[M]**. Cassy allows supervisor agents except with `isolation: "worktree"` **[M, D]**. Leave them unnamed: with agent teams on, a named subagent becomes a teammate **[D]**.
- **Send-now is for rare cases.** In the 123 real messages the running tool had at most 40 s left. Sent while Claude was writing, the key cut a 900-word essay off at about 300 words, so send it only while a tool runs. **[M]**
- **`/btw` does not reach Commander.** It answers beside the turn, but the reply never reaches the transcript **[M]**, so Commander cannot mirror it **[I]**.
- **ACP: no.** The adapter, [`claude-agent-acp`](https://github.com/agentclientprotocol/claude-agent-acp/tree/v0.120.1) 0.120.1, delivers at the next tool boundary **[D]**, the case that took 161.8 s above. Teammates are unavailable in SDK sessions **[D]**, and the terminal's status line, `/btw` and send-now would go too **[I]**. Whether subscription login is allowed for Cassy through the adapter is unsettled **[D]**. If Cassy ever leaves the terminal, the SDK stream with priority `now` is the better base **[I]**.

### Codex

- **Cause.** Of 760 messages matched to session logs in three projects, the model had each one after 1.2 s at the median and 2.5 s at the 90th percentile. In 92 of the 97 answers over 5 minutes, it had the message within 5 s. **[M]**
- **Cassy asks for the silence.** The role line says "answer a status question with a final answer, not commentary", and the message text says "Reply once in this pane" **[D]**. A final answer exists only when the turn ends **[M]**.
- **Why the rule exists.** [An earlier spike](../notes/2026-10-27-codex-vs-claude-supervisor-spike.md) measured 718 commentary messages and 18 s added before the final answer **[M]**. The new wording must therefore keep worker and CI notices silent; the first draft did not, and Codex commented on a routine notice **[M]**.
- **Long commands are not the main cause.** Tools took a median 20% of the wait, over a median 49 short calls. Of the 97 slow answers, 14 had one tool wait of 60 s or more. **[M]**
- **Nothing wakes an idle Codex** when its background command or subagent ends **[M]**. `wake_on_agent_messages` exists, but is off and under development **[M]**. Cassy needs its own process-exit event **[I]**.
- **ACP: no.** The adapter, [`codex-acp`](https://github.com/agentclientprotocol/codex-acp) 2.18.0, is a Node layer over the same [app server](https://learn.chatgpt.com/docs/app-server) **[D]** and would lose the Codex screen **[I]**. Steering works there, but so does today's terminal route **[M]**. If Cassy later wants structured events, build on the app server directly **[I]**.

### Antigravity

- **Cause.** The terminal's default queue holds a message until the turn ends, and supervisor turns are long chains of short steps. The next model step came a median 10 s after the message arrived (90th percentile 28 s, worst 198 s). **[M]**
- **Three parts were needed** **[D]**, all now on `main`: set `queuedMessages` to `send-immediately`, show text that sits beside a tool call, and mark a steered message as seen. `send-immediately` applies to everything typed into the pane, including worker notices **[I]**.
- **Some waits remain.** Of 39 answers over 5 minutes, 11 were to messages seen within 5 s: the supervisor did the work first **[M]**. Faster delivery cannot fix those **[I]**.
- **ACP: yes, once two faults are fixed.**
  - `agy` refuses a prompt with error -32603 while a permission request is open, and Cassy dropped the text **[M]**. It now retries, on `main` **[D]**.
  - ACP cancel killed a background command **[M]**, and Cassy's host sends the same cancel for an urgent message **[I]**. That fix is in progress.
- **What ACP loses.** Rewind **[D]** and the terminal's own panels, such as `/agents` and `/tasks` **[I]**. `/btw` is not in the ACP command list **[M]**.

### OpenCode

- **Cause.** Long conversations are read again from the start. One local server's log covers 477 requests in one afternoon **[M]**:
  - Reading prompts took 7,353 s and writing took 5,210 s. Writing ran at 62 tokens per second at the median, 119 at best.
  - 32 requests re-read 40,000 tokens or more. Together they took 5,114 s, the worst 523 s.
  - Four slots share one 131,072-token cache, and the RAM prompt cache is off (`--cache-ram 0`). The log shows 45 slot purges and 28 forced full re-reads.
  - That parallel sessions cause the re-reads is the likely explanation, not a tested one **[I]**.
- **Fix the cache settings first, then measure again.** No other setting has been tried yet.
- **Tools are not the cause.** In two local-model supervisors, model steps took 8,740 s, including prompt reading, against 642 s in tools. No message arrived during a tool call longer than 1 s. **[M]**
- **The front desk is not proven.** Three standalone requests to the same model server finished in 2.6, 3.6 and 12.1 s, all correct **[M]**. It has not been tested inside Cassy, and its answers must be marked as Cassy's. It also takes a slot and cache space, so it could cause the re-read it is meant to hide **[I]**.
- **The 15 s limit is small and proven,** but removes a rare wait: 7 of 79 real shell calls passed 15 s **[M]**. Left alone, the model chose a 240 or 300 s foreground timeout in all six runs without the limit **[M]**.
- **Lower effort gave no useful speed gain** in the live test **[M]**. Both slow supervisors ran at extra-high effort by accident, fixed in v5.43.0 **[D]**. On the model tested, changing effort mid-session makes the server read the whole conversation again **[M]**.
- **Cassy does not mention background work.** Its 910-token supervisor contract says nothing about background commands or subagents **[M]**. The foreground guard names `run_in_background`, but OpenCode's parameter is `background`, and the plugin drops the warning anyway **[D]**.
- **ACP: yes, with steering.** A second `session/prompt` is refused, but `_session/steering` returned `injected` and the text reached the next model request **[M]**. Cassy does not call it **[D]**.
- **`POST /api/session/:id/background`** frees a turn on demand, in 0.02 s with a mock model **[M]**.
- **Avoid `/btw` on a local model.** It reuses the whole conversation **[D]**, and re-reading 70,716 tokens took 204 s in a real session **[M]**.
- **Still being tested:** whether the local model delegates to subagents and uses Cassy's tools reliably. No live run above used either.

#### Reloading an OpenCode supervisor

Terminal and ACP gave the same result in every case. OpenCode ran on a mock model, mostly one run per transport. **[M]**

| Event | Conversation | Cassy tools | Time, terminal / ACP |
| --- | --- | --- | --- |
| Reload Cassy after an update, supervisor idle | **Lost** | Work | 4.0 / 4.3 s |
| Same, with a 45 s turn running | **Lost** | Work | 47.0 / 46.8 s |
| Same, with an unsent draft | Not reloaded | Not reloaded | Still queued after 40 s |
| Supervisor restart | **Lost** | Work | 4.2 / 3.8 s |
| `cas serve` dies, then a tool call | Kept | **Refused** | New server already running at the first check, 3 s later |
| `cas serve` dies, then Reload Cassy | **Lost** | Work | 4.3 / 4.3 s |
| Cassy updated, nothing pressed | Kept | Work, on the old build | Not updated after about 100 s |
| Claude Code terminal, same update | Kept | Work | 14.3 s |

There are three causes, and the order of the fixes matters:

1. **Refused tools.** `comm_looks_like_harness` in `crates/cas-workflow/src/agent_id.rs` does not recognise OpenCode, so a replacement server is refused **[D]**. Fix this first.
2. **No reload after an update.** The automatic reload handles Claude only **[D]**. Have the OpenCode plugin reconnect the `cas` server instead: 2.2 s with the conversation and tools kept, but only with fix 1 in place. Without it, every tool call was refused. **[M]**
3. **Lost conversation on a restart.** Every launch makes a new session ID **[D]**. Passing the old one through kept the conversation on both transports **[M]**. This fix is independent of the other two.

All three were measured with stand-ins, not in a built Cassy.

### Grok: not covered

Work on Grok stopped early. No real Grok model answered: the saved login returned 401, so timings come from Grok 1.0.122 talking to a scripted stand-in, one run per case. **[M]** They show when Grok hands a message over, not how fast a model answers.

- **Message during a turn:** queued to the end by default. `GROK_FOLLOW_UP_BEHAVIOR=steer` delivers it after the current tool call. **[M]**
- **Background work:** subagents run in the background by default. Grok moves a foreground command to the background after 30 s **[M]**. Completion wakes the agent **[D]**, which was not observed.
- **ACP:** `grok agent stdio` speaks ACP v1 **[M]**. Cassy has no adapter for it **[D]**. A plain second prompt is queued; `_x.ai/interject` joins the running turn **[M]**, but it was found in the binary, not in the docs read.
- **If this is picked up again:** set steer for terminal supervisors, build the adapter with interject, and make the foreground guard accept `block_until_ms: 0` and refuse long values **[I]**.

## Approaches that failed

All of these happened during the work **[M]**.

- **Counting only final answers.** The baseline script ignored `progress` rows. Any rerun should count them.
- **Blaming slow writing for OpenCode's waits.** An earlier version of this research put the local model at 7 to 8 tokens per second. That divided output by the whole model step, which includes reading the prompt and waiting for a slot. The server log shows 62 tokens per second at the median.
- **Matching Codex messages by `notification_id`.** Codex logs carry `[cas #id …]` instead. Take the earliest match; a later copy in a successor session looked like a 350 s delivery delay.
- **Running Codex in the workspace sandbox inside another sandbox.** Every command failed, so that round was discarded and rerun with full access.
- **Steering Codex with a subagent's turn ID.** It was refused. Filter `turn/started` by thread.
- **Using a long foreground command to test Antigravity.** It backgrounds the command within 10 s, so the test looks fast. Many short commands in one turn match real supervisors.
- **Sharing a tmux server between Antigravity runs.** It reused the first run's home folder, so those runs were discarded.
- **Triggering "status?" on OpenCode's first tool call.** It fired on a file read, before the job had started.
- **Reconnecting OpenCode's `cas` server before fixing harness recognition.** Every tool call was refused.
- **Pressing Enter at Claude Code's folder-trust prompt.** It chose "No, exit".
- **Sending plain `session/prompt` to a busy Grok.** It was queued like a terminal message.

Not tested: the Claude and Codex ACP adapters (read, not run), macOS, and Commander's screen end to end.

## Sources

Vendor documentation was read on January 1, 2027. Most pages carry no version, so behaviour marked **[M]** was checked against the installed program. The raw logs hold private sessions and are not published.

- **Claude Code:** [interactive mode](https://code.claude.com/docs/en/interactive-mode), [subagents](https://code.claude.com/docs/en/sub-agents), [agent teams](https://code.claude.com/docs/en/agent-teams), [tools](https://code.claude.com/docs/en/tools-reference), [hooks](https://code.claude.com/docs/en/hooks), [SDK overview](https://code.claude.com/docs/en/agent-sdk/overview), [SDK priorities](https://code.claude.com/docs/en/agent-sdk/typescript), [legal](https://code.claude.com/docs/en/legal-and-compliance)
- **Codex:** [app server](https://learn.chatgpt.com/docs/app-server), [subagents](https://learn.chatgpt.com/docs/agent-configuration/subagents), [releases](https://github.com/openai/codex/releases), [ACP request](https://github.com/openai/codex/issues/30052)
- **Antigravity:** [settings](https://antigravity.google/docs/cli/reference/), [1.2.14 release](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.2.14), [ACP](https://antigravity.google/docs/ide/extensions/acp/), [subagents](https://antigravity.google/docs/subagents/), [hooks](https://antigravity.google/docs/hooks/), [`/btw`](https://antigravity.google/docs/commands/btw/), [no signal when a steered message is read](https://github.com/google-antigravity/antigravity-cli/issues/2422)
- **OpenCode:** source at v2.7.0 (`0bca64a`), [ACP](https://opencode.ai/docs/cli/acp), [steering pull request](https://github.com/anomalyco/opencode/pull/54394)
- **Grok:** the user guide shipped with 1.0.122, [keyboard shortcuts](https://docs.grok.com/build/keyboard-shortcuts)
- **ACP:** [v2 prompt lifecycle](https://agentclientprotocol.com/protocol/v2/prompt-lifecycle)
