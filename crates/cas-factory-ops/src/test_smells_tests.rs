use super::*;

fn kinds(path: &str, source: &str) -> Vec<(usize, Kind)> {
    scan(path, source).into_iter().map(|hit| (hit.line, hit.kind)).collect()
}

fn js(body: &str) -> String {
    format!("test('x', async ({{ page }}) => {{\n{body}\n}});\n")
}

#[test]
fn each_language_reports_its_waits_and_long_literals_at_their_line() {
    use Kind::*;
    let spec = "e2e/a.spec.ts";
    for (path, source, expected) in [
        (spec, js("await page.waitForTimeout(500);"), vec![WaitForTimeout]),
        (spec, js("while (!done) { await page.waitForTimeout(100); }"), vec![WaitForTimeout]),
        (spec, js("await page.goto('/', { waitUntil: 'networkidle' });"), vec![NetworkIdle]),
        (spec, js("await page.waitForLoadState('networkidle');"), vec![NetworkIdle]),
        (spec, js("await new Promise((r) => setTimeout(r, 300));"), vec![ScriptSleep]),
        (spec, js("await sleep(300);"), vec![ScriptSleep]),
        (spec, "it.each([1, 2])('x %s', async (n) => {\nawait new Promise((r) => setTimeout(r, 300));\n});".into(), vec![ScriptSleep]),
        (spec, "test.each`n`('x $n', async ({ n }) => {\nawait sleep(300);\n});".into(), vec![ScriptSleep]),
        (spec, "test.skipIf(ci)('x', async () => {\nawait page.waitForTimeout(300);\n});".into(), vec![WaitForTimeout]),
        (spec, js("await expect(row).toHaveText('Your statement is ready and was sent to the client');"), vec![LongLiteral]),
        ("src/a.test.js", js("assert.equal(text, 'Your statement is ready and was sent to the client');"), vec![LongLiteral]),
        ("src/lib.rs", "#[cfg(test)]\nmod tests { fn f() { std::thread::sleep(D); } }".into(), vec![RustSleep]),
        ("tests/a.rs", "#[tokio::test]\nasync fn f() { tokio::time::sleep(D).await; }".into(), vec![RustSleep]),
        (spec, "journey.stage('Open the seat', async () => {\nawait page.waitForTimeout(300);\n});".into(), vec![WaitForTimeout]),
        ("tests/a.rs", "#[tokio::test]\nasync fn f() -> anyhow::Result<()> { tokio::time::sleep(D).await; Ok(()) }".into(), vec![RustSleep]),
        ("tests/a.rs", "#[test]\nfn f() { rt.block_on(async { tokio::time::sleep(D).await; }); }".into(), vec![RustSleep]),
        ("src/a_tests.rs", "use std::{thread};\nfn f() { for _ in 0..3 { step(); thread::sleep(D); } }".into(), vec![RustSleep]),
        ("tests/a.rs", "\nfn f() { assert_eq!(text, \"Your statement is ready and was sent to the client\"); }".into(), vec![LongLiteral]),
        ("tests/a.rs", "\nfn f() { assert!(text.contains(\"Your statement is ready and was sent to the client\")); }".into(), vec![LongLiteral]),
    ] {
        let expected: Vec<_> = expected.into_iter().map(|kind| (2, kind)).collect();
        assert_eq!(kinds(path, &source), expected, "{path}: {source}");
    }
}

#[test]
fn near_misses_are_not_reported() {
    let spec = "e2e/a.spec.ts";
    for (path, source) in [
        ("src/retry.ts", "export async function retry() { await new Promise((r) => setTimeout(r, 300)); }".into()),
        ("src/retry.rs", "fn retry() { std::thread::sleep(backoff); }\n#[cfg(not(test))]\nfn go() { std::thread::sleep(D); }".into()),
        (spec, format!("vi.useFakeTimers();\n{}", js("await new Promise((r) => setTimeout(r, 300));"))),
        ("tests/a.rs", "#[tokio::test(start_paused = true)]\nasync fn f() { tokio::time::sleep(D).await; }".into()),
        ("e2e/fixtures/slow-server.mjs", "import test from 'node:test';\nawait new Promise((r) => setTimeout(r, 300));".into()),
        ("tests/tools/send.mjs", "await new Promise((r) => setTimeout(r, 300));".into()),
        (spec, js("// await page.waitForTimeout(500);\nconst s = 'await page.waitForTimeout(500)'; expect(state).toBe('networkidle');")),
        ("tests/a.rs", "// thread::sleep(D);\nfn f() { let script = \"std::thread::sleep(D); sleep 5\"; }".into()),
        (spec, js("for (let i = 0; i < 9 && !ready(); i++) await new Promise((r) => setTimeout(r, 50));")),
        ("tests/a.rs", "fn f() { loop { if done() { break; } std::thread::sleep(D); } }".into()),
        ("tests/a.rs", "fn f() { for _ in 0..9 { if done() { return; } std::thread::sleep(D); } }".into()),
        (spec, js("await page.route('**', async (route) => { await sleep(300); await route.continue(); });")),
        (spec, js("await Promise.race([ready, page.waitForTimeout(500)]);")),
        (spec, js("const late = new Promise((_, reject) => setTimeout(() => reject(new Error('late')), 500));")),
        (spec, js("await new Promise((r) => setTimeout(r, 0));")),
        ("tests/a.rs", "fn f() { std::thread::spawn(|| { std::thread::sleep(D); tx.send(1); }); }".into()),
        ("tests/a.rs", "fn slow() -> u32 { std::thread::sleep(D); 1 }".into()),
        ("tests/a.rs", "impl Runner for Slow { fn run(&self) { std::thread::sleep(D); } }".into()),
        (spec, js("expect(sql).toBe('SELECT a.id, b.id FROM a JOIN b ON a.id = b.a_id WHERE a.x = 1');")),
        ("tests/a.rs", "fn f() { assert_eq!(a, b, \"Your statement is ready and was sent to the client\"); }".into()),
    ] {
        assert_eq!(kinds(path, &source), [], "{path}: {source}");
    }
}

#[test]
fn an_opt_out_comment_carries_its_reason_or_none() {
    let allowed = |body: &str| scan("e2e/a.spec.ts", &js(body)).remove(0).allowed;
    let reason = Some("the lease expires on wall time".to_string());
    assert_eq!(allowed("await sleep(9); // cas-allow-wait: the lease expires on wall time"), reason);
    assert_eq!(allowed("/* cas-allow-wait: the lease expires on wall time */\nawait new Promise((r) =>\n  setTimeout(r, 9));"), reason);
    assert_eq!(allowed("await sleep(9); // cas-allow-wait:"), Some(String::new()));
    assert_eq!(allowed("log('cas-allow-wait: no');\nawait sleep(9);"), None);
}
