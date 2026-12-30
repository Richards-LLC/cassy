//! 1Password service-account tokens, one private file per account. No error or status carries token text.

use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

const LIMIT: u64 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TokenError {
    #[error("no private folder for 1Password tokens: {0}")]
    NoFolder(&'static str),
    #[error("the service account name must be 1 to 128 ASCII letters, digits, `-` or `_`")]
    InvalidAccount,
    #[error("the token must be one line of text on standard input, at most 64 KiB")]
    InvalidToken,
    #[error("no 1Password token is saved for {account}; pipe it to `cas guide token set --account {account}`")]
    Missing { account: String },
    #[error("{} is unsafe: {problem}; {fix}", .path.display())]
    Unsafe { path: PathBuf, problem: &'static str, fix: String },
    #[error("could not {action} {}: {kind}", .path.display())]
    Io { action: &'static str, path: PathBuf, kind: ErrorKind },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenStore {
    dir: PathBuf,
}

impl TokenStore {
    /// `CAS_OP_TOKENS_DIR`, else `cas/op-tokens` in the user's config folder.
    pub fn configured() -> Result<Self, TokenError> {
        let set = |name| std::env::var_os(name).filter(|dir| !dir.is_empty()).map(PathBuf::from);
        if let Some(dir) = set("CAS_OP_TOKENS_DIR") {
            if !dir.is_absolute() || dir.components().any(|part| part == Component::ParentDir) {
                return Err(TokenError::NoFolder("CAS_OP_TOKENS_DIR is not an absolute path without `..`"));
            }
            if in_git_tree(&dir) {
                return Err(TokenError::NoFolder("CAS_OP_TOKENS_DIR is inside a Git working tree"));
            }
            // Rebuilt without a trailing slash, which would hide that the folder is a symlink.
            return Ok(Self { dir: dir.components().collect() });
        }
        let config = set("XDG_CONFIG_HOME").filter(|dir| dir.is_absolute()).or_else(|| dirs::home_dir().map(|home| home.join(".config")));
        Ok(Self { dir: config.ok_or(TokenError::NoFolder("HOME is not set"))?.join("cas/op-tokens") })
    }

    pub fn path(&self, account: &str) -> Result<PathBuf, TokenError> {
        let safe = (1..=128).contains(&account.len()) && account.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if safe { Ok(self.dir.join(format!("{account}.token"))) } else { Err(TokenError::InvalidAccount) }
    }

    /// Refuses a folder that someone else controls. One that does not exist yet is fine.
    fn check_folder(&self) -> Result<(), TokenError> {
        let meta = match std::fs::symlink_metadata(&self.dir) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            meta => meta.map_err(|error| TokenError::Io { action: "read", path: self.dir.clone(), kind: error.kind() })?,
        };
        if meta.is_dir() && owned(&meta) {
            return Ok(());
        }
        let fix = "move it away, then save the token again".into();
        Err(TokenError::Unsafe { path: self.dir.clone(), problem: "it is not a folder owned by you", fix })
    }

    /// Reads the token from `input` and replaces the account's file in one step.
    pub fn set(&self, account: &str, input: impl Read) -> Result<PathBuf, TokenError> {
        let path = self.path(account)?;
        let text = read(input).ok_or(TokenError::InvalidToken)?;
        let token = one_line(&text).ok_or(TokenError::InvalidToken)?;
        self.check_folder()?;
        let write = || -> std::io::Result<()> {
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&self.dir)?;
            std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700))?;
            let mut file = tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o600)).tempfile_in(&self.dir)?;
            file.write_all(token.as_bytes())?;
            file.as_file().sync_all()?;
            file.persist(&path)?;
            Ok(())
        };
        write().map_err(|error| TokenError::Io { action: "write", path: path.clone(), kind: error.kind() })?;
        Ok(path)
    }

    /// The saved token, only from a regular file that nobody but the current user can open.
    pub fn load(&self, account: &str) -> Result<String, TokenError> {
        let path = self.path(account)?;
        self.check_folder()?;
        let again = || format!("clear it, then run `cas guide token set --account {account}`");
        let refuse = |problem, fix| Err(TokenError::Unsafe { path: path.clone(), problem, fix });
        let file = match std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Err(TokenError::Missing { account: account.into() }),
            Err(error) if error.raw_os_error() == Some(libc::ELOOP) => return refuse("it is a symlink", again()),
            Err(error) if error.kind() == ErrorKind::PermissionDenied => {
                return refuse("you cannot open it", format!("run `chmod 700 '{}'`, then {}", self.dir.display(), again()));
            }
            Err(error) => return Err(TokenError::Io { action: "open", path, kind: error.kind() }),
        };
        let meta = file.metadata().map_err(|error| TokenError::Io { action: "read", path: path.clone(), kind: error.kind() })?;
        if !meta.is_file() || !owned(&meta) {
            return refuse("it is not a regular file owned by you", again());
        }
        if meta.mode() & 0o077 != 0 {
            return refuse("other users can open it", format!("run `chmod 600 '{}'`", path.display()));
        }
        match read(file).as_deref().and_then(one_line) {
            Some(token) => Ok(token.to_owned()),
            None => refuse("it does not hold one token", again()),
        }
    }

    /// Whether there was a file to remove.
    pub fn clear(&self, account: &str) -> Result<bool, TokenError> {
        let path = self.path(account)?;
        self.check_folder()?;
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(TokenError::Io { action: "remove", path, kind: error.kind() }),
        }
    }
}

fn owned(meta: &std::fs::Metadata) -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    meta.uid() == unsafe { libc::geteuid() }
}

/// Resolves the part of `dir` that exists, so a symlink into a checkout counts.
fn in_git_tree(dir: &Path) -> bool {
    let real = dir.ancestors().find_map(|dir| dir.canonicalize().ok()).unwrap_or_default();
    real.ancestors().any(|dir| dir.join(".git").try_exists().unwrap_or(true))
}

fn read(input: impl Read) -> Option<String> {
    let mut text = String::new();
    input.take(LIMIT + 1).read_to_string(&mut text).ok()?;
    (text.len() as u64 <= LIMIT).then_some(text)
}

fn one_line(text: &str) -> Option<&str> {
    let token = text.trim();
    (!token.is_empty() && !token.contains(char::is_control)).then_some(token)
}
