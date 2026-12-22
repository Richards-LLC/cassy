use super::*;

/// AC2 (cas-ea51): storage stays full-width while rendering truncates, and
/// the "?" error sentinel survives truncation rather than panicking on an
/// out-of-bounds slice.
#[test]
fn head_sha_for_display_truncates_and_is_length_safe() {
    let full = "0123456789abcdef0123456789abcdef01234567";
    assert_eq!(head_sha_for_display(full), "01234567");
    // The documented degradation sentinel is shorter than the display
    // width — it must pass through, not panic.
    assert_eq!(head_sha_for_display("?"), "?");
    assert_eq!(head_sha_for_display(""), "");
    // A legacy short SHA already in the DB renders unchanged.
    assert_eq!(head_sha_for_display("abc1234"), "abc1234");
}
