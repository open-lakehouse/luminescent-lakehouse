//! [`TokenFile`]: the sink for a host on the operator's machine.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use factory_core::codehost::github::InstallationToken;
use factory_core::{Error, Result};

use super::Sink;

/// A file holding the token and a newline, readable only by its owner (mode
/// 0600), for a host the operator runs: its git credential helper and
/// `GH_TOKEN` read it.
///
/// Each write goes to a new file beside it, which is renamed over it, so a
/// reader sees the old token or the new one, never part of either, and the
/// file is 0600 whatever it was before. The directory is created when it's
/// missing. The file isn't removed when the server stops: the token in it
/// works until it expires, and the next start writes a new one.
#[derive(Debug, Clone)]
pub struct TokenFile {
    path: PathBuf,
}

impl TokenFile {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn put(path: &Path, token: &str) -> std::io::Result<()> {
        let dir = match path.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => dir,
            _ => Path::new("."),
        };
        std::fs::create_dir_all(dir)?;
        let name = path
            .file_name()
            .ok_or_else(|| std::io::Error::other("the token file's path names no file"))?;
        let mut temp_name = std::ffi::OsString::from(".");
        temp_name.push(name);
        temp_name.push(format!(".{}.tmp", std::process::id()));
        let temp = dir.join(temp_name);
        let written = (|| {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
                options.mode(0o600);
                let file = options.open(&temp)?;
                // A leftover temp file keeps its mode through `open`.
                file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
                write_all(file, token)
            }
            #[cfg(not(unix))]
            {
                write_all(options.open(&temp)?, token)
            }
        })()
        .and_then(|()| std::fs::rename(&temp, path));
        if written.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        written
    }
}

fn write_all(mut file: std::fs::File, token: &str) -> std::io::Result<()> {
    file.write_all(token.as_bytes())?;
    file.write_all(b"\n")?;
    file.sync_all()
}

#[async_trait::async_trait]
impl Sink for TokenFile {
    fn name(&self) -> String {
        format!("token file {}", self.path.display())
    }

    async fn write(
        &mut self,
        token: &InstallationToken,
    ) -> Result<std::result::Result<(), String>> {
        let path = self.path.clone();
        let secret = token.token.clone();
        tokio::task::spawn_blocking(move || Self::put(&path, &secret))
            .await
            .map_err(|e| Error::internal(format!("writing the token file: {e}")))?
            .map_err(|e| {
                Error::internal(format!(
                    "writing the token file {}: {e}",
                    self.path.display()
                ))
            })?;
        Ok(Ok(()))
    }
}
