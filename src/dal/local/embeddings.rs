use crate::{
    dal::local::store::{Store, id},
    domain::models::{
        embedding::{EMBEDDING_VECTOR_DIMENSIONS, EmbeddingMemory, EmbeddingStore, Pending},
        error::Error,
    },
};
use chrono::{DateTime, Utc};
use sqlx::Row;
impl EmbeddingStore for Store {
    fn batch<'a>(
        &'a self,
        model: &'a str,
        model_version: &'a str,
        workspaces: &'a [String],
        after: &'a str,
        limit: i64,
    ) -> Pending<'a, Result<Vec<EmbeddingMemory>, Error>> {
        Box::pin(async move {
            let rows=sqlx::query("SELECT m.id,m.title,m.summary,m.content,e.source_text_hash FROM memory m LEFT JOIN LATERAL (SELECT source_text_hash FROM memory_embedding WHERE memory_id=m.id AND model=$1 AND model_version=$2 AND dimensions=768 ORDER BY created_at DESC LIMIT 1) e ON true WHERE m.workspace_id=ANY($3::text[]) AND m.id>$4 AND m.status != 'deleted' ORDER BY m.id LIMIT $5").bind(model).bind(model_version).bind(workspaces).bind(after).bind(limit).fetch_all(&self.pool).await?;
            rows.into_iter()
                .map(|r| {
                    Ok(EmbeddingMemory {
                        id: r.try_get("id")?,
                        title: r.try_get("title")?,
                        summary: r.try_get("summary")?,
                        content: r.try_get("content")?,
                        current_hash: r.try_get("source_text_hash")?,
                    })
                })
                .collect()
        })
    }
    fn delete<'a>(
        &'a self,
        memory: &'a str,
        model: &'a str,
        model_version: &'a str,
    ) -> Pending<'a, Result<(), Error>> {
        Box::pin(async move {
            sqlx::query(
                "DELETE FROM memory_embedding WHERE memory_id=$1 AND model=$2 AND model_version=$3 AND dimensions=768",
            )
            .bind(memory)
            .bind(model)
            .bind(model_version)
            .execute(&self.pool)
            .await?;
            Ok(())
        })
    }
    fn save<'a>(
        &'a self,
        memory: &'a str,
        model: &'a str,
        model_version: &'a str,
        vector: &'a [f64],
        hash: &'a str,
        clock: DateTime<Utc>,
    ) -> Pending<'a, Result<(), Error>> {
        Box::pin(async move {
            if vector.len() != EMBEDDING_VECTOR_DIMENSIONS
                || vector.iter().any(|value| !value.is_finite())
                || model_version.is_empty()
            {
                return Err(Error::invalid(
                    "Embedding vector does not match the pinned model space",
                ));
            }
            let mut tx = self.pool.begin().await?;
            let existing:Option<String>=sqlx::query_scalar("SELECT id FROM memory_embedding WHERE memory_id=$1 AND model=$2 AND model_version=$3 AND dimensions=768 LIMIT 1 FOR UPDATE").bind(memory).bind(model).bind(model_version).fetch_optional(&mut *tx).await?;
            let vector_text = serde_json::to_string(vector).expect("finite vector");
            if let Some(id) = existing {
                let updated = sqlx::query("UPDATE memory_embedding SET dimensions=768,embedding=$1::vector,source_text_hash=$2 WHERE id=$3 AND memory_id=$4 AND model=$5 AND model_version=$6 AND dimensions=768").bind(vector_text).bind(hash).bind(id).bind(memory).bind(model).bind(model_version).execute(&mut *tx).await?;
                if updated.rows_affected() != 1 {
                    return Err(Error::invalid("Versioned embedding changed during update"));
                }
            } else {
                let incompatible: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memory_embedding WHERE memory_id=$1 AND model=$2 AND model_version=$3 AND dimensions IS DISTINCT FROM 768)")
                    .bind(memory)
                    .bind(model)
                    .bind(model_version)
                    .fetch_one(&mut *tx)
                    .await?;
                if incompatible {
                    return Err(Error::invalid(
                        "Stored embedding has an incompatible dimension",
                    ));
                }
                sqlx::query("INSERT INTO memory_embedding (id,memory_id,model,model_version,dimensions,embedding,source_text_hash,created_at) VALUES ($1,$2,$3,$4,768,$5::vector,$6,$7)").bind(id()).bind(memory).bind(model).bind(model_version).bind(vector_text).bind(hash).bind(clock).execute(&mut *tx).await?;
            }
            tx.commit().await?;
            Ok(())
        })
    }
}
