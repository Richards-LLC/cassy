use std::path::Path;

pub fn project_contains_js_ts(project_root: &Path) -> bool {
    project_contains_typescript_or_js(project_root, true)
}

pub fn project_contains_typescript(project_root: &Path) -> bool {
    project_contains_typescript_or_js(project_root, false)
}

fn project_contains_typescript_or_js(project_root: &Path, include_js: bool) -> bool {
    walkdir::WalkDir::new(project_root)
        .follow_links(false)
        .max_depth(4)
        .into_iter()
        .filter_entry(|entry| {
            !entry.file_type().is_dir()
                || !matches!(
                    entry.file_name().to_str(),
                    Some(".git" | ".cas" | "node_modules" | "target")
                )
        })
        .filter_map(Result::ok)
        .any(|entry| {
            entry.file_type().is_file()
                && match entry.path().extension().and_then(|ext| ext.to_str()) {
                    Some("ts" | "tsx" | "mts" | "cts") => true,
                    Some("js" | "jsx" | "mjs" | "cjs") => include_js,
                    _ => false,
                }
        })
}
