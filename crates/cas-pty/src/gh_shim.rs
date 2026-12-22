//! cas-0cd56: a `gh` ahead of the real one on an agent's PATH. It hands the
//! call to this `cas` build, which answers reads from Cassy's shared
//! conditional cache; where `cas` is gone it is the real `gh`.
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const SCRIPT: &str = r#"#!/bin/sh
# Managed by Cassy; rewritten at every agent launch.
dir=${0%/*}
PATH=$(printf '%s' "$PATH" | tr ':' '\n' | grep -vxF "$dir" | paste -sd: -)
export PATH
if [ -x @CAS@ ]; then exec @CAS@ --internal-gh-shim "$@"; fi
exec gh "$@"
"#;

/// `~/.cas/bin`, holding the shim for the running `cas`. Any other program
/// (a test binary) leaves it alone: it has no `--internal-gh-shim` to answer.
pub fn install() -> Option<PathBuf> {
    let cas = cas_program(std::env::current_exe().ok()?)?;
    let dir = dirs::home_dir()?.join(".cas/bin");
    install_in(&dir, &cas).ok()?;
    Some(dir)
}

/// `exe` when it is `cas`. An update under a running `cas` makes Linux name
/// the old image `cas (deleted)`; the new `cas` is at the same path.
fn cas_program(exe: PathBuf) -> Option<PathBuf> {
    match exe.file_name()?.to_str()? {
        "cas" => Some(exe),
        "cas (deleted)" => Some(exe.with_file_name("cas")),
        _ => None,
    }
}

pub fn install_in(dir: &Path, cas: &Path) -> io::Result<()> {
    let quoted = format!("'{}'", cas.to_string_lossy().replace('\'', r"'\''"));
    let script = SCRIPT.replace("@CAS@", &quoted);
    let path = dir.join("gh");
    if std::fs::read_to_string(&path).is_ok_and(|current| current == script) {
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    let staging = dir.join(format!("gh.{}", std::process::id()));
    std::fs::write(&staging, script)?;
    std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(staging, path)
}

#[cfg(test)]
mod tests {
    use crate::test_env_guard::TestEnvGuard;
    use crate::{Pty, PtyConfig};

    /// cas-3b4e: a test run pointed the machine's `gh` at its libtest binary.
    #[tokio::test]
    async fn an_agent_launched_by_another_program_leaves_gh_alone_cas_3b4e() {
        let env = TestEnvGuard::temp_home();
        let gh = env.home().join(".cas/bin/gh");
        let launch = || {
            Pty::spawn("w", PtyConfig {
                command: "true".into(),
                env: vec![("CAS_AGENT_NAME".into(), "w".into())],
                ..PtyConfig::default()
            })
            .unwrap()
        };

        drop(launch());
        assert!(!gh.exists(), "{}", std::fs::read_to_string(&gh).unwrap());

        super::install_in(gh.parent().unwrap(), "/usr/local/bin/cas".as_ref()).unwrap();
        let installed = std::fs::read(&gh).unwrap();
        drop(launch());
        assert_eq!(std::fs::read(&gh).unwrap(), installed);

        for exe in ["/usr/local/bin/cas", "/usr/local/bin/cas (deleted)"] {
            assert_eq!(super::cas_program(exe.into()), Some("/usr/local/bin/cas".into()));
        }
    }
}
