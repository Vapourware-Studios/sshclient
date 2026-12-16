//! The SFTP entry points on [`SshManager`], one per `sftp*` export of
//! `src/main/ssh.js`. Each finds the session, opens its SFTP channel on first
//! use, and delegates to [`crate::sftp`].

use std::path::Path;
use std::sync::Arc;

use russh_sftp::client::SftpSession;

use crate::error::Result;
use crate::lifecycle::{not_found, open_sftp};
use crate::session::SshManager;
use crate::sftp::{self, SftpEntry};

impl SshManager {
    async fn sftp_for(&self, session_id: &str) -> Result<Arc<SftpSession>> {
        let session = self.inner.session(session_id).ok_or_else(not_found)?;
        let mut slot = session.sftp.lock().await;
        if let Some(existing) = slot.as_ref() {
            return Ok(existing.clone());
        }
        let opened = Arc::new(open_sftp(&session.handle).await?);
        *slot = Some(opened.clone());
        Ok(opened)
    }

    pub async fn sftp_home(&self, session_id: &str) -> Result<String> {
        Ok(self.sftp_for(session_id).await?.canonicalize(".").await?)
    }

    pub async fn sftp_list(&self, session_id: &str, dir: &str) -> Result<Vec<SftpEntry>> {
        sftp::list(&*self.sftp_for(session_id).await?, dir).await
    }

    pub async fn sftp_is_dir(&self, session_id: &str, path: &str) -> Result<bool> {
        sftp::is_dir(&*self.sftp_for(session_id).await?, path).await
    }

    pub async fn sftp_download(
        &self,
        session_id: &str,
        remote: &str,
        local: &Path,
        progress: impl Fn(u64, u64) + Send + Sync,
    ) -> Result<()> {
        sftp::download(&*self.sftp_for(session_id).await?, remote, local, &progress).await
    }

    pub async fn sftp_upload(
        &self,
        session_id: &str,
        local: &Path,
        remote: &str,
        progress: impl Fn(u64, u64) + Send + Sync,
    ) -> Result<()> {
        sftp::upload(&*self.sftp_for(session_id).await?, local, remote, &progress).await
    }

    pub async fn sftp_transfer_remote(
        &self,
        source_session: &str,
        source_path: &str,
        dest_session: &str,
        dest_path: &str,
        progress: impl Fn(u64, u64) + Send + Sync,
    ) -> Result<()> {
        let src = self.sftp_for(source_session).await?;
        let dst = self.sftp_for(dest_session).await?;
        sftp::transfer(&src, source_path, &dst, dest_path, &progress).await
    }

    pub async fn sftp_upload_dir(
        &self,
        session_id: &str,
        local_dir: &Path,
        remote_dir: &str,
        progress: impl Fn(u64, u64) + Send + Sync,
    ) -> Result<()> {
        sftp::upload_dir(
            &*self.sftp_for(session_id).await?,
            local_dir,
            remote_dir,
            &progress,
        )
        .await
    }

    pub async fn sftp_download_dir(
        &self,
        session_id: &str,
        remote_dir: &str,
        local_dir: &Path,
        progress: impl Fn(u64, u64) + Send + Sync,
    ) -> Result<()> {
        sftp::download_dir(
            &*self.sftp_for(session_id).await?,
            remote_dir,
            local_dir,
            &progress,
        )
        .await
    }

    pub async fn sftp_transfer_remote_dir(
        &self,
        source_session: &str,
        source_dir: &str,
        dest_session: &str,
        dest_dir: &str,
        progress: impl Fn(u64, u64) + Send + Sync,
    ) -> Result<()> {
        let src = self.sftp_for(source_session).await?;
        let dst = self.sftp_for(dest_session).await?;
        sftp::transfer_dir(&src, source_dir, &dst, dest_dir, &progress).await
    }

    pub async fn sftp_delete(&self, session_id: &str, path: &str, is_dir: bool) -> Result<()> {
        sftp::delete(&*self.sftp_for(session_id).await?, path, is_dir).await
    }

    pub async fn sftp_rename(
        &self,
        session_id: &str,
        old_path: &str,
        new_path: &str,
    ) -> Result<()> {
        Ok(self
            .sftp_for(session_id)
            .await?
            .rename(old_path, new_path)
            .await?)
    }

    pub async fn sftp_mkdir(&self, session_id: &str, path: &str) -> Result<()> {
        Ok(self.sftp_for(session_id).await?.create_dir(path).await?)
    }
}
