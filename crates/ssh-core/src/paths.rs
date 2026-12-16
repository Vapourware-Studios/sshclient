//! Path safety for SFTP. Names come from the server, so they are untrusted:
//! a hostile server could answer a directory listing with `../../.bashrc`.

use std::path::{Component, Path, PathBuf};

use crate::error::{Result, SshError};

fn unsafe_name() -> SshError {
    SshError::invalid("Unsafe filename returned by SFTP server")
}

/// A single path segment from the server: no separators, no `.`/`..`.
pub fn assert_safe_sftp_name(name: &str) -> Result<&str> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\\') {
        return Err(unsafe_name());
    }
    Ok(name)
}

/// A `/`-separated relative path whose every segment is a safe name.
pub fn assert_safe_relative_path(rel_path: &str) -> Result<&str> {
    if rel_path.is_empty() {
        return Err(SshError::invalid("Unsafe relative SFTP path"));
    }
    for segment in rel_path.split('/') {
        assert_safe_sftp_name(segment)?;
    }
    Ok(rel_path)
}

/// `base` + `rel_path` on the remote side, refusing traversal.
pub fn join_remote_path(base: &str, rel_path: &str) -> Result<String> {
    assert_safe_relative_path(rel_path)?;
    let base = if base == "/" { "" } else { base };
    Ok(format!("{base}/{rel_path}"))
}

/// Where a remote file lands locally, guaranteed to be strictly inside `root`.
pub fn resolve_local_child(root: &Path, rel_path: &str) -> Result<PathBuf> {
    assert_safe_relative_path(rel_path)?;
    let destination = rel_path
        .split('/')
        .fold(root.to_path_buf(), |acc, seg| acc.join(seg));
    // Segment checks above already rule out traversal on Unix; on Windows a
    // segment like `C:` would still replace the root, so check the result too.
    let relative = destination
        .strip_prefix(root)
        .map_err(|_| SshError::invalid("Local SFTP destination escapes the selected directory"))?;
    let all_normal = relative
        .components()
        .all(|c| matches!(c, Component::Normal(_)));
    if relative.as_os_str().is_empty() || !all_normal {
        return Err(SshError::invalid(
            "Local SFTP destination escapes the selected directory",
        ));
    }
    Ok(destination)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsafe_server_supplied_names() {
        for name in ["", ".", "..", "../escape", "nested/file", "nested\\file"] {
            assert!(assert_safe_sftp_name(name).is_err(), "{name}");
        }
        assert_eq!(assert_safe_sftp_name("report.txt").unwrap(), "report.txt");
    }

    #[test]
    fn joins_only_traversal_free_remote_relative_paths() {
        assert_eq!(
            join_remote_path("/destination", "nested/file.txt").unwrap(),
            "/destination/nested/file.txt"
        );
        assert_eq!(join_remote_path("/", "file.txt").unwrap(), "/file.txt");
        assert!(join_remote_path("/destination", "nested/../../escape").is_err());
        assert!(join_remote_path("/destination", "/absolute").is_err());
    }

    #[test]
    fn resolves_local_downloads_beneath_the_selected_directory() {
        let root = PathBuf::from("selected-download-directory");
        assert_eq!(
            resolve_local_child(&root, "nested/file.txt").unwrap(),
            root.join("nested").join("file.txt")
        );
        assert!(resolve_local_child(&root, "../escape").is_err());
        assert!(resolve_local_child(&root, "nested\\..\\escape").is_err());
    }
}
