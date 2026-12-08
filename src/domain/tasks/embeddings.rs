use crate::domain::models::{
    embedding::{EmbeddingMemory, EmbeddingReport, EmbeddingSource, EmbeddingStore},
    error::Error,
};
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
pub fn canonical_text(memory: &EmbeddingMemory) -> String {
    [&memory.title, &memory.summary, &memory.content]
        .iter()
        .filter_map(|s| s.as_deref())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_owned()
}
pub fn content_hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

pub fn versioned_content_hash(text: &str, model: &str, model_version: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(model.as_bytes());
    digest.update([0]);
    digest.update(model_version.as_bytes());
    digest.update([0]);
    digest.update(text.as_bytes());
    format!("{:x}", digest.finalize())
}
pub async fn run(
    store: &dyn EmbeddingStore,
    provider: &dyn EmbeddingSource,
    workspaces: &[String],
    batch_limit: i64,
    clock: DateTime<Utc>,
) -> Result<EmbeddingReport, Error> {
    let mut report = EmbeddingReport::default();
    if provider.name() == "none" {
        return Ok(report);
    }
    if workspaces.is_empty() || workspaces.iter().any(|scope| scope.trim().is_empty()) {
        return Err(Error::invalid(
            "Embedding indexing requires a non-empty HIPPOCAMPUS_EMBEDDING_INDEX_WORKSPACES allowlist",
        ));
    }
    let model_version = provider.model_version();
    if model_version.is_empty() {
        return Err(Error::invalid(
            "The embedding model version must not be empty",
        ));
    }
    if batch_limit < 1 {
        return Err(Error::invalid("The embedding batch limit must be positive"));
    }
    let mut after = String::new();
    loop {
        let memories = store
            .batch(
                provider.name(),
                model_version,
                workspaces,
                &after,
                batch_limit,
            )
            .await?;
        if memories.is_empty() {
            break;
        }
        for memory in memories {
            after = memory.id.clone();
            report.processed += 1;
            let text = canonical_text(&memory);
            if text.is_empty() {
                store
                    .delete(&memory.id, provider.name(), model_version)
                    .await?;
                continue;
            }
            let hash = versioned_content_hash(
                &provider.document_input(&memory),
                provider.name(),
                model_version,
            );
            if memory.current_hash.as_ref() == Some(&hash) {
                continue;
            }
            if let Some(vector) = provider
                .embed_document(&memory)
                .await
                .filter(|v| !v.is_empty() && v.iter().all(|n| n.is_finite()))
            {
                store
                    .save(
                        &memory.id,
                        provider.name(),
                        model_version,
                        &vector,
                        &hash,
                        clock,
                    )
                    .await?;
                report.embedded += 1;
            } else {
                report.failed += 1;
                tracing::warn!("Embedding generation failed");
            }
        }
    }
    Ok(report)
}

#[cfg(test)]
mod versioned_hash_tests {
    use super::*;

    #[test]
    fn embedding_freshness_changes_with_model_and_profile_version() {
        let original = versioned_content_hash("body", "model", "profile-v1");
        assert_eq!(original.len(), 64);
        assert_ne!(
            original,
            versioned_content_hash("body", "other", "profile-v1")
        );
        assert_ne!(
            original,
            versioned_content_hash("body", "model", "profile-v2")
        );
        assert_ne!(
            original,
            versioned_content_hash("changed", "model", "profile-v1")
        );
        assert_ne!(
            versioned_content_hash("title: A | text: B", "model", "profile-v1"),
            versioned_content_hash("title: A B | text: ", "model", "profile-v1")
        );
    }

    #[test]
    fn whitespace_only_memory_is_empty_before_profile_prefixing() {
        let memory = EmbeddingMemory {
            id: "fixture".into(),
            title: Some("  \n".into()),
            summary: Some("\t".into()),
            content: None,
            current_hash: None,
        };
        assert!(canonical_text(&memory).is_empty());
    }
}
