use crate::{
    core::config::{EMBEDDING_GEMMA2_PROFILE, EmbeddingBackend, EmbeddingConfig},
    domain::models::embedding::{
        EMBEDDING_VECTOR_DIMENSIONS, EmbeddingMemory, EmbeddingSource, Pending,
    },
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::sync::Arc;

const GEMMA2_MODEL: &str = "embeddinggemma-2:270m-q8_0-text";
const GEMMA2_DIGEST: &str = "c21dd30c1e38444d3b4faa091407b6fa97221447b4965d74931d43d7f09bbbfd";
const GEMMA2_QUERY_PREFIX: &str = "task: search result | query: ";
const GEMMA2_DOCUMENT_PREFIX: &str = "title: ";
const GEMMA2_DOCUMENT_MIDDLE: &str = " | text: ";

#[derive(Default)]
pub struct DisabledEmbedding;
impl EmbeddingSource for DisabledEmbedding {
    fn name(&self) -> &str {
        "none"
    }
    fn embed<'a>(&'a self, _: &'a str) -> Pending<'a, Option<Vec<f64>>> {
        Box::pin(async { None })
    }
}
pub struct OllamaEmbedding {
    client: reqwest::Client,
    url: String,
    model: String,
    model_version: String,
}
impl EmbeddingSource for OllamaEmbedding {
    fn name(&self) -> &str {
        &self.model
    }
    fn model_version(&self) -> &str {
        &self.model_version
    }
    fn embed<'a>(&'a self, text: &'a str) -> Pending<'a, Option<Vec<f64>>> {
        Box::pin(async move {
            if !self.pinned_model_available().await {
                return None;
            }
            let response = self
                .client
                .post(format!("{}/api/embeddings", self.url.trim_end_matches('/')))
                .json(&json!({"model":self.model,"prompt":text}))
                .send()
                .await
                .ok()?
                .error_for_status()
                .ok()?;
            let value: serde_json::Value = response.json().await.ok()?;
            let vector: Vec<f64> = serde_json::from_value(value["embedding"].clone()).ok()?;
            let vector = normalize_vector(vector)?;
            // Ollama accepts a mutable model tag rather than a digest in the inference request.
            // Check on both sides and require operators to keep this tag immutable while enabled.
            if !self.pinned_model_available().await {
                return None;
            }
            Some(vector)
        })
    }

    fn embed_query<'a>(&'a self, text: &'a str) -> Pending<'a, Option<Vec<f64>>> {
        let prompt = gemma2_query_prompt(text);
        Box::pin(async move { self.embed(&prompt).await })
    }

    fn document_input(&self, memory: &EmbeddingMemory) -> String {
        gemma2_document_prompt(
            memory.title.as_deref(),
            memory.summary.as_deref(),
            memory.content.as_deref(),
        )
    }
}

impl OllamaEmbedding {
    async fn pinned_model_available(&self) -> bool {
        let Ok(response) = self
            .client
            .get(format!("{}/api/tags", self.url.trim_end_matches('/')))
            .send()
            .await
        else {
            return false;
        };
        let Ok(response) = response.error_for_status() else {
            return false;
        };
        let Ok(value) = response.json::<serde_json::Value>().await else {
            return false;
        };
        model_list_has_pinned_digest(&value, &self.model)
    }
}

fn model_list_has_pinned_digest(models: &serde_json::Value, expected_name: &str) -> bool {
    models["models"].as_array().is_some_and(|entries| {
        entries.iter().any(|entry| {
            let name_matches = entry["name"].as_str() == Some(expected_name)
                || entry["model"].as_str() == Some(expected_name);
            name_matches && entry["digest"].as_str() == Some(GEMMA2_DIGEST)
        })
    })
}

fn gemma2_query_prompt(query: &str) -> String {
    format!("{GEMMA2_QUERY_PREFIX}{query}")
}

fn gemma2_document_prompt(
    title: Option<&str>,
    summary: Option<&str>,
    content: Option<&str>,
) -> String {
    let title = title.filter(|value| !value.is_empty()).unwrap_or("none");
    let body = [summary, content]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    format!("{GEMMA2_DOCUMENT_PREFIX}{title}{GEMMA2_DOCUMENT_MIDDLE}{body}")
}

fn normalize_vector(mut vector: Vec<f64>) -> Option<Vec<f64>> {
    if vector.len() != EMBEDDING_VECTOR_DIMENSIONS || vector.iter().any(|value| !value.is_finite())
    {
        return None;
    }
    let scale = vector.iter().map(|value| value.abs()).fold(0.0, f64::max);
    if !scale.is_finite() || scale == 0.0 {
        return None;
    }
    let scaled_norm = vector
        .iter()
        .map(|value| (*value / scale) * (*value / scale))
        .sum::<f64>()
        .sqrt();
    if !scaled_norm.is_finite() || scaled_norm <= f64::EPSILON {
        return None;
    }
    vector
        .iter_mut()
        .for_each(|value| *value = (*value / scale) / scaled_norm);
    Some(vector)
}

fn gemma2_model_version() -> String {
    let descriptor = format!(
        "{EMBEDDING_GEMMA2_PROFILE}\n{GEMMA2_MODEL}\n{GEMMA2_DIGEST}\n{GEMMA2_QUERY_PREFIX}{{query}}\n{GEMMA2_DOCUMENT_PREFIX}{{title}}{GEMMA2_DOCUMENT_MIDDLE}{{summary_content}}\nl2-normalized-v1\n{EMBEDDING_VECTOR_DIMENSIONS}"
    );
    profile_identity(&descriptor)
}

fn descriptor_sha256(descriptor: &str) -> String {
    format!("{:x}", Sha256::digest(descriptor.as_bytes()))
}

fn profile_identity(descriptor: &str) -> String {
    descriptor_sha256(descriptor)[..32].to_owned()
}

pub fn configured(config: &EmbeddingConfig) -> Arc<dyn EmbeddingSource> {
    if config.backend == EmbeddingBackend::Ollama
        && config.model.as_deref() == Some(GEMMA2_MODEL)
        && config.profile.as_deref() == Some(EMBEDDING_GEMMA2_PROFILE)
    {
        return Arc::new(OllamaEmbedding {
            client: reqwest::Client::builder()
                .timeout(config.timeout)
                .build()
                .expect("embedding HTTP client"),
            url: config.base_url.clone(),
            model: GEMMA2_MODEL.to_owned(),
            model_version: gemma2_model_version(),
        });
    }
    Arc::new(DisabledEmbedding)
}

#[cfg(test)]
mod profile_tests {
    use super::*;

    #[test]
    fn gemma2_prompts_preserve_title_and_task_prefixes() {
        let memory = EmbeddingMemory {
            id: "fixture".into(),
            title: Some("A title".into()),
            summary: Some("A summary".into()),
            content: Some("Body text".into()),
            current_hash: None,
        };
        assert_eq!(
            gemma2_query_prompt("needle"),
            "task: search result | query: needle"
        );
        assert_eq!(
            gemma2_document_prompt(
                memory.title.as_deref(),
                memory.summary.as_deref(),
                memory.content.as_deref()
            ),
            "title: A title | text: A summary Body text"
        );
    }

    #[test]
    fn normalization_rejects_invalid_vectors_and_returns_unit_length() {
        assert!(normalize_vector(vec![1.0; EMBEDDING_VECTOR_DIMENSIONS - 1]).is_none());
        assert!(normalize_vector(vec![0.0; EMBEDDING_VECTOR_DIMENSIONS]).is_none());
        let mut invalid = vec![0.0; EMBEDDING_VECTOR_DIMENSIONS];
        invalid[0] = f64::NAN;
        assert!(normalize_vector(invalid).is_none());
        let mut infinite = vec![0.0; EMBEDDING_VECTOR_DIMENSIONS];
        infinite[0] = f64::INFINITY;
        assert!(normalize_vector(infinite).is_none());
        let mut vector = vec![0.0; EMBEDDING_VECTOR_DIMENSIONS];
        vector[0] = 3.0;
        vector[1] = 4.0;
        let normalized = normalize_vector(vector).unwrap();
        assert!((normalized[0] - 0.6).abs() < 1e-12);
        assert!((normalized[1] - 0.8).abs() < 1e-12);
        assert!((normalized.iter().map(|v| v * v).sum::<f64>() - 1.0).abs() < 1e-12);
        let mut large = vec![0.0; EMBEDDING_VECTOR_DIMENSIONS];
        large[0] = f64::MAX;
        large[1] = f64::MAX;
        assert!(normalize_vector(large).is_some());
    }

    #[test]
    fn profile_identity_is_stable_and_versioned() {
        let version = gemma2_model_version();
        assert_eq!(version, gemma2_model_version());
        assert_eq!(version.len(), 32);
        let base = "profile\nmodel\ndigest\nquery\ndocument\nl2-v1\n768";
        for changed in [
            "other-profile\nmodel\ndigest\nquery\ndocument\nl2-v1\n768",
            "profile\nother-model\ndigest\nquery\ndocument\nl2-v1\n768",
            "profile\nmodel\nother-digest\nquery\ndocument\nl2-v1\n768",
            "profile\nmodel\ndigest\nother-query\ndocument\nl2-v1\n768",
            "profile\nmodel\ndigest\nquery\nother-document\nl2-v1\n768",
            "profile\nmodel\ndigest\nquery\ndocument\nother-normalization\n768",
            "profile\nmodel\ndigest\nquery\ndocument\nl2-v1\n384",
        ] {
            assert_ne!(profile_identity(base), profile_identity(changed));
        }
    }

    #[test]
    fn only_the_pinned_model_digest_is_accepted() {
        let pinned = serde_json::json!({"models":[{
            "name": GEMMA2_MODEL,
            "digest": GEMMA2_DIGEST
        }]});
        assert!(model_list_has_pinned_digest(&pinned, GEMMA2_MODEL));
        let drifted = serde_json::json!({"models":[{
            "name": GEMMA2_MODEL,
            "digest": "different"
        }]});
        assert!(!model_list_has_pinned_digest(&drifted, GEMMA2_MODEL));
        assert!(!model_list_has_pinned_digest(&pinned, "another-model"));
    }
}
