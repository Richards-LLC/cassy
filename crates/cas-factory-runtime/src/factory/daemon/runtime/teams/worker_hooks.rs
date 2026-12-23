//! Worker git-hook guards (cas-bea2, LAYER 2): the pre-commit and pre-push
//! hooks installed into each isolated factory worker checkout.

use super::TeamsManager;

impl TeamsManager {
    // ── Worker pre-commit guard (cas-bea2, LAYER 2) ───────────────────────

    /// Shell-form pre-commit hook content that hard-refuses commits on protected
    /// branches (main/master/staging). Installed into each isolated worker's
    /// git repo by [`Self::install_worker_pre_commit_hook`].
    ///
    /// Shell-form (`#!/bin/sh`) per the cas-7ecd scar — exec-form hooks trip
    /// Claude Code's /doctor validator regardless of Anthropic #58441 state.
    // gate[H-39 git-hook]: Worker pre-commit guard (layer 2)
    pub const WORKER_PRE_COMMIT_HOOK: &'static str = "#!/bin/sh
trap 'status=$?; if [ \"$status\" -ne 0 ]; then cas gates record-refusal --message \"[H-39]\" >/dev/null 2>&1 || true; fi; exit \"$status\"' EXIT
# Cassy factory worker guard — installed by `cas factory` when spawning isolated workers.
# Workers may ONLY commit on their own factory/<name> branch, or on their own
# per-task branch factory/<name>-<task-id> while factory/<name> is frozen for a
# parked delivery (cas-73b8). All other branches (main, master, staging, epic/*,
# arbitrary branches, and detached HEAD) are denied.
branch=$(git symbolic-ref --short HEAD 2>/dev/null)
expected=\"factory/$CAS_AGENT_NAME\"
own_task_branch() {
  case \"$1\" in
    \"$expected\"-*) suffix=${1#\"$expected\"-} ;;
    *) return 1 ;;
  esac
  case \"$suffix\" in
    \"\"|*[!A-Za-z0-9._-]*) return 1 ;;
    [A-Za-z]*-*) ;;
    *) return 1 ;;
  esac
  # cas-ea31: same grammar as Rust is_task_id_like: the character after the
  # first hyphen must be a letter or digit.
  case \"${suffix#*-}\" in
    [A-Za-z0-9]*) return 0 ;;
    *) return 1 ;;
  esac
}
# cas-c08d: the worker assigned the release cut may commit and push the one
# release/v<x.y.z> branch the project's release script recorded for this
# checkout; any other release/* or foreign branch stays refused.
release_cut_branch() {
  case \"$1\" in release/v*) ;; *) return 1 ;; esac
  record=$(git rev-parse --path-format=absolute --git-path cas/release-branch 2>/dev/null) || return 1
  [ \"$(cat \"$record\" 2>/dev/null)\" = \"$1\" ] || return 1
  cas hook WorkerReleaseCut >/dev/null
}
if [ -n \"$CAS_AGENT_NAME\" ] && release_cut_branch \"$branch\"; then
  exit 0
fi
if [ -n \"$CAS_AGENT_NAME\" ] && [ \"$branch\" != \"$expected\" ] && ! own_task_branch \"$branch\"; then
  echo \"Cassy COMMIT GUARD: worker '$CAS_AGENT_NAME' cannot commit from '$branch'.\" >&2
  echo \"Expected the exact worker branch '$expected', or your per-task branch '$expected-<task-id>'. The checkout may belong to another worker. [H-39]\" >&2
  exit 1
fi
case \"$branch\" in
  factory/*)
    exit 0
    ;;
  *)
    if [ -z \"$branch\" ]; then
      echo \"Cassy COMMIT GUARD: HEAD is detached — cannot determine branch.\" >&2
    else
      echo \"Cassy COMMIT GUARD: Cannot commit on '$branch'.\" >&2
    fi
    echo \"Workers may only commit on their factory/<name> branch. [H-39]\" >&2
    exit 1
    ;;
esac
";

    /// Push-time hard floor for cas-0efb / GH #337/#339. PreToolUse catches
    /// the ordinary model-visible path; this hook rechecks at Git's own push
    /// boundary, after any preceding command in a compound shell invocation.
    // gate[H-40 git-hook]: Worker pre-push guard
    pub const WORKER_PRE_PUSH_HOOK: &'static str = "#!/bin/sh
trap 'status=$?; if [ \"$status\" -ne 0 ]; then cas gates record-refusal --message \"[H-40]\" >/dev/null 2>&1 || true; fi; exit \"$status\"' EXIT
# Cassy factory worker push guard — installed by cas factory in the worker-private hooksPath.
branch=$(git symbolic-ref --short HEAD 2>/dev/null)
expected=\"factory/$CAS_AGENT_NAME\"
# cas-73b8: a worker's own per-task branch factory/<name>-<task-id> is also its
# own while factory/<name> is frozen for a parked delivery.
own_task_branch() {
  case \"$1\" in
    \"$expected\"-*) suffix=${1#\"$expected\"-} ;;
    *) return 1 ;;
  esac
  case \"$suffix\" in
    \"\"|*[!A-Za-z0-9._-]*) return 1 ;;
    [A-Za-z]*-*) ;;
    *) return 1 ;;
  esac
  # cas-ea31: same grammar as Rust is_task_id_like: the character after the
  # first hyphen must be a letter or digit.
  case \"${suffix#*-}\" in
    [A-Za-z0-9]*) return 0 ;;
    *) return 1 ;;
  esac
}
# cas-c08d: the worker assigned the release cut may commit and push the one
# release/v<x.y.z> branch the project's release script recorded for this
# checkout; any other release/* or foreign branch stays refused.
release_cut_branch() {
  case \"$1\" in release/v*) ;; *) return 1 ;; esac
  record=$(git rev-parse --path-format=absolute --git-path cas/release-branch 2>/dev/null) || return 1
  [ \"$(cat \"$record\" 2>/dev/null)\" = \"$1\" ] || return 1
  cas hook WorkerReleaseCut >/dev/null
}
record_push_rejection() {
  CAS_PUSH_GUARD_BRANCH=\"$branch\" CAS_PUSH_GUARD_REMOTE_REF=\"$1\" \\
    cas hook WorkerPushRejected 2>/dev/null || true
}
if [ -z \"$CAS_AGENT_NAME\" ]; then
  echo \"Cassy PUSH GUARD: CAS_AGENT_NAME is missing; cannot prove which factory branch this worker owns. [H-40]\" >&2
  exit 1
fi
if [ \"$branch\" != \"$expected\" ] && ! own_task_branch \"$branch\" && ! release_cut_branch \"$branch\"; then
  if record_push_rejection \"<head:$branch>\" | grep -qx 'supervisor-proof-route'; then
    echo \"Cassy PUSH GUARD: have the assigned worker publish '$branch' from its own session. [H-40]\" >&2
    echo 'If the worker sandbox blocks fast rows, run bash scripts/release-gate.sh --fast-rows --base <push-base> as the registered supervisor at the exact clean tip in the same Git common directory.' >&2
    echo 'Confirm the matching receipt and any required web proof, then have the worker run git push origin <owned-branch>. See the macOS sandbox instructions in cas-cli/docs/CONTRIBUTING.md.' >&2
    exit 1
  fi
  echo \"Cassy PUSH GUARD: worker '$CAS_AGENT_NAME' cannot push from '$branch' — this is not your branch.\" >&2
  echo \"Expected the exact worker branch '$expected' or your per-task branch '$expected-<task-id>'. Refusing to graft the current HEAD onto another branch. [H-40]\" >&2
  exit 1
fi
# Per-task work pushes only to its own name. On the reusable lane, also
# permit publishing an explicitly named preservation ref to that same name;
# HEAD:<another-task> must never turn this into a cross-task push.
refs=\"\"
zero_sha=0000000000000000000000000000000000000000
while read local_ref local_sha remote_ref remote_sha; do
  if [ \"$remote_ref\" != \"refs/heads/$branch\" ] && ! {
    [ \"$branch\" = \"$expected\" ] &&
    [ \"$local_ref\" = \"$remote_ref\" ] &&
    own_task_branch \"${remote_ref#refs/heads/}\";
  }; then
    record_push_rejection \"$remote_ref\" >/dev/null
    echo \"Cassy PUSH GUARD: worker '$CAS_AGENT_NAME' on '$branch' may push only to 'refs/heads/$branch', not '$remote_ref' — this is not your branch. [H-40]\" >&2
    exit 1
  fi
  # A checkpoint push is not a park. The CLI rechecks authoritative task,
  # delivery and review state before permitting this one non-FF exception.
  if [ \"$remote_sha\" != \"$zero_sha\" ] && {
    [ \"$local_sha\" = \"$zero_sha\" ] || ! git merge-base --is-ancestor \"$remote_sha\" \"$local_sha\";
  }; then
    if CAS_PUSH_GUARD_BRANCH=\"$branch\" CAS_PUSH_GUARD_REMOTE_REF=\"$remote_ref\" \\
      CAS_PUSH_GUARD_LOCAL_SHA=\"$local_sha\" CAS_PUSH_GUARD_REMOTE_SHA=\"$remote_sha\" \\
      cas hook WorkerCheckpointPush; then
      :
    else
      record_push_rejection \"$remote_ref\" >/dev/null
      if [ \"$local_sha\" = \"$zero_sha\" ]; then
        echo \"Cassy PUSH GUARD: deletion refused; only an unbound owned diagnostic ref may be removed. [H-40]\" >&2
      else
        echo \"Cassy PUSH GUARD: rewrite refused; only a verified InProgress checkpoint may be rebased. Merge the target into parked or reviewed deliveries. [H-40]\" >&2
      fi
      exit 1
    fi
  fi
  refs=\"$refs$local_ref $local_sha $remote_ref $remote_sha
\"
done
# cas-eac2 (operator D2): the repository's no-build fast rows run here, once,
# and lane CI no longer repeats them for factory pushes. The gate reuses a
# same-tip PASS receipt or runs the rows, and a missing tool fails the push.
fast_rows=\"$(git rev-parse --show-toplevel 2>/dev/null)/scripts/fast-rows-pre-push.sh\"
if [ -x \"$fast_rows\" ]; then
  printf '%s' \"$refs\" | \"$fast_rows\" \"$@\" || exit 1
fi
# cas-fee3: the project's declared cheap local gate (lint + touched tests),
# so failures stop here instead of costing a CI run. Unset means none.
local_gate=\"$(cas config get factory.worker_local_gate 2>/dev/null)\" || local_gate=\"\"
if [ -n \"$local_gate\" ]; then
  # A hung gate must not hold the push forever (default 10 minutes).
  limit=\"${CAS_LOCAL_GATE_TIMEOUT_SECS:-600}\"
  if command -v timeout >/dev/null 2>&1; then limiter=\"timeout $limit\";
  elif command -v gtimeout >/dev/null 2>&1; then limiter=\"gtimeout $limit\";
  else limiter=\"\"; echo \"Cassy PUSH GUARD: no timeout command; the local gate runs without a time limit.\" >&2; fi
  (cd \"$(git rev-parse --show-toplevel)\" && $limiter sh -c \"$local_gate\")
  gate_status=$?
  if [ \"$gate_status\" -eq 124 ] && [ -n \"$limiter\" ]; then
    echo \"Cassy PUSH GUARD: the project's local gate timed out after ${limit}s (factory.worker_local_gate: $local_gate). [H-40]\" >&2
    exit 1
  elif [ \"$gate_status\" -ne 0 ]; then
    echo \"Cassy PUSH GUARD: the project's local gate failed (factory.worker_local_gate: $local_gate). Fix it before pushing. [H-40]\" >&2
    exit 1
  fi
fi
exit 0
";

    /// Marker string that identifies a Cassy-installed guard hook (any version).
    pub const GUARD_MARKER: &'static str = "Cassy factory worker guard";

    /// The exact block header [`Self::write_guard_alongside`] appends when
    /// chaining the guard onto a pre-existing project hook. Also used by
    /// [`Self::cleanup_legacy_shared_guard`] to find where a chained Cassy
    /// block begins so it can be stripped without touching the project
    /// hook's own content. Keep these two in sync.
    const GUARD_SOURCING_HEADER: &'static str =
        "\n# Cassy factory worker guard (sourced by cas factory — do not remove)\n";

    /// Resolve an absolute path from a `git -C <dir> rev-parse --git-path <arg>`
    /// (or `--git-dir`) invocation. Relative results (as returned for plain,
    /// non-worktree repos) are joined against `dir` so callers always get an
    /// absolute path regardless of the process's own CWD.
    pub fn run_git_path(dir: &std::path::Path, args: &[&str]) -> anyhow::Result<std::path::PathBuf> {
        let dir_str = dir.to_string_lossy();
        let mut full_args: Vec<&str> = vec!["-C", &dir_str];
        full_args.extend_from_slice(args);
        let output = crate::bounded_process::Command::new("git").args(&full_args).output()?;
        if !output.status.success() {
            anyhow::bail!(
                "git {:?} failed in {:?}: {}",
                args,
                dir,
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let p = std::path::Path::new(&raw);
        Ok(if p.is_absolute() {
            std::path::PathBuf::from(p)
        } else {
            dir.join(p)
        })
    }

    /// Run a `git -C <dir> <args...>` command for side effects only (config
    /// writes), bailing with stderr context on non-zero exit.
    fn run_git_ok(dir: &std::path::Path, args: &[&str]) -> anyhow::Result<()> {
        let dir_str = dir.to_string_lossy();
        let mut full_args: Vec<&str> = vec!["-C", &dir_str];
        full_args.extend_from_slice(args);
        let output = crate::bounded_process::Command::new("git").args(&full_args).output()?;
        if !output.status.success() {
            anyhow::bail!(
                "git {:?} failed in {:?}: {}",
                args,
                dir,
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Ok(())
    }

    /// Write the composed guard hook at `hook_path` (inside `hooks_dir`),
    /// preserving `existing_content` (a pre-existing project pre-commit hook)
    /// by appending a sourcing line that dot-sources a sibling
    /// `pre-commit-cas-guard` file — mirrors the historical merge behavior so
    /// project hooks (e.g. a committed `.githooks/pre-commit` lint gate)
    /// still run.
    pub fn write_guard_alongside(
        hooks_dir: &std::path::Path,
        hook_path: &std::path::Path,
        existing_content: &str,
    ) -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let guard_path = hooks_dir.join("pre-commit-cas-guard");
        std::fs::write(&guard_path, Self::WORKER_PRE_COMMIT_HOOK)?;
        std::fs::set_permissions(&guard_path, std::fs::Permissions::from_mode(0o755))?;

        let sourcing_line = format!(
            "{}_cas_guard=\"$(git rev-parse --git-path hooks 2>/dev/null)/pre-commit-cas-guard\"\n\
             [ -f \"$_cas_guard\" ] && . \"$_cas_guard\"\n",
            Self::GUARD_SOURCING_HEADER,
        );
        let mut updated = existing_content.to_string();
        updated.push_str(&sourcing_line);
        std::fs::write(hook_path, &updated)?;
        std::fs::set_permissions(hook_path, std::fs::Permissions::from_mode(0o755))?;
        Ok(())
    }

    /// Put the Cassy pre-push guard before an existing project hook. Guard-first
    /// ordering is intentional: a project hook may exit successfully, which
    /// must not bypass the worker-identity check.
    fn write_push_guard_alongside(
        hooks_dir: &std::path::Path,
        hook_path: &std::path::Path,
        existing_content: &str,
    ) -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let project_hook = hooks_dir.join("pre-push-project-hook");
        std::fs::write(&project_hook, existing_content)?;
        std::fs::set_permissions(&project_hook, std::fs::Permissions::from_mode(0o755))?;

        let guard = Self::WORKER_PRE_PUSH_HOOK
            .strip_suffix("exit 0\n")
            .unwrap_or(Self::WORKER_PRE_PUSH_HOOK);
        // The guard consumed git's ref lines; hand them on to the project hook.
        let wrapper = format!(
            "{guard}project_hook=\"$(git rev-parse --git-path hooks 2>/dev/null)/pre-push-project-hook\"\n\
             [ -f \"$project_hook\" ] || exit 0\n\
             printf '%s' \"$refs\" | \"$project_hook\" \"$@\"\n"
        );
        std::fs::write(hook_path, wrapper)?;
        std::fs::set_permissions(hook_path, std::fs::Permissions::from_mode(0o755))?;
        Ok(())
    }

    /// Detect and remove a legacy Cassy worker guard that a pre-cas-2491 build
    /// wrote directly into the SHARED/common hooks directory.
    ///
    /// Before the worktree-scoping fix, `install_worker_pre_commit_hook`
    /// wrote unconditionally into whatever `git rev-parse --git-path hooks`
    /// reported — which, for the primary checkout, is the repo's real,
    /// permanent hooks directory. Any repo that ever ran an old `cas factory`
    /// session is left with a guard there that permanently blocks the
    /// owner's own commits on `main`/`master`, with no clean-shutdown path
    /// that would have removed it. This is a one-time migration: it runs
    /// every time a worker guard is (re)installed, targets the COMMON dir
    /// (not the worktree-private one), and is a no-op once the shared hook
    /// has been cleaned or never had a Cassy guard to begin with.
    ///
    /// - If the shared hook is guard-only (no evidence of a chained project
    ///   hook), the file is deleted outright — that matches exactly what the
    ///   pre-fix installer wrote when no project hook pre-existed.
    /// - If the guard was chained onto a project hook (contains
    ///   [`Self::GUARD_SOURCING_HEADER`]), only the appended Cassy block is
    ///   stripped and the sibling `pre-commit-cas-guard` file is removed;
    ///   the original project hook content is left untouched.
    fn cleanup_legacy_shared_guard(worktree_path: &std::path::Path) -> anyhow::Result<()> {
        let common_dir = Self::run_git_path(worktree_path, &["rev-parse", "--git-common-dir"])?;
        let shared_hooks_dir = common_dir.join("hooks");
        let shared_hook_path = shared_hooks_dir.join("pre-commit");

        if !shared_hook_path.exists() {
            return Ok(());
        }
        let content = match std::fs::read_to_string(&shared_hook_path) {
            Ok(c) => c,
            Err(_) => return Ok(()), // unreadable — not ours to touch
        };
        if !content.contains(Self::GUARD_MARKER) {
            return Ok(()); // not a Cassy guard (or already cleaned) — leave alone
        }

        if let Some(idx) = content.find(Self::GUARD_SOURCING_HEADER) {
            // Chained onto a project hook: keep everything before our
            // appended block, drop the sibling guard file.
            let stripped = content[..idx].to_string();
            std::fs::write(&shared_hook_path, &stripped)?;
            let sibling = shared_hooks_dir.join("pre-commit-cas-guard");
            if sibling.exists() {
                let _ = std::fs::remove_file(&sibling);
            }
            tracing::info!(
                "cas-2491 migration: stripped legacy Cassy guard chained onto project hook at {:?}",
                shared_hook_path
            );
        } else {
            // Guard-only file (the unconditional pre-cas-2491 case) — remove outright.
            std::fs::remove_file(&shared_hook_path)?;
            tracing::info!(
                "cas-2491 migration: removed legacy guard-only pre-commit hook at {:?}",
                shared_hook_path
            );
        }

        Ok(())
    }

    /// Install the Cassy worker commit and push guards, scoped to `worktree_path` alone.
    ///
    /// # Why not just `git rev-parse --git-path hooks` (cas-2491)
    ///
    /// Git worktrees are linked checkouts that share a single COMMON git dir —
    /// `git rev-parse --git-path hooks` resolves to that one shared hooks
    /// directory for the main checkout *and* every linked worktree alike. The
    /// original implementation installed straight into that shared path, so
    /// the guard it wrote for an isolated worker's worktree was, in fact, the
    /// *same file* backing `git commit` in the primary checkout. After the
    /// factory exited (or crashed) the guard stayed behind and silently
    /// blocked the repo owner's own commits on `main`/`master`.
    ///
    /// The fix scopes the guard to one worktree: each worktree gets a private
    /// hooks directory under its own (non-shared) git-dir —
    /// `$GIT_DIR/hooks-cas-guard`, where `$GIT_DIR` for a linked worktree is
    /// `<repo>/.git/worktrees/<name>` — and `core.hooksPath` is pointed at it
    /// by [`Self::scope_hooks_path`]. This is scoping, not teardown: it holds
    /// even if the factory is killed with `SIGKILL` and shutdown never runs,
    /// and the override disappears when the worktree itself is removed
    /// (`git worktree remove` deletes `$GIT_DIR/worktrees/<name>` outright).
    ///
    /// # Migration for already-leaked guards
    ///
    /// Scoping alone only stops *future* installs from leaking — it does
    /// nothing for a shared-hooks-dir guard a pre-fix build already wrote
    /// (which, on a real machine, silently blocks the owner's commits right
    /// now). Every call therefore starts with
    /// [`Self::cleanup_legacy_shared_guard`], which detects and removes that
    /// specific artifact before anything else runs.
    ///
    /// The push guard records blocked destinations as `WorkerPushBlocked`
    /// activity, so supervisors can see the incident even when the worker's
    /// harness never reaches its PreToolUse hook. Non-fatal failures are logged
    /// as warnings by callers — LAYER 1 (PreToolUse) and LAYER 3 (SessionStart)
    /// are the primary guards.
    pub fn install_worker_pre_commit_hook(
        worktree_path: &std::path::Path,
    ) -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt;

        // Migration (cas-2491): remove any guard a pre-fix build left behind
        // directly in the shared/common hooks dir, BEFORE inspecting that
        // location for a "pre-existing project hook" to preserve below —
        // otherwise a legacy Cassy guard would be mistaken for one and chained
        // into the new private hook instead of being cleaned up.
        Self::cleanup_legacy_shared_guard(worktree_path)?;

        // Private git-dir for this worktree: `.git` for a plain checkout, or
        // `.git/worktrees/<name>` for a linked worktree (never shared).
        let git_dir = Self::run_git_path(worktree_path, &["rev-parse", "--git-dir"])?;

        // Whatever hooks dir is *currently* effective (before we scope
        // anything) — on first install this is the shared/common dir; on
        // reinstall it's already our private dir from a prior call.
        let effective_hooks_dir = Self::run_git_path(worktree_path, &["rev-parse", "--git-path", "hooks"])?;

        let private_hooks_dir = git_dir.join("hooks-cas-guard");
        std::fs::create_dir_all(&private_hooks_dir)?;

        let hook_path = private_hooks_dir.join("pre-commit");
        let installed_hook = std::fs::read_to_string(&hook_path).unwrap_or_default();

        if installed_hook.contains(Self::GUARD_MARKER) {
            let (guard_path, installed_guard) =
                if installed_hook.contains(Self::GUARD_SOURCING_HEADER) {
                    let guard_path = private_hooks_dir.join("pre-commit-cas-guard");
                    let installed_guard = std::fs::read_to_string(&guard_path).unwrap_or_default();
                    (guard_path, installed_guard)
                } else {
                    (hook_path, installed_hook)
                };
            if installed_guard != Self::WORKER_PRE_COMMIT_HOOK {
                std::fs::write(&guard_path, Self::WORKER_PRE_COMMIT_HOOK)?;
                std::fs::set_permissions(&guard_path, std::fs::Permissions::from_mode(0o755))?;
                tracing::info!("Refreshed Cassy worker pre-commit guard at {:?}", guard_path);
            }
        } else {
            let preexisting_project_hook = effective_hooks_dir.join("pre-commit");
            if preexisting_project_hook != hook_path && preexisting_project_hook.exists() {
                let existing = std::fs::read_to_string(&preexisting_project_hook)?;
                Self::write_guard_alongside(&private_hooks_dir, &hook_path, &existing)?;
                tracing::info!(
                    "Installed Cassy worker pre-commit guard at {:?} (chained to existing project hook {:?})",
                    hook_path,
                    preexisting_project_hook
                );
            } else {
                std::fs::write(&hook_path, Self::WORKER_PRE_COMMIT_HOOK)?;
                std::fs::set_permissions(&hook_path, std::fs::Permissions::from_mode(0o755))?;
                tracing::info!("Installed Cassy worker pre-commit guard at {:?}", hook_path);
            }
        }

        let push_hook_path = private_hooks_dir.join("pre-push");
        let installed_push_guard = std::fs::read_to_string(&push_hook_path).unwrap_or_default();
        if installed_push_guard.contains("Cassy factory worker push guard") {
            // Refresh any installed guard in place, keeping its chain, so a
            // guard from a cas-38e7 build regains the fast-rows delegation.
            let chained = private_hooks_dir.join("pre-push-project-hook");
            if chained.exists() {
                let existing = std::fs::read_to_string(&chained)?;
                Self::write_push_guard_alongside(&private_hooks_dir, &push_hook_path, &existing)?;
            } else {
                std::fs::write(&push_hook_path, Self::WORKER_PRE_PUSH_HOOK)?;
            }
            tracing::info!("Refreshed Cassy worker pre-push guard at {:?}", push_hook_path);
        } else {
            let preexisting_project_hook = effective_hooks_dir.join("pre-push");
            if preexisting_project_hook.exists() {
                let existing = std::fs::read_to_string(&preexisting_project_hook)?;
                Self::write_push_guard_alongside(&private_hooks_dir, &push_hook_path, &existing)?;
                tracing::info!(
                    "Installed Cassy worker pre-push guard at {:?} (chained to existing project hook {:?})",
                    push_hook_path,
                    preexisting_project_hook
                );
            } else {
                std::fs::write(&push_hook_path, Self::WORKER_PRE_PUSH_HOOK)?;
                std::fs::set_permissions(&push_hook_path, std::fs::Permissions::from_mode(0o755))?;
                tracing::info!(
                    "Installed Cassy worker pre-push guard at {:?}",
                    push_hook_path
                );
            }
        }

        // Scope core.hooksPath to THIS worktree only, so the guard never
        // leaks into the main checkout or sibling worktrees (cas-2491). An
        // older build's extensions.worktreeConfig is retired once per repo at
        // factory start, never here ([`Self::migrate_worktree_config_extension`]).
        Self::scope_hooks_path(worktree_path, &git_dir, &private_hooks_dir)?;

        // A later `[core]` or include in the shared config can shadow the
        // include; say so instead of leaving the worker unguarded quietly.
        let effective = Self::run_git_path(worktree_path, &["config", "core.hooksPath"])?;
        if effective != private_hooks_dir {
            anyhow::bail!(
                "core.hooksPath for {:?} resolves to {:?}, not the Cassy guard {:?}; a later setting in the repo's git config shadows it",
                worktree_path, effective, private_hooks_dir
            );
        }
        Ok(())
    }

    /// File in a worktree's private git dir holding its `core.hooksPath`.
    const GUARD_CONFIG: &'static str = "cas-guard.config";

    /// Point `core.hooksPath` at `hooks_dir` for the checkout whose private git
    /// dir is `git_dir`, and for no other.
    ///
    /// The value lives in `$GIT_DIR/cas-guard.config`, pulled in by an
    /// `[includeIf "gitdir:$GIT_DIR"]` entry in the shared config (cas-31d0).
    /// `extensions.worktreeConfig` would scope it too, but go-git rejects that
    /// extension at any `core.repositoryformatversion`, so Antigravity lost its
    /// git event watcher in every Cassy repo. Includes Cassy wrote for a
    /// worktree that is gone are pruned here.
    fn scope_hooks_path(
        worktree_path: &std::path::Path,
        git_dir: &std::path::Path,
        hooks_dir: &std::path::Path,
    ) -> anyhow::Result<()> {
        Self::write_include(worktree_path, git_dir, Self::GUARD_CONFIG, &hooks_dir.to_string_lossy())?;

        let listed = crate::bounded_process::Command::new("git")
            .args(["-C", &worktree_path.to_string_lossy(), "config", "--local", "-z", "--get-regexp", r"^includeif\.gitdir:.*\.path$"])
            .output()?;
        for entry in String::from_utf8_lossy(&listed.stdout).split('\0') {
            let Some((key, value)) = entry.split_once('\n') else { continue };
            // Only the exact pair Cassy generates: an absolute
            // `<dir>/cas-guard.config` under the condition `gitdir:<dir>`.
            let path = std::path::Path::new(value);
            let generated = path.is_absolute()
                && path.file_name().is_some_and(|name| name == Self::GUARD_CONFIG)
                && path.parent().is_some_and(|dir| key == format!("includeif.gitdir:{}.path", Self::gitdir_pattern(dir)));
            if generated && !path.exists() {
                Self::run_git_ok(worktree_path, &["config", "--local", "--fixed-value", "--unset-all", key, value])?;
            }
        }
        Ok(())
    }

    /// `git_dir` as an `includeIf "gitdir:"` glob that matches it alone.
    fn gitdir_pattern(git_dir: &std::path::Path) -> String {
        let mut pattern = String::new();
        for c in git_dir.to_string_lossy().chars() {
            if matches!(c, '*' | '?' | '[' | ']' | '\\') {
                pattern.push('\\');
            }
            pattern.push(c);
        }
        pattern
    }

    /// Whether `<git_dir>/<file_name>` must be written to hold `core.hooksPath
    /// = hooks`: false when it already holds exactly that. An existing file
    /// that is not byte-for-byte what git writes for a hooks path Cassy sets
    /// there is owner data and an error; nothing is written over it.
    fn include_needs_write(git_dir: &std::path::Path, file_name: &str, hooks: &str) -> Result<bool, String> {
        let git_dir = std::fs::canonicalize(git_dir).map_err(|error| format!("could not resolve {}: {error}", git_dir.display()))?;
        let include = git_dir.join(file_name);
        let bytes = match std::fs::read(&include) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
            Err(error) => return Err(format!("could not read {}: {error}", include.display())),
        };
        if Self::git_generated_hooks_config(hooks)? == bytes {
            return Ok(false);
        }
        if file_name == Self::GUARD_CONFIG
            && Self::git_generated_hooks_config(&git_dir.join("hooks-cas-guard").to_string_lossy())? == bytes
        {
            return Ok(true);
        }
        Err(format!("{} holds settings Cassy did not write", include.display()))
    }

    /// Write `<git_dir>/<file_name>` setting `core.hooksPath = hooks` and add
    /// `[includeIf "gitdir:<git_dir>"] path = <that file>` to the shared config
    /// unless it is already there, beside any other path under it. Refuses
    /// when the file holds owner data ([`Self::include_needs_write`]).
    fn write_include(
        repo: &std::path::Path,
        git_dir: &std::path::Path,
        file_name: &str,
        hooks: &str,
    ) -> anyhow::Result<()> {
        let needs_write = Self::include_needs_write(git_dir, file_name, hooks).map_err(anyhow::Error::msg)?;
        let git_dir = std::fs::canonicalize(git_dir)?;
        let include = git_dir.join(file_name);
        let include = include.to_string_lossy();
        if needs_write {
            Self::run_git_ok(repo, &["config", "--file", &include, "core.hooksPath", hooks])?;
        }
        let key = format!("includeIf.gitdir:{}.path", Self::gitdir_pattern(&git_dir));
        let present = crate::bounded_process::Command::new("git")
            .args(["-C", &repo.to_string_lossy(), "config", "--local", "--fixed-value", "--get", &key, &include])
            .output()?;
        match present.status.code() {
            Some(0) => Ok(()),
            Some(1) => Self::run_git_ok(repo, &["config", "--local", "--add", &key, &include]),
            _ => anyhow::bail!("git config --fixed-value --get {key} failed: {}", String::from_utf8_lossy(&present.stderr)),
        }
    }

    /// Retire the `extensions.worktreeConfig` an older Cassy build enabled
    /// (cas-31d0): go-git, so Antigravity's git watcher, rejects any repo
    /// with that key. Runs once per repo at factory start and in
    /// `cas factory doctor --fix`, never per guard install.
    ///
    /// Fail closed: any read error, or any `config.worktree` whose bytes are
    /// not exactly what git writes for Cassy's own hooks path, keeps the
    /// extension and reports why. Otherwise each hooks path gets an include,
    /// every git dir is checked to resolve the same hooks path without
    /// worktree config, the extension is unset, every git dir is checked
    /// again, and the extension is set back if any check fails.
    /// `config.worktree` files are never edited or removed; with the
    /// extension off git ignores them.
    pub fn migrate_worktree_config_extension(repo: &std::path::Path) -> WorktreeConfigMigration {
        match Self::retire_worktree_config_extension(repo) {
            Ok(outcome) => outcome,
            Err(reason) => WorktreeConfigMigration::Kept(reason),
        }
    }

    fn retire_worktree_config_extension(repo: &std::path::Path) -> Result<WorktreeConfigMigration, String> {
        let dirs = match Self::worktree_config_plan(repo)? {
            None => return Ok(WorktreeConfigMigration::Absent),
            // A false key already keeps config.worktree out; only the key goes.
            Some(None) => {
                Self::unset_worktree_config_extension(repo)?;
                return Ok(WorktreeConfigMigration::Retired);
            }
            Some(Some(dirs)) => dirs,
        };
        // Before any write: what each git dir must resolve once worktree
        // config stops applying, and every include file is absent or Cassy's.
        let mut intended = Vec::new();
        for (git_dir, hooks) in &dirs {
            let expected = match hooks {
                Some(hooks) => {
                    Self::include_needs_write(git_dir, Self::include_file(hooks), hooks)?;
                    Some(hooks.clone())
                }
                None => Self::hooks_path_without_worktree_config(git_dir)?,
            };
            intended.push((git_dir, expected));
        }
        for (git_dir, hooks) in &dirs {
            if let Some(hooks) = hooks {
                Self::write_include(repo, git_dir, Self::include_file(hooks), hooks).map_err(|error| error.to_string())?;
            }
        }
        for (git_dir, expected) in &intended {
            let resolved = Self::hooks_path_without_worktree_config(git_dir)?;
            if &resolved != expected {
                return Err(format!(
                    "{} would resolve core.hooksPath to {resolved:?}, not {expected:?}, without worktree config; a setting in the shared config shadows Cassy's include",
                    git_dir.display()
                ));
            }
        }
        Self::unset_worktree_config_extension(repo)?;
        for (git_dir, expected) in &intended {
            let resolved = Self::hooks_path_without_worktree_config(git_dir);
            if resolved.as_ref() != Ok(expected) {
                Self::run_git_ok(repo, &["config", "--local", "extensions.worktreeConfig", "true"]).map_err(|error| error.to_string())?;
                return Err(format!(
                    "{} resolved core.hooksPath to {resolved:?}, not {expected:?}, after the extension was removed; it was set back",
                    git_dir.display()
                ));
            }
        }
        tracing::info!("cas-31d0: retired extensions.worktreeConfig in {}", repo.display());
        Ok(WorktreeConfigMigration::Retired)
    }

    /// The include file for a hooks path the migration carries over.
    fn include_file(hooks: &str) -> &'static str {
        if hooks == ".githooks" { "main-hooks.config" } else { Self::GUARD_CONFIG }
    }

    /// `None` when the repo has no `extensions.worktreeConfig`; `Some(None)`
    /// for an explicit false; otherwise every git dir (main and each entry in
    /// `worktrees/`) with the hooks path its `config.worktree` sets, which
    /// must be exactly what git writes for Cassy's guard or the main
    /// checkout's `.githooks`. Anything else is an error that keeps the
    /// extension.
    #[allow(clippy::type_complexity)]
    fn worktree_config_plan(
        repo: &std::path::Path,
    ) -> Result<Option<Option<Vec<(std::path::PathBuf, Option<String>)>>>, String> {
        let value = crate::bounded_process::Command::new("git")
            .args(["-C", &repo.to_string_lossy(), "config", "--local", "--type=bool", "--get", "extensions.worktreeConfig"])
            .output()
            .map_err(|error| format!("could not run git in {}: {error}", repo.display()))?;
        match (value.status.code(), String::from_utf8_lossy(&value.stdout).trim()) {
            (Some(1), _) => return Ok(None),
            (Some(0), "false") => return Ok(Some(None)),
            (Some(0), "true") => {}
            _ => return Err(format!("could not read extensions.worktreeConfig: {}", String::from_utf8_lossy(&value.stderr).trim())),
        }
        let common = crate::bounded_process::Command::new("git")
            .args(["-C", &repo.to_string_lossy(), "rev-parse", "--path-format=absolute", "--git-common-dir"])
            .output()
            .map_err(|error| format!("could not run git in {}: {error}", repo.display()))?;
        if !common.status.success() {
            return Err(format!("could not find the git dir: {}", String::from_utf8_lossy(&common.stderr).trim()));
        }
        let common = std::path::PathBuf::from(String::from_utf8_lossy(&common.stdout).trim());
        let mut linked = Vec::new();
        match std::fs::read_dir(common.join("worktrees")) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("could not list {}: {error}", common.join("worktrees").display())),
            Ok(entries) => {
                for entry in entries {
                    let entry = entry.map_err(|error| format!("could not list {}: {error}", common.join("worktrees").display()))?;
                    linked.push(entry.path());
                }
            }
        }
        linked.sort();
        let mut dirs = Vec::new();
        for (git_dir, main) in std::iter::once((common, true)).chain(linked.into_iter().map(|dir| (dir, false))) {
            let file = git_dir.join("config.worktree");
            let bytes = match std::fs::read(&file) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Err(error) => return Err(format!("could not read {}: {error}", file.display())),
            };
            let hooks = if bytes.is_empty() {
                None
            } else {
                let mut forms = vec![git_dir.join("hooks-cas-guard").to_string_lossy().into_owned()];
                if let Ok(canonical) = std::fs::canonicalize(&git_dir) {
                    forms.push(canonical.join("hooks-cas-guard").to_string_lossy().into_owned());
                }
                if main {
                    forms.push(".githooks".to_string());
                }
                let mut matched = None;
                for form in forms {
                    if Self::git_generated_hooks_config(&form)? == bytes {
                        matched = Some(form);
                        break;
                    }
                }
                Some(matched.ok_or_else(|| format!("{} holds settings Cassy did not write", file.display()))?)
            };
            dirs.push((git_dir, hooks));
        }
        Ok(Some(Some(dirs)))
    }

    /// The bytes git writes for a new config file holding only
    /// `core.hooksPath = hooks`.
    fn git_generated_hooks_config(hooks: &str) -> Result<Vec<u8>, String> {
        let scratch = tempfile::tempdir().map_err(|error| format!("could not create a scratch dir: {error}"))?;
        let file = scratch.path().join("config");
        let written = crate::bounded_process::Command::new("git")
            .args(["config", "--file", &file.to_string_lossy(), "core.hooksPath", hooks])
            .output()
            .map_err(|error| format!("could not run git: {error}"))?;
        if !written.status.success() {
            return Err(format!("git config --file failed: {}", String::from_utf8_lossy(&written.stderr).trim()));
        }
        std::fs::read(&file).map_err(|error| format!("could not read {}: {error}", file.display()))
    }

    /// The `core.hooksPath` git resolves for `git_dir`, ignoring worktree and
    /// command-line scope: the value it gets once worktree config is off.
    fn hooks_path_without_worktree_config(git_dir: &std::path::Path) -> Result<Option<String>, String> {
        let out = crate::bounded_process::Command::new("git")
            .arg(format!("--git-dir={}", git_dir.display()))
            .args(["config", "-z", "--show-scope", "--show-origin", "--get-all", "core.hooksPath"])
            .output()
            .map_err(|error| format!("could not run git for {}: {error}", git_dir.display()))?;
        match out.status.code() {
            Some(0) => {}
            Some(1) => return Ok(None),
            _ => return Err(format!("could not read core.hooksPath for {}: {}", git_dir.display(), String::from_utf8_lossy(&out.stderr).trim())),
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let fields = text.split('\0').collect::<Vec<_>>();
        Ok(fields
            .chunks_exact(3)
            .filter(|row| !matches!(row[0], "worktree" | "command"))
            .last()
            .map(|row| row[2].to_string()))
    }

    /// Remove `extensions.worktreeConfig`. Exit 5 means it is already gone.
    fn unset_worktree_config_extension(repo: &std::path::Path) -> Result<(), String> {
        let out = crate::bounded_process::Command::new("git")
            .args(["-C", &repo.to_string_lossy(), "config", "--local", "--unset-all", "extensions.worktreeConfig"])
            .output()
            .map_err(|error| format!("could not run git in {}: {error}", repo.display()))?;
        match out.status.code() {
            Some(0 | 5) => Ok(()),
            _ => Err(format!("could not remove extensions.worktreeConfig: {}", String::from_utf8_lossy(&out.stderr).trim())),
        }
    }

    /// The `cas factory doctor` finding for `repo`'s `extensions.worktreeConfig`:
    /// what is wrong and the step that fixes it. With `fix`, the migration
    /// runs first and its outcome is reported.
    pub fn worktree_config_extension_report(repo: &std::path::Path, fix: bool) -> Option<WorktreeConfigReport> {
        let manual = format!(
            "Resolve that, then rerun `cas factory doctor --fix`. Or, with no factory workers running, move any \
             per-worktree settings you keep and run `git -C '{}' config --unset-all extensions.worktreeConfig`.",
            repo.display().to_string().replace('\'', r"'\''")
        );
        let kept = |reason: String| WorktreeConfigReport {
            retired: false,
            detail: format!("extensions.worktreeConfig stays on, so Antigravity (go-git) cannot watch git here: {reason}"),
            step: Some(manual.clone()),
        };
        if fix {
            return match Self::migrate_worktree_config_extension(repo) {
                WorktreeConfigMigration::Absent => None,
                WorktreeConfigMigration::Retired => Some(WorktreeConfigReport {
                    retired: true,
                    detail: "removed extensions.worktreeConfig; every checkout keeps its hooks path".to_string(),
                    step: None,
                }),
                WorktreeConfigMigration::Kept(reason) => Some(kept(reason)),
            };
        }
        match Self::worktree_config_plan(repo) {
            Ok(None) => None,
            Ok(Some(_)) => Some(WorktreeConfigReport {
                retired: false,
                detail: "extensions.worktreeConfig is on, so Antigravity (go-git) cannot watch git here; Cassy can remove it".to_string(),
                step: Some("Run `cas factory doctor --fix`, or start the factory.".to_string()),
            }),
            Err(reason) => Some(kept(reason)),
        }
    }
}

/// Install or refresh the guards on a verified, isolated worker worktree.
pub(crate) fn prepare_worker_hooks(worktree_path: &std::path::Path) {
    if let Err(error) = TeamsManager::install_worker_pre_commit_hook(worktree_path) {
        tracing::warn!(%error, worktree = %worktree_path.display(), "Failed to install worker Git guards");
    }
}

/// Factory-start worktree preparation, shared by the daemon and in-process
/// launch paths: retire an older build's `extensions.worktreeConfig` once
/// (cas-31d0), then ensure and guard each worker's worktree off `base`.
pub fn prepare_worker_worktrees(
    manager: &mut crate::worktree::WorktreeManager,
    worker_names: &[String],
    base: &str,
) -> anyhow::Result<std::collections::HashMap<String, std::path::PathBuf>> {
    if let WorktreeConfigMigration::Kept(reason) = TeamsManager::migrate_worktree_config_extension(manager.repo_root()) {
        tracing::warn!("extensions.worktreeConfig kept; see `cas factory doctor`: {reason}");
    }
    let mut cwds = std::collections::HashMap::new();
    for name in worker_names {
        let worktree = manager.ensure_worker_worktree_from(name, base)?;
        crate::factory_isolation::verify_worker_worktree_binding(
            name,
            &worktree.path,
            Some(&worktree.branch),
        )?;
        prepare_worker_hooks(&worktree.path);
        cwds.insert(name.clone(), worktree.path.clone());
    }
    Ok(cwds)
}

/// Result of [`TeamsManager::migrate_worktree_config_extension`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeConfigMigration {
    /// The repo has no `extensions.worktreeConfig`.
    Absent,
    /// The key is gone and every git dir resolves the hooks path it had.
    Retired,
    /// The key stays; why.
    Kept(String),
}

/// A `cas factory doctor` row for `extensions.worktreeConfig` (cas-31d0).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeConfigReport {
    pub retired: bool,
    pub detail: String,
    pub step: Option<String>,
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests;
