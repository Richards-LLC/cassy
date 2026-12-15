use super::{Check, CheckStatus};
use crate::memory_secrets::Found;
use std::path::Path;

const NAME: &str = "memory secrets";

pub(super) fn check(cas_root: &Path) -> Check {
    match scan(cas_root) {
        Ok(found) => check_for(&found),
        Err(error) => Check::new(NAME, CheckStatus::Warning, format!("cannot scan memories: {error}")),
    }
}

// Read the table itself: the store's listings stop at the newest 10000 rows
// and would leave an older secret unreported.
fn scan(cas_root: &Path) -> rusqlite::Result<Vec<(String, Found)>> {
    let conn = rusqlite::Connection::open_with_flags(
        cas_root.join("cas.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let mut rows = conn.prepare("SELECT id, title, content FROM entries ORDER BY id")?;
    let mut found = Vec::new();
    for row in rows.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?, row.get::<_, String>(2)?))
    })? {
        let (id, title, content) = row?;
        if let Some(hit) = crate::memory_secrets::find(title.as_deref(), Some(content.as_str())) {
            found.push((id, hit));
        }
    }
    Ok(found)
}

fn check_for(found: &[(String, Found)]) -> Check {
    if found.is_empty() {
        return Check::new(NAME, CheckStatus::Ok, "no memory holds a secret-shaped value");
    }
    let mut lines = vec![format!(
        "{} memor{} hold{} a secret-shaped value (report only; values are never printed):",
        found.len(),
        if found.len() == 1 { "y" } else { "ies" },
        if found.len() == 1 { "s" } else { "" },
    )];
    lines.extend(found.iter().map(|(id, hit)| format!("  {id}: {} holds {}", hit.field, hit.kind)));
    lines.push(format!(
        "Way back: rewrite each one redacted (`memory action=update id=<id> content=...`), keep the value in the secret store (Commander kind=secret, saved under {}), and rotate the credential: it has already been stored and may have synced. Doctor changes nothing.",
        crate::config::DEFAULT_SECRETS_DESTINATION,
    ));
    Check::new(NAME, CheckStatus::Warning, lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token() -> String {
        format!("sk-live-{}", "a1B2c3D4e5".repeat(4))
    }

    #[test]
    fn doctor_lists_every_secret_bearing_memory_beyond_the_store_listing_limit_cas_7c32() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        drop(crate::store::open_store_local(&root).unwrap());
        let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        conn.execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 10000)
             INSERT INTO entries (id, created, content, archived)
             SELECT 'clean-' || a.v || '-' || n.i, '2026-01-01T00:00:00Z', 'Authorization: REDACTED', a.v
             FROM n, (SELECT 0 AS v UNION ALL SELECT 1) a;",
        )
        .unwrap();
        assert!(matches!(check(&root).status, CheckStatus::Ok), "{}", check(&root).message);

        let value = token();
        conn.execute_batch(&format!(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 25)
             INSERT INTO entries (id, created, content) SELECT 'leak-' || n.i, '2020-01-01T00:00:00Z', 'key: {value}' FROM n;
             INSERT INTO entries (id, created, title, content, archived)
             VALUES ('old-archived', '2020-01-01T00:00:00Z', 'key {value}', 'ordinary', 1);"
        ))
        .unwrap();
        let report = check(&root);
        assert!(matches!(report.status, CheckStatus::Warning), "{}", report.message);
        assert!(report.message.contains("leak-25"), "{}", report.message);
        assert!(report.message.contains("old-archived"), "{}", report.message);
        assert!(!report.message.contains("clean-0-1"), "{}", report.message);
        assert!(!report.message.contains(&value), "{}", report.message);
    }
}
