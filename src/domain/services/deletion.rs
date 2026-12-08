use crate::{
    dal::{local::store::Store, remote::documents::Documents},
    domain::models::{deletion::DeleteRequest, error::Error, files::FileStore},
};
use serde::{Deserialize, Serialize};
use std::time::Duration;

const INLINE_FSM_DELETE_TIMEOUT: Duration = Duration::from_millis(1500);

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct FileCleanupReport {
    pub attempted: usize,
    pub deleted: usize,
    pub failed: usize,
}

pub async fn delete(
    store: &Store,
    files: &dyn FileStore,
    documents: &Documents,
    request: DeleteRequest,
) -> Result<Vec<String>, Error> {
    let deletion = store.begin_memory_delete(&request).await?;
    for id in &deletion.documents {
        if !documents.delete(id).await {
            return Err(Error::new(
                axum::http::StatusCode::BAD_GATEWAY,
                "document_store_error",
                "The memory document could not be deleted",
            ));
        }
    }
    let ids = deletion.commit().await?;
    if let Err(err) = cleanup_pending_files(store, files, 32).await {
        tracing::warn!(error = %err.message, "Deferred file cleanup pass failed after memory delete");
    }
    Ok(ids)
}

/// Drains due entries from `external_file_cleanup`, requeuing failures with backoff.
pub async fn cleanup_pending_files(
    store: &Store,
    files: &dyn FileStore,
    limit: i64,
) -> Result<FileCleanupReport, Error> {
    drain_file_cleanups(store, files, true, limit).await
}

/// Drains entries from `external_file_cleanup` immediately, ignoring retry backoff.
pub async fn flush_pending_file_cleanups(
    store: &Store,
    files: &dyn FileStore,
    limit: i64,
) -> Result<FileCleanupReport, Error> {
    drain_file_cleanups(store, files, false, limit).await
}

async fn drain_file_cleanups(
    store: &Store,
    files: &dyn FileStore,
    due_only: bool,
    limit: i64,
) -> Result<FileCleanupReport, Error> {
    let items = store.pending_file_cleanups(due_only, limit).await?;
    let mut report = FileCleanupReport::default();
    for item in items {
        report.attempted += 1;
        if item.source_system != "fsm" {
            store.complete_file_cleanup(&item.id).await?;
            report.deleted += 1;
            continue;
        }
        match tokio::time::timeout(INLINE_FSM_DELETE_TIMEOUT, files.delete(&item.external_id)).await
        {
            Ok(Ok(())) => {
                store.complete_file_cleanup(&item.id).await?;
                report.deleted += 1;
            }
            Ok(Err(err)) => {
                tracing::warn!(
                    cleanup_id = %item.id,
                    external_id = %item.external_id,
                    error = %err.message,
                    "External FSM delete failed; queued for retry"
                );
                store
                    .retry_file_cleanup(&item.id, item.attempts, &err.message)
                    .await?;
                report.failed += 1;
            }
            Err(_) => {
                tracing::warn!(
                    cleanup_id = %item.id,
                    external_id = %item.external_id,
                    "External FSM delete timed out; queued for retry"
                );
                store
                    .retry_file_cleanup(&item.id, item.attempts, "External file delete timed out")
                    .await?;
                report.failed += 1;
            }
        }
    }
    Ok(report)
}
