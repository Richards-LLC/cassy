use super::*;

const STYLES: &str = "diff --git a/tool.py b/tool.py
--- a/tool.py
+++ b/tool.py
@@ -0,0 +1,3 @@
+#!/usr/bin/env python3
+# bump the counter
+print(1)
diff --git a/web.ts b/web.ts
--- a/web.ts
+++ b/web.ts
@@ -0,0 +1,5 @@
+/* first
+ * second */
+export const a = 1;
+// third
+export const b = 2;
";

#[test]
fn comment_runs_follow_each_language_style() {
    let all = runs(STYLES);
    let found: Vec<(&str, usize, usize)> = all
        .iter()
        .map(|run| (run.path.as_str(), run.first, run.last))
        .collect();
    assert_eq!(
        found,
        [("tool.py", 2, 2), ("web.ts", 1, 2), ("web.ts", 4, 4)]
    );
}
