use std::collections::BTreeMap;

use crate::builtins::*;

/// The checklist is a separate skill invocable via /cas-supervisor-checklist.
/// Bundling it into supervisor_guidance() would push the SessionStart
/// payload over the ~10KB harness cap (cas-ecd5, 2026-06-01).

/// SessionStart additionalContext gets truncated by the Claude Code harness
/// once the payload exceeds its ~10KB threshold (measured empirically by
/// cas-ecd5, 2026-06-01). The hard ceiling is 8192 bytes (~2KB headroom for
/// SessionStart banners: codemap freshness, agent identity, WIP banner). We
/// assert a slightly tighter 8000-byte soft cap (cas-b342) so a routine
/// punctuation/wording edit can't silently detonate the 8192 ceiling in CI —
/// ~192 bytes of guaranteed slack. Over the soft cap: move content into
/// cas-supervisor/references/ rather than inlining it in cas-supervisor.md.
/// See memory `project_session_start_truncation.md`.
#[test]
fn test_supervisor_guidance_under_8kb() {
    let guide = supervisor_guidance();
    let headroom = SUPERVISOR_GUIDANCE_HARD_CEILING_BYTES.saturating_sub(guide.len());
    assert!(
        guide.len() < SUPERVISOR_GUIDANCE_HARD_CEILING_BYTES,
        "supervisor_guidance is {} bytes — over the {SUPERVISOR_GUIDANCE_HARD_CEILING_BYTES}B SessionStart ceiling. \
         Move content into cas-supervisor/references/ instead of \
         inlining it in cas-supervisor.md.",
        guide.len()
    );
    assert!(
        guide.len() <= SUPERVISOR_GUIDANCE_SOFT_CAP_BYTES,
        "supervisor_guidance is {} bytes — over the {SUPERVISOR_GUIDANCE_SOFT_CAP_BYTES}B soft cap (only \
         {}B from the {SUPERVISOR_GUIDANCE_HARD_CEILING_BYTES}B hard ceiling). Trim body prose or move it \
         into cas-supervisor/references/ to keep CI headroom.",
        guide.len(),
        SUPERVISOR_GUIDANCE_HARD_CEILING_BYTES - guide.len()
    );
    assert!(
        headroom >= crate::handlers::session_budget::SESSION_START_MIN_HEADROOM_BYTES,
        "supervisor_guidance is {} bytes — only {headroom}B remains below the \
         {SUPERVISOR_GUIDANCE_HARD_CEILING_BYTES}B hard ceiling; keep at least {}B of \
         SessionStart headroom by moving detail into cas-supervisor/references/",
        guide.len(),
        crate::handlers::session_budget::SESSION_START_MIN_HEADROOM_BYTES
    );
}

/// cas-8ad7d: bound what the guidance *leaves behind*, not only its own size.
///
/// `test_supervisor_guidance_under_8kb` above bounds this text as a
/// component. Nothing bounded the remainder of the 9KB SessionStart budget,
/// so in cas-caaf the protected content grew until the assembler compacted a
/// real evidence section — the GitHub issue titles — and the only signal was
/// a test that failed on one machine and passed in CI.
#[test]
fn supervisor_guidance_leaves_room_for_the_rest_of_the_session_start_payload() {
    use crate::handlers::session_budget::{
        SESSION_START_BUDGET_BYTES, SESSION_START_GUIDANCE_REMAINDER_FLOOR_BYTES,
    };

    let guidance = supervisor_guidance();
    let remainder = SESSION_START_BUDGET_BYTES.saturating_sub(guidance.len());
    assert!(
        remainder >= SESSION_START_GUIDANCE_REMAINDER_FLOOR_BYTES,
        "supervisor_guidance is {} bytes, leaving only {remainder}B of the \
         {SESSION_START_BUDGET_BYTES}B SessionStart budget for everything else — under the \
         {SESSION_START_GUIDANCE_REMAINDER_FLOOR_BYTES}B floor.\n\
         The remainder pays for the protected Cassy context header and agent coordination \
         line first, so the next thing to be compacted is the Static tier: Available Skills, \
         Connected MCP Tools, then the Codex worker note — and after those the Context tier, \
         which is where the GitHub issue triage titles and Ready Tasks live.\n\
         Move detail into cas-supervisor/references/ rather than growing this body.",
        guidance.len()
    );
}

/// The matrix cas-8ad7d asks for: the same bound with the Codex worker note
/// present, which is appended to this guidance whenever a supervisor is
/// coordinating Codex workers. The note is degradable since cas-caaf, so it
/// must not push an evidence section out — but it still competes, and this
/// states the total the budget has to absorb.
#[test]
fn the_codex_worker_matrix_still_fits_the_session_start_budget() {
    use crate::handlers::session_budget::SESSION_START_BUDGET_BYTES;
    use cas_core::hooks::context::coordination::CODEX_WORKER_COORDINATION_NOTE;

    let guidance = supervisor_guidance();
    for (label, extra) in [
        ("CAS_FACTORY_WORKER_CLI unset", ""),
        (
            "CAS_FACTORY_WORKER_CLI=codex",
            CODEX_WORKER_COORDINATION_NOTE,
        ),
    ] {
        let total = guidance.len() + extra.len();
        assert!(
            total < SESSION_START_BUDGET_BYTES,
            "{label}: guidance plus role-note is {total}B, at or over the whole \
             {SESSION_START_BUDGET_BYTES}B budget — every other section would be dropped"
        );
        let remainder = SESSION_START_BUDGET_BYTES - total;
        assert!(
            remainder >= 1_400,
            "{label}: only {remainder}B left of the {SESSION_START_BUDGET_BYTES}B budget \
             after guidance ({}B) and role note ({}B). The protected context header and \
             agent coordination line alone need about 1.1KB, so the evidence sections would \
             compact. Trim cas-supervisor.md or shorten the note.",
            guidance.len(),
            extra.len()
        );
    }
}

/// The SessionStart half of builtins'
/// `unknown_reference_content_is_preserved_and_recorded_for_the_session_banner`,
/// which asserts `skipped_owned_references` returns this map.
#[test]
fn unknown_reference_session_banner_names_the_skipped_path() {
    const PATH: &str = "skills/cas-test/references/customized.md";
    let skipped = BTreeMap::from([("claude".to_string(), vec![PATH.to_string()])]);
    let banner =
        crate::handlers::session_hygiene::render_stale_reference_banner(&skipped);
    assert!(
        banner.full.contains(PATH) && banner.full.contains("cas update --sync"),
        "the banner must name the skipped path and the acceptance remediation: {}",
        banner.full
    );
}
