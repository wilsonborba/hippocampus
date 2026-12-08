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
const GEMMA2_BODY_CHUNK_PREFIX: &str = "title: none | text: ";
const MAX_EMBED_REQUEST_BYTES: usize = 1792;
const EMBED_ENDPOINT_POLICY: &str = "ollama-api-embed-input-string-truncate-false-one-vector-v1";
const CHUNK_POLICY: &str = "utf8-char-boundary-full-coverage-1792-total-request-bytes-v1";
const AGGREGATION_POLICY: &str = "positive-payload-byte-weighted-unit-vectors-final-l2-v1";

#[derive(Debug, Clone, PartialEq)]
struct RequestChunk {
    prompt: String,
    payload_bytes: usize,
}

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
        self.embed_query(text)
    }

    fn embed_query<'a>(&'a self, text: &'a str) -> Pending<'a, Option<Vec<f64>>> {
        let chunks = query_chunks(text);
        Box::pin(async move { self.embed_chunks(chunks?).await })
    }

    fn document_input(&self, memory: &EmbeddingMemory) -> String {
        gemma2_document_prompt(
            memory.title.as_deref(),
            memory.summary.as_deref(),
            memory.content.as_deref(),
        )
    }

    fn embed_document<'a>(&'a self, memory: &'a EmbeddingMemory) -> Pending<'a, Option<Vec<f64>>> {
        let chunks = document_chunks(
            memory.title.as_deref(),
            memory.summary.as_deref(),
            memory.content.as_deref(),
        );
        Box::pin(async move { self.embed_chunks(chunks?).await })
    }
}

impl OllamaEmbedding {
    async fn embed_chunks(&self, chunks: Vec<RequestChunk>) -> Option<Vec<f64>> {
        if chunks.is_empty() || !self.pinned_model_available().await {
            return None;
        }
        let mut vectors = Vec::with_capacity(chunks.len());
        let mut all_chunks_valid = true;
        for chunk in chunks {
            if chunk.payload_bytes == 0 || chunk.prompt.len() > MAX_EMBED_REQUEST_BYTES {
                all_chunks_valid = false;
                break;
            }
            let Some(vector) = self.embed_one(&chunk.prompt).await else {
                all_chunks_valid = false;
                break;
            };
            vectors.push((chunk.payload_bytes, Some(vector)));
        }
        // Check the tag after the attempted full set even when a chunk failed.
        let model_still_pinned = self.pinned_model_available().await;
        if !all_chunks_valid || !model_still_pinned {
            return None;
        }
        let combined = aggregate_chunk_vectors(vectors)?;
        Some(combined)
    }

    async fn embed_one(&self, prompt: &str) -> Option<Vec<f64>> {
        let response = self
            .client
            .post(format!("{}/api/embed", self.url.trim_end_matches('/')))
            .json(&json!({"model":self.model,"input":prompt,"truncate":false}))
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        let value: serde_json::Value = response.json().await.ok()?;
        parse_single_embedding(&value)
    }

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

fn split_payload(input: &str, prefix: &str, suffix: &str) -> Option<Vec<RequestChunk>> {
    let overhead = prefix.len().checked_add(suffix.len())?;
    let capacity = MAX_EMBED_REQUEST_BYTES.checked_sub(overhead)?;
    if capacity == 0 && !input.is_empty() {
        return None;
    }
    if input.is_empty() {
        return Some(vec![RequestChunk {
            prompt: format!("{prefix}{suffix}"),
            payload_bytes: 1,
        }]);
    }
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < input.len() {
        let mut end = start.saturating_add(capacity).min(input.len());
        while end > start && !input.is_char_boundary(end) {
            end -= 1;
        }
        if end == start {
            return None;
        }
        let payload = &input[start..end];
        chunks.push(RequestChunk {
            prompt: format!("{prefix}{payload}{suffix}"),
            payload_bytes: payload.len(),
        });
        start = end;
    }
    Some(chunks)
}

fn query_chunks(query: &str) -> Option<Vec<RequestChunk>> {
    let prompt = gemma2_query_prompt(query);
    if prompt.len() <= MAX_EMBED_REQUEST_BYTES {
        return Some(vec![RequestChunk {
            prompt,
            payload_bytes: query.len().max(1),
        }]);
    }
    split_payload(query, GEMMA2_QUERY_PREFIX, "")
}

fn document_chunks(
    title: Option<&str>,
    summary: Option<&str>,
    content: Option<&str>,
) -> Option<Vec<RequestChunk>> {
    let has_title = title.is_some_and(|value| !value.is_empty());
    let title = title.filter(|value| !value.is_empty()).unwrap_or("none");
    let body = [summary, content]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let prompt = gemma2_document_prompt(Some(title), Some(&body), None);
    let payload_bytes = title.len().saturating_add(body.len()).max(1);
    if prompt.len() <= MAX_EMBED_REQUEST_BYTES {
        return Some(vec![RequestChunk {
            prompt,
            payload_bytes,
        }]);
    }

    let mut chunks = Vec::new();
    if has_title {
        chunks.extend(split_payload(
            title,
            GEMMA2_DOCUMENT_PREFIX,
            GEMMA2_DOCUMENT_MIDDLE,
        )?);
    }
    if !body.is_empty() {
        chunks.extend(split_payload(&body, GEMMA2_BODY_CHUNK_PREFIX, "")?);
    }
    if chunks.is_empty() {
        return None;
    }
    Some(chunks)
}

fn parse_single_embedding(response: &serde_json::Value) -> Option<Vec<f64>> {
    let vectors = response["embeddings"].as_array()?;
    if vectors.len() != 1 {
        return None;
    }
    let vector: Vec<f64> = serde_json::from_value(vectors[0].clone()).ok()?;
    normalize_vector(vector)
}

fn aggregate_chunk_vectors(chunks: Vec<(usize, Option<Vec<f64>>)>) -> Option<Vec<f64>> {
    if chunks.is_empty() {
        return None;
    }
    let mut combined = vec![0.0; EMBEDDING_VECTOR_DIMENSIONS];
    let mut total_weight = 0usize;
    for (weight, vector) in chunks {
        if weight == 0 {
            return None;
        }
        let vector = normalize_vector(vector?)?;
        total_weight = total_weight.checked_add(weight)?;
        for (sum, component) in combined.iter_mut().zip(vector) {
            *sum += component * weight as f64;
            if !sum.is_finite() {
                return None;
            }
        }
    }
    if total_weight == 0 {
        return None;
    }
    normalize_vector(combined)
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
    profile_identity(&gemma2_profile_descriptor())
}

fn gemma2_profile_descriptor() -> String {
    format!(
        "{EMBEDDING_GEMMA2_PROFILE}\n{GEMMA2_MODEL}\n{GEMMA2_DIGEST}\n{GEMMA2_QUERY_PREFIX}{{query}}\n{GEMMA2_DOCUMENT_PREFIX}{{title}}{GEMMA2_DOCUMENT_MIDDLE}{{summary_content}}\n{EMBED_ENDPOINT_POLICY}\n{CHUNK_POLICY}\nmax-request-bytes={MAX_EMBED_REQUEST_BYTES}\n{AGGREGATION_POLICY}\n{EMBEDDING_VECTOR_DIMENSIONS}"
    )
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
        let query = query_chunks("needle").unwrap();
        assert_eq!(query.len(), 1);
        assert_eq!(query[0].prompt, "task: search result | query: needle");
        let document =
            document_chunks(Some("A title"), Some("A summary"), Some("Body text")).unwrap();
        assert_eq!(document.len(), 1);
        assert_eq!(
            document[0].prompt,
            "title: A title | text: A summary Body text"
        );
    }

    #[test]
    fn long_thai_and_latin_queries_are_utf8_complete_and_byte_bounded() {
        let query = format!("{} Latin-tail-🚀", "ภาษาไทยข้อมูล".repeat(300));
        let chunks = query_chunks(&query).unwrap();
        assert!(chunks.len() > 1);
        assert!(
            chunks
                .iter()
                .all(|chunk| chunk.prompt.len() <= MAX_EMBED_REQUEST_BYTES)
        );
        let recovered = chunks
            .iter()
            .map(|chunk| chunk.prompt.strip_prefix(GEMMA2_QUERY_PREFIX).unwrap())
            .collect::<String>();
        assert_eq!(recovered, query);
        assert_eq!(
            chunks
                .iter()
                .map(|chunk| chunk.payload_bytes)
                .sum::<usize>(),
            query.len()
        );
    }

    #[test]
    fn long_title_and_body_are_both_fully_covered_with_document_prefixes() {
        let title = format!("หัวข้อยาว🚀{} Latin-title-tail", "ชื่อเรื่อง".repeat(300));
        let summary = "สรุปภาษาไทย ".repeat(100);
        let content = "content Latin body tail ".repeat(100);
        let body = format!("{summary} {content}");
        let chunks = document_chunks(Some(&title), Some(&summary), Some(&content)).unwrap();
        assert!(chunks.len() > 1);
        assert!(
            chunks
                .iter()
                .all(|chunk| chunk.prompt.len() <= MAX_EMBED_REQUEST_BYTES)
        );
        let mut recovered_title = String::new();
        let mut recovered_body = String::new();
        for chunk in &chunks {
            if let Some(title_part) = chunk
                .prompt
                .strip_prefix(GEMMA2_DOCUMENT_PREFIX)
                .and_then(|rest| rest.strip_suffix(GEMMA2_DOCUMENT_MIDDLE))
            {
                recovered_title.push_str(title_part);
            } else if let Some(body_part) = chunk.prompt.strip_prefix(GEMMA2_BODY_CHUNK_PREFIX) {
                recovered_body.push_str(body_part);
            } else {
                panic!("long document chunk lost its document prefix");
            }
        }
        assert_eq!(recovered_title, title);
        assert_eq!(recovered_body, body);
        assert_eq!(
            chunks
                .iter()
                .map(|chunk| chunk.payload_bytes)
                .sum::<usize>(),
            title.len() + body.len()
        );
    }

    #[test]
    fn weighted_aggregation_includes_tail_and_rejects_failed_or_malformed_chunks() {
        let mut first = vec![0.0; EMBEDDING_VECTOR_DIMENSIONS];
        first[0] = 1.0;
        let mut tail = vec![0.0; EMBEDDING_VECTOR_DIMENSIONS];
        tail[1] = 1.0;
        let combined = aggregate_chunk_vectors(vec![(100, Some(first)), (7, Some(tail))]).unwrap();
        assert!(combined[0] > 0.0);
        assert!(combined[1] > 0.0);
        assert!((combined[1] / combined[0] - 0.07).abs() < 1e-12);
        assert!(
            aggregate_chunk_vectors(vec![
                (100, Some(vec![1.0; EMBEDDING_VECTOR_DIMENSIONS])),
                (1, None)
            ])
            .is_none()
        );

        assert!(parse_single_embedding(&serde_json::json!({"embeddings":[]})).is_none());
        assert!(
            parse_single_embedding(&serde_json::json!({"embeddings":[vec![1.0; 3]]})).is_none()
        );
        assert!(
            parse_single_embedding(&serde_json::json!({
                "embeddings": [vec![0.0; EMBEDDING_VECTOR_DIMENSIONS]]
            }))
            .is_none()
        );
        assert!(parse_single_embedding(&serde_json::json!({
            "embeddings": [vec![1.0; EMBEDDING_VECTOR_DIMENSIONS], vec![1.0; EMBEDDING_VECTOR_DIMENSIONS]]
        })).is_none());
    }

    #[test]
    fn profile_v2_pins_chunk_api_and_aggregation_policy_separately_from_v1() {
        let descriptor = gemma2_profile_descriptor();
        assert!(descriptor.contains(EMBED_ENDPOINT_POLICY));
        assert!(descriptor.contains(CHUNK_POLICY));
        assert!(descriptor.contains(AGGREGATION_POLICY));
        assert!(descriptor.contains("max-request-bytes=1792"));
        let v1_descriptor = format!(
            "embeddinggemma2-retrieval-v1\n{GEMMA2_MODEL}\n{GEMMA2_DIGEST}\n{GEMMA2_QUERY_PREFIX}{{query}}\n{GEMMA2_DOCUMENT_PREFIX}{{title}}{GEMMA2_DOCUMENT_MIDDLE}{{summary_content}}\nl2-normalized-v1\n{EMBEDDING_VECTOR_DIMENSIONS}"
        );
        assert_ne!(gemma2_model_version(), profile_identity(&v1_descriptor));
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
