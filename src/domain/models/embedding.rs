use crate::domain::models::error::Error;
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::{future::Future, pin::Pin};
pub type Pending<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub const EMBEDDING_VECTOR_DIMENSIONS: usize = 768;
#[derive(Debug, Clone)]
pub struct EmbeddingMemory {
    pub id: String,
    pub title: Option<String>,
    pub summary: Option<String>,
    pub content: Option<String>,
    pub current_hash: Option<String>,
}
#[derive(Debug, Default, Serialize)]
pub struct EmbeddingReport {
    pub processed: usize,
    pub embedded: usize,
    pub skipped_no_provider: usize,
    pub failed: usize,
}
pub trait EmbeddingSource: Send + Sync {
    fn name(&self) -> &str;
    /// Stable identity for one embedding space. Legacy vectors have NULL versions and are
    /// deliberately never selected by the versioned search/index paths.
    fn model_version(&self) -> &str {
        ""
    }
    fn embed<'a>(&'a self, text: &'a str) -> Pending<'a, Option<Vec<f64>>>;
    fn embed_query<'a>(&'a self, text: &'a str) -> Pending<'a, Option<Vec<f64>>> {
        self.embed(text)
    }
    fn document_input(&self, memory: &EmbeddingMemory) -> String {
        [&memory.title, &memory.summary, &memory.content]
            .into_iter()
            .filter_map(|part| part.as_deref())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }
    fn embed_document<'a>(&'a self, memory: &'a EmbeddingMemory) -> Pending<'a, Option<Vec<f64>>> {
        let text = self.document_input(memory);
        Box::pin(async move { self.embed(&text).await })
    }
}
pub trait EmbeddingStore: Send + Sync {
    fn batch<'a>(
        &'a self,
        model: &'a str,
        model_version: &'a str,
        workspaces: &'a [String],
        after: &'a str,
        limit: i64,
    ) -> Pending<'a, Result<Vec<EmbeddingMemory>, Error>>;
    fn delete<'a>(
        &'a self,
        id: &'a str,
        model: &'a str,
        model_version: &'a str,
    ) -> Pending<'a, Result<(), Error>>;
    fn save<'a>(
        &'a self,
        id: &'a str,
        model: &'a str,
        model_version: &'a str,
        vector: &'a [f64],
        hash: &'a str,
        clock: DateTime<Utc>,
    ) -> Pending<'a, Result<(), Error>>;
}
