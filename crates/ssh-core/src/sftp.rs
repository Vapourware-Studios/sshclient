//! SFTP operations on an open SFTP session. Port of the `sftp*` helpers in
//! `src/main/ssh.js`. Every name the server returns goes through
//! [`assert_safe_sftp_name`] before it is used to build a path.

use std::cmp::Ordering;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use russh_sftp::client::SftpSession;
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::error::Result;
use crate::paths::{assert_safe_sftp_name, join_remote_path, resolve_local_child};

const CHUNK: usize = 256 * 1024;

pub type Progress<'a> = &'a (dyn Fn(u64, u64) + Send + Sync);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    Dir,
    Link,
    File,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SftpEntry {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: EntryKind,
    pub size: u64,
    /// Milliseconds since the Unix epoch.
    pub mtime: u64,
}

fn is_dot(name: &str) -> bool {
    name == "." || name == ".."
}

/// Folders first, then by name, case-insensitively.
fn compare_entries(a: &SftpEntry, b: &SftpEntry) -> Ordering {
    let dir = |e: &SftpEntry| e.kind != EntryKind::Dir;
    dir(a)
        .cmp(&dir(b))
        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        .then_with(|| a.name.cmp(&b.name))
}

pub(crate) async fn list(sftp: &SftpSession, dir: &str) -> Result<Vec<SftpEntry>> {
    let mut entries = Vec::new();
    for entry in sftp.read_dir(dir).await? {
        let name = entry.file_name();
        if is_dot(&name) {
            continue;
        }
        assert_safe_sftp_name(&name)?;
        let file_type = entry.file_type();
        let meta = entry.metadata();
        let kind = if file_type.is_dir() {
            EntryKind::Dir
        } else if file_type.is_symlink() {
            EntryKind::Link
        } else {
            EntryKind::File
        };
        entries.push(SftpEntry {
            name,
            kind,
            size: meta.size.unwrap_or(0),
            mtime: u64::from(meta.mtime.unwrap_or(0)) * 1000,
        });
    }
    entries.sort_by(compare_entries);
    Ok(entries)
}

/// Copies `from` into `to`, reporting `(base + copied, total)` as it goes.
async fn copy_with_progress<R, W>(
    from: &mut R,
    to: &mut W,
    base: u64,
    total: u64,
    progress: Progress<'_>,
) -> Result<u64>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buf = vec![0u8; CHUNK];
    let mut copied = 0u64;
    loop {
        let n = from.read(&mut buf).await?;
        if n == 0 {
            return Ok(copied);
        }
        to.write_all(&buf[..n]).await?;
        copied += n as u64;
        progress(base + copied, total);
    }
}

async fn download_file(
    sftp: &SftpSession,
    remote: &str,
    local: &Path,
    base: u64,
    total: u64,
    progress: Progress<'_>,
) -> Result<u64> {
    let mut src = sftp.open(remote).await?;
    let mut dst = tokio::fs::File::create(local).await?;
    let copied = copy_with_progress(&mut src, &mut dst, base, total, progress).await?;
    dst.flush().await?;
    let _ = src.shutdown().await;
    Ok(copied)
}

async fn upload_file(
    sftp: &SftpSession,
    local: &Path,
    remote: &str,
    base: u64,
    total: u64,
    progress: Progress<'_>,
) -> Result<u64> {
    let mut src = tokio::fs::File::open(local).await?;
    let mut dst = sftp.create(remote).await?;
    let copied = copy_with_progress(&mut src, &mut dst, base, total, progress).await?;
    // Write errors only surface on close, so close explicitly.
    dst.shutdown().await?;
    Ok(copied)
}

async fn transfer_file(
    src: &SftpSession,
    src_path: &str,
    dst: &SftpSession,
    dst_path: &str,
    base: u64,
    total: u64,
    progress: Progress<'_>,
) -> Result<u64> {
    let mut from = src.open(src_path).await?;
    let mut to = dst.create(dst_path).await?;
    let copied = copy_with_progress(&mut from, &mut to, base, total, progress).await?;
    to.shutdown().await?;
    let _ = from.shutdown().await;
    Ok(copied)
}

pub(crate) async fn download(
    sftp: &SftpSession,
    remote: &str,
    local: &Path,
    progress: Progress<'_>,
) -> Result<()> {
    let total = sftp.metadata(remote).await?.size.unwrap_or(0);
    download_file(sftp, remote, local, 0, total, progress)
        .await
        .map(drop)
}

pub(crate) async fn upload(
    sftp: &SftpSession,
    local: &Path,
    remote: &str,
    progress: Progress<'_>,
) -> Result<()> {
    let total = tokio::fs::metadata(local).await?.len();
    upload_file(sftp, local, remote, 0, total, progress)
        .await
        .map(drop)
}

pub(crate) async fn transfer(
    src: &SftpSession,
    src_path: &str,
    dst: &SftpSession,
    dst_path: &str,
    progress: Progress<'_>,
) -> Result<()> {
    let total = src.metadata(src_path).await?.size.unwrap_or(0);
    transfer_file(src, src_path, dst, dst_path, 0, total, progress)
        .await
        .map(drop)
}

pub(crate) async fn is_dir(sftp: &SftpSession, path: &str) -> Result<bool> {
    Ok(sftp.metadata(path).await?.is_dir())
}

struct Tree<P> {
    dirs: Vec<String>,
    /// (relative path, absolute path, size)
    files: Vec<(String, P, u64)>,
}

impl<P> Tree<P> {
    fn total(&self) -> u64 {
        self.files.iter().map(|(_, _, size)| size).sum()
    }
}

fn child_rel(rel: &str, name: &str) -> String {
    if rel.is_empty() {
        name.to_string()
    } else {
        format!("{rel}/{name}")
    }
}

/// Local files and folders under `root`. Symlinks are skipped, as before.
async fn walk_local(root: &Path) -> Result<Tree<PathBuf>> {
    let mut tree = Tree {
        dirs: Vec::new(),
        files: Vec::new(),
    };
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, rel)) = stack.pop() {
        let mut reader = tokio::fs::read_dir(&dir).await?;
        while let Some(entry) = reader.next_entry().await? {
            let name = entry.file_name().to_string_lossy().into_owned();
            let file_type = entry.file_type().await?;
            let rel_path = child_rel(&rel, &name);
            if file_type.is_dir() {
                tree.dirs.push(rel_path.clone());
                stack.push((entry.path(), rel_path));
            } else if file_type.is_file() {
                let size = entry.metadata().await?.len();
                tree.files.push((rel_path, entry.path(), size));
            }
        }
    }
    tree.dirs.sort();
    Ok(tree)
}

/// Remote files and folders under `root`. Symlinks are skipped, so a link
/// cannot pull in files from outside the folder the user picked.
async fn walk_remote(sftp: &SftpSession, root: &str) -> Result<Tree<String>> {
    let mut tree = Tree {
        dirs: Vec::new(),
        files: Vec::new(),
    };
    let mut stack = vec![(root.to_string(), String::new())];
    while let Some((dir, rel)) = stack.pop() {
        for entry in sftp.read_dir(&dir).await? {
            let name = entry.file_name();
            if is_dot(&name) {
                continue;
            }
            assert_safe_sftp_name(&name)?;
            let rel_path = child_rel(&rel, &name);
            let abs = join_remote_path(&dir, &name)?;
            let file_type = entry.file_type();
            if file_type.is_dir() {
                tree.dirs.push(rel_path.clone());
                stack.push((abs, rel_path));
            } else if !file_type.is_symlink() {
                tree.files
                    .push((rel_path, abs, entry.metadata().size.unwrap_or(0)));
            }
        }
    }
    tree.dirs.sort();
    Ok(tree)
}

/// mkdir that tolerates "already exists", as the Electron build did.
async fn mkdir_quiet(sftp: &SftpSession, path: &str) {
    let _ = sftp.create_dir(path).await;
}

pub(crate) async fn upload_dir(
    sftp: &SftpSession,
    local_dir: &Path,
    remote_dir: &str,
    progress: Progress<'_>,
) -> Result<()> {
    let tree = walk_local(local_dir).await?;
    let total = tree.total();
    mkdir_quiet(sftp, remote_dir).await;
    for rel in &tree.dirs {
        mkdir_quiet(sftp, &join_remote_path(remote_dir, rel)?).await;
    }
    let mut done = 0;
    for (rel, abs, size) in &tree.files {
        upload_file(
            sftp,
            abs,
            &join_remote_path(remote_dir, rel)?,
            done,
            total,
            progress,
        )
        .await?;
        done += size;
        progress(done, total);
    }
    Ok(())
}

pub(crate) async fn download_dir(
    sftp: &SftpSession,
    remote_dir: &str,
    local_dir: &Path,
    progress: Progress<'_>,
) -> Result<()> {
    let tree = walk_remote(sftp, remote_dir).await?;
    let total = tree.total();
    tokio::fs::create_dir_all(local_dir).await?;
    for rel in &tree.dirs {
        tokio::fs::create_dir_all(resolve_local_child(local_dir, rel)?).await?;
    }
    let mut done = 0;
    for (rel, abs, size) in &tree.files {
        download_file(
            sftp,
            abs,
            &resolve_local_child(local_dir, rel)?,
            done,
            total,
            progress,
        )
        .await?;
        done += size;
        progress(done, total);
    }
    Ok(())
}

pub(crate) async fn transfer_dir(
    src: &SftpSession,
    src_dir: &str,
    dst: &SftpSession,
    dst_dir: &str,
    progress: Progress<'_>,
) -> Result<()> {
    let tree = walk_remote(src, src_dir).await?;
    let total = tree.total();
    mkdir_quiet(dst, dst_dir).await;
    for rel in &tree.dirs {
        mkdir_quiet(dst, &join_remote_path(dst_dir, rel)?).await;
    }
    let mut done = 0;
    for (rel, abs, size) in &tree.files {
        transfer_file(
            src,
            abs,
            dst,
            &join_remote_path(dst_dir, rel)?,
            done,
            total,
            progress,
        )
        .await?;
        done += size;
        progress(done, total);
    }
    Ok(())
}

fn remove_recursive<'a>(
    sftp: &'a SftpSession,
    path: String,
) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
    Box::pin(async move {
        // lstat, so a symlink to a folder is unlinked, never followed.
        if !sftp.symlink_metadata(&path).await?.is_dir() {
            return Ok(sftp.remove_file(&path).await?);
        }
        for entry in sftp.read_dir(&path).await? {
            let name = entry.file_name();
            if is_dot(&name) {
                continue;
            }
            assert_safe_sftp_name(&name)?;
            remove_recursive(sftp, join_remote_path(&path, &name)?).await?;
        }
        Ok(sftp.remove_dir(&path).await?)
    })
}

pub(crate) async fn delete(sftp: &SftpSession, path: &str, is_dir: bool) -> Result<()> {
    if is_dir {
        remove_recursive(sftp, path.to_string()).await
    } else {
        Ok(sftp.remove_file(path).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, kind: EntryKind) -> SftpEntry {
        SftpEntry {
            name: name.into(),
            kind,
            size: 0,
            mtime: 0,
        }
    }

    #[test]
    fn folders_first_then_case_insensitive_names() {
        let mut list = [
            entry("b.txt", EntryKind::File),
            entry("Zeta", EntryKind::Dir),
            entry("A.txt", EntryKind::File),
            entry("alpha", EntryKind::Dir),
            entry("link", EntryKind::Link),
        ];
        list.sort_by(compare_entries);
        let names: Vec<_> = list.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["alpha", "Zeta", "A.txt", "b.txt", "link"]);
    }

    #[test]
    fn child_paths_join_without_a_leading_slash() {
        assert_eq!(child_rel("", "a"), "a");
        assert_eq!(child_rel("a", "b"), "a/b");
    }
}
