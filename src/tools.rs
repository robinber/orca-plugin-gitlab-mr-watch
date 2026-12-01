//! Finds the `glab` and `orca` executables.
//!
//! A plugin worker inherits Orca's `PATH`, which is minimal when Orca starts from the Finder, so
//! the usual installation folders are searched after it.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{self, Path, PathBuf};

const FALLBACK_FOLDERS: [&str; 3] = [
    "/opt/homebrew/bin",
    "/usr/local/bin",
    "/Applications/Orca.app/Contents/Resources/bin",
];

#[derive(Debug, thiserror::Error)]
pub(crate) enum ToolError {
    #[error("{name} was not found in PATH or the usual folders; pass --{name} <path>")]
    NotFound { name: &'static str },
    #[error("cannot resolve {}", .path.display())]
    Path {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// The explicit path when given, else the first executable named `name`.
pub(crate) fn locate(name: &'static str, explicit: Option<&Path>) -> Result<PathBuf, ToolError> {
    if let Some(path) = explicit {
        return path::absolute(path).map_err(|source| ToolError::Path {
            path: path.to_owned(),
            source,
        });
    }
    let path = env::var_os("PATH");
    find(name, path.as_deref(), &FALLBACK_FOLDERS).ok_or(ToolError::NotFound { name })
}

fn find(name: &str, path: Option<&OsStr>, fallbacks: &[&str]) -> Option<PathBuf> {
    path.into_iter()
        .flat_map(env::split_paths)
        .chain(fallbacks.iter().map(PathBuf::from))
        // A relative PATH entry would depend on the working directory.
        .filter(|folder| folder.is_absolute())
        .map(|folder| folder.join(name))
        .find(|candidate| is_executable_file(candidate))
}

fn is_executable_file(path: &Path) -> bool {
    // An unreadable candidate is simply not usable; the search goes on.
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(folder: &Path, name: &str, mode: u32) {
        let path = folder.join(name);
        fs::write(&path, "#!/bin/sh\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn path_wins_over_fallbacks_and_skips_non_executables() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let fallback = tempfile::tempdir().unwrap();
        tool(first.path(), "glab", 0o644);
        tool(second.path(), "glab", 0o755);
        tool(fallback.path(), "glab", 0o755);
        tool(fallback.path(), "orca", 0o755);
        let path = env::join_paths([first.path(), second.path()]).unwrap();
        let fallbacks = [fallback.path().to_str().unwrap()];
        assert_eq!(
            find("glab", Some(&path), &fallbacks),
            Some(second.path().join("glab"))
        );
        assert_eq!(
            find("orca", Some(&path), &fallbacks),
            Some(fallback.path().join("orca"))
        );
        assert_eq!(find("absent", Some(&path), &fallbacks), None);
    }

    #[test]
    fn relative_path_entries_are_ignored() {
        assert_eq!(find("sh", Some(OsStr::new("bin:.")), &[]), None);
        assert_eq!(
            find("sh", Some(OsStr::new("bin:/bin")), &[]),
            Some(PathBuf::from("/bin/sh"))
        );
    }
}
