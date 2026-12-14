//! Embed the telemetry keys `telemetry` reads with `option_env!` from the
//! repository's `.env`, as cas-cli's build script does for its own crate.

use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // Repository root first, then cas-cli's own `.env`; the first one found wins.
    for path in ["../../.env", "../../cas-cli/.env"] {
        let path = Path::new(path);
        if !path.exists() {
            continue;
        }
        // Cargo treats a missing rerun input as perpetually dirty, so watch
        // only the file that exists.
        println!("cargo:rerun-if-changed={}", path.display());
        if let Ok(iter) = dotenvy::from_filename_iter(path) {
            for (key, value) in iter.flatten() {
                if key == "CAS_POSTHOG_API_KEY" || key == "POSTHOG_API_KEY" {
                    println!("cargo:rustc-env={key}={value}");
                }
            }
        }
        break;
    }
}
