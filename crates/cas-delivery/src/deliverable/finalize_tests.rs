use super::*;

/// A project-local Playwright that refuses a multi-process launch with the
/// Chromium failure a macOS worker's Seatbelt profile caused, and records
/// every launch into the PDF it prints.
const SEATBELT_PLAYWRIGHT: &str = r#"
const fs = require('node:fs');
const launches = [];
module.exports = { chromium: {
  executablePath: () => '/missing/chromium',
  async launch(options) {
    const args = options.args || [];
    launches.push({ args, tmp: (options.env || {}).MAC_CHROMIUM_TMPDIR || null });
    if (!args.includes('--single-process')) {
      throw new Error('browserType.launch: Target page, context or browser has been closed\n[pid=7][err] [1229/115346.406147:FATAL:base/apple/mach_port_rendezvous_mac.cc:159] Check failed: kr == KERN_SUCCESS. bootstrap_check_in org.chromium.Chromium.MachPortRendezvousServer.7: Permission denied (1100)');
    }
    const page = {
      async route() {}, async goto() {}, async emulateMedia() {},
      async evaluate() { return { color: 'GrayText', font: 'monospace' }; },
      async pdf({ path }) { fs.writeFileSync(path, JSON.stringify(launches)); },
    };
    return { async newPage() { return page; }, async close() {} };
  },
} };
"#;

/// cas-c6b02ffb: an isolated macOS worker's sandbox refuses the Mach service
/// Chromium registers for its child processes. The printer launches normally
/// first, retries only that refusal once in a single process spooling to the
/// granted temporary directory, and prints.
#[test]
fn print_retries_a_seatbelt_refused_chromium_launch_in_one_process() {
    let root = tempfile::tempdir().unwrap();
    let module = root.path().join("hub-web/node_modules/playwright");
    fs::create_dir_all(&module).unwrap();
    fs::write(module.join("package.json"), r#"{"name":"playwright","main":"index.js"}"#).unwrap();
    fs::write(module.join("index.js"), SEATBELT_PLAYWRIGHT).unwrap();
    let html = root.path().join("report.html");
    fs::write(&html, "<!doctype html><h1>Report</h1>").unwrap();
    let request = FinalizeRequest {
        draft: html.clone(),
        out: html.clone(),
        audience: Audience::Customer,
        root: root.path().to_path_buf(),
        surface: None,
        brand_guide: None,
        tokens: None,
        allow: Vec::new(),
        budget: Budget::for_audience(Audience::Customer),
        papers: vec![Paper::Letter],
        pdf_dir: None,
        check_dir: None,
        author: None,
    };
    let workspace = Workspace::materialize(&[PRINT]).unwrap();
    let pdf_dir = root.path().join("pdf");

    let blocked = print(&workspace, &request, &html, &pdf_dir).unwrap();

    assert_eq!(blocked, None);
    let launches: Value =
        serde_json::from_slice(&fs::read(pdf_dir.join("report-Letter.pdf")).unwrap()).unwrap();
    let launches = launches.as_array().unwrap();
    assert_eq!(launches.len(), 2, "{launches:?}");
    assert_eq!(launches[0]["args"], serde_json::json!([]), "{launches:?}");
    assert_eq!(launches[0]["tmp"], Value::Null, "{launches:?}");
    assert_eq!(launches[1]["args"], serde_json::json!(["--single-process"]), "{launches:?}");
    assert!(launches[1]["tmp"].as_str().is_some_and(|tmp| !tmp.is_empty()), "{launches:?}");
}
