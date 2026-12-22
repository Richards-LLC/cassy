use super::handoff_prior_holders;

#[test]
fn handoff_prior_holders_reads_transfer_audit_notes_cas_e33f() {
    let notes = "[2026-09-24 14:00] Handoff from alpha to beta: first\n\n\
                     free text mentioning Handoff from nobody\n\n\
                     [2026-09-24 15:00] SUPERVISOR FORCE-TRANSFER by sup: released live lease \
                     from 'beta', reassigned to 'gamma'\n\n\
                     [2026-09-24 16:00] Handoff from gamma to sup";
    assert_eq!(handoff_prior_holders(notes), vec!["gamma", "beta", "alpha"]);
}
