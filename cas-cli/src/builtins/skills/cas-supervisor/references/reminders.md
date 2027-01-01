# Reminder Discipline — Push First, One Bounded Checkpoint

Reminders cover quiet work and frozen-suite job checks, not acknowledgement, liveness, merge authority or task status. Start from lifecycle events and worker messages; on a reminder turn, read the authoritative task or worker state once, then act.

On Codex, start the job in the background and capture its OS PID. For example, for PID 12345, use `coordination action=remind remind_event=process_exit remind_filter='{"pid":12345}' remind_message="Read the job log and report its result"`. Record the log path in the reminder and end the turn. The factory wakes you on exit, including if the job finished before you armed the reminder. Read the result before reporting success.

## Decision table

| Situation | First action | Reminder? |
|---|---|---|
| Worker reports `MERGE REQUIRED` | Merge now; Cassy runs the verifier on any pre-merge dispatch it opens | No; cancel any phase reminder after |
| Parked merge refused only for pending CI | Let Cassy's armed exact-SHA retry finish | No; act only on its notice |
| Ordinary CI on a pushed or integrated SHA | Record the SHA and end the turn | One `ci_completed` or `branch_contained_in` reminder, never a delay |
| Frozen train suite | Background the wait and act on the completion notice | No short timers; the daemon watchdog is the backstop |
| Long release, publication or detached job | Record its receipt and end the turn | One event reminder, or the harness background-task notice |
| Context-pressure handoff | Commit, push, task note, explicit handoff | One time checkpoint only if no next owner can acknowledge in time |
| Blocked worker recovery | Read state and send one recovery instruction | Only when an external dependency could otherwise go quiet |

Never wait on CI with `gh run watch`, `gh pr checks --watch` or a `gh` loop, even in the background: each pass spends the GitHub quota every agent shares, and the daemon's watcher already reads CI once for every `ci_completed` subscriber (H-58 warns).

Keep one active reminder per task or phase and cancel it when the phase completes or state changes. Never arm a timer to catch operator messages or inbox updates: Commander already wakes you, and a missing wake is a defect to file. Without any movement, the daemon's progress watchdog wakes you after 45 minutes. With `factory.active_check_secs` set, the daemon also keeps one `ACTIVE-WORK CHECK` reminder pending while work is open (and an unwatched delivery gets one even when unset); act on it, and never hand-arm another.

## Workers

A worker records a detached command's log and next action in a progress note and uses its background-task notice. A capped build-admission refusal may use one timer to retry at its admission time. A context handoff is commit, push, task note and supervisor message.
