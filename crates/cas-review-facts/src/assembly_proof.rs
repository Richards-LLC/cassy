//! The passing assembly proof an epic's notes record.

/// The latest `ASSEMBLY_PROOF:` line on an epic, only when passing (cas-4cbb):
/// the supervisor's single build and test of the epic tip.
pub fn assembly_proof_line(notes: &str) -> Option<String> {
    // A later failed assembly invalidates an earlier pass. A substring such
    // as result=PASSING is not a passing receipt.
    let line = notes
        .lines()
        .filter_map(|line| {
            let start = line.find("ASSEMBLY_PROOF:")?;
            Some(line[start..].trim())
        })
        .last()?;
    scoped_proof_receipt_field(line, "result=")
        .is_some_and(|result| result.eq_ignore_ascii_case("pass"))
        .then(|| line.to_string())
}

pub fn scoped_proof_receipt_field(line: &str, field: &str) -> Option<String> {
    let lower = line.to_ascii_lowercase();
    let start = lower.find(&field.to_ascii_lowercase())? + field.len();
    let value = line[start..].split_whitespace().next()?;
    let value = value.trim_matches(|character: char| ",;)]}".contains(character));
    (!value.is_empty()).then(|| value.to_string())
}

#[test]
fn assembly_proof_line_takes_the_latest_passing_epic_proof() {
    let notes = "[2026-09-24 10:00] PROGRESS ASSEMBLY_PROOF: head=aaa result=FAIL\n\
                     [2026-09-24 11:00] PROGRESS ASSEMBLY_PROOF: head=bbb result=PASS command=cargo nextest run -p cas\n\
                     [2026-09-24 12:00] PROGRESS unrelated note";
    assert_eq!(
        assembly_proof_line(notes).as_deref(),
        Some("ASSEMBLY_PROOF: head=bbb result=PASS command=cargo nextest run -p cas")
    );
    assert_eq!(assembly_proof_line("no proof here"), None);
    assert_eq!(assembly_proof_line("ASSEMBLY_PROOF: head=aaa result=PASS\nASSEMBLY_PROOF: head=aaa result=FAIL"), None);
    assert_eq!(assembly_proof_line("ASSEMBLY_PROOF: head=aaa result=PASSING"), None);
}
