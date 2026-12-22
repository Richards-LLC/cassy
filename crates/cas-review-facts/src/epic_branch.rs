//! The canonical branch name of an epic.

/// Convert a title to a branch-safe slug for epic branches
///
/// Creates branch names like `epic/add-user-authentication` from titles.
fn slugify_for_branch(title: &str) -> String {
    title
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .chars()
        .take(50)
        .collect()
}

/// Return the canonical branch name for a newly-created epic.
///
/// Keep the task id outside the truncated title slug so two long titles cannot
/// silently collide, and so every creator/consumer agrees on the same ref.
pub fn epic_branch_name(title: &str, epic_id: &str) -> String {
    let slugified = slugify_for_branch(title);
    let slug = slugified.trim_end_matches('-');
    format!("epic/{slug}-{}", epic_id.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epic_branch_name_keeps_id_after_long_title_slug() {
        let title = "A deliberately long epic title whose slug must be truncated before the id suffix";

        assert_eq!(
            epic_branch_name(title, "cas-3228"),
            "epic/a-deliberately-long-epic-title-whose-slug-must-be-cas-3228"
        );
    }

    #[test]
    fn test_slugify_for_branch_simple() {
        assert_eq!(slugify_for_branch("Add User Auth"), "add-user-auth");
        assert_eq!(slugify_for_branch("Simple Title"), "simple-title");
    }

    #[test]
    fn test_slugify_for_branch_special_chars() {
        assert_eq!(slugify_for_branch("Fix Bug #123"), "fix-bug-123");
        assert_eq!(slugify_for_branch("Add @feature!"), "add-feature");
        assert_eq!(
            slugify_for_branch("Special!@#$%^&*()Chars"),
            "special-chars"
        );
    }

    #[test]
    fn test_slugify_for_branch_multiple_spaces() {
        assert_eq!(slugify_for_branch("Multiple   Spaces"), "multiple-spaces");
        assert_eq!(
            slugify_for_branch("  Leading Trailing  "),
            "leading-trailing"
        );
    }

    #[test]
    fn test_slugify_for_branch_truncation() {
        // Test that long titles are truncated to 50 chars
        let long_title = "A".repeat(100);
        let result = slugify_for_branch(&long_title);
        assert_eq!(result.len(), 50);
        assert!(result.chars().all(|c| c == 'a'));
    }

    #[test]
    fn test_slugify_for_branch_preserves_numbers() {
        assert_eq!(
            slugify_for_branch("Version 2.0 Release"),
            "version-2-0-release"
        );
        assert_eq!(slugify_for_branch("Cassy v1"), "cassy-v1");
    }
}
