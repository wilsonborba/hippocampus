use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::Duration,
};

pub const EMBEDDING_GEMMA2_PROFILE: &str = "embeddinggemma2-retrieval-v2";

/// Private values stay in .env. These settings are safe to commit.
#[derive(Debug, Clone)]
pub struct Config {
    pub embedding: EmbeddingConfig,
    pub search_rrf_k: f64,
    pub filestore_app: String,
    pub filestore_timeout: Duration,
    pub listen: SocketAddr,
    pub document_database: String,
    pub database_connections: u32,
    pub document_timeout: Duration,
    pub graph_render_timeout: Duration,
    pub graph_max_depth: usize,
    pub scope_graph_max_depth: usize,
    pub graph_cluster_threshold: usize,
    pub graph_default_max_nodes: usize,
    pub list_default_limit: i64,
    pub scheduler_enabled: bool,
    pub expiration_interval: Duration,
    pub document_sync_interval: Duration,
    pub reconciliation_interval: Duration,
    pub expiration_batch_limit: i64,
    pub document_batch_limit: i64,
    pub reconciliation_batch_limit: i64,
    pub consolidation_max_candidates: usize,
    pub cli_app_id: String,
    pub log_file: std::path::PathBuf,
    pub log_max_bytes: u64,
    pub log_backups: usize,
    pub cors_max_age_seconds: u32,
    pub cors_allow_origins: Vec<String>,
}
impl Config {
    pub fn production() -> Self {
        Self {
            listen: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 8001),
            document_database: "hippocampus_v2".into(),
            ..Self::default()
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            embedding: EmbeddingConfig::default(),
            search_rrf_k: 60.0,
            filestore_app: "hippocampus".into(),
            filestore_timeout: Duration::from_secs(30),
            listen: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 18001),
            document_database: "hippocampus_v2_test".into(),
            database_connections: 5,
            document_timeout: Duration::from_secs(10),
            graph_render_timeout: Duration::from_secs(10),
            graph_max_depth: 2,
            scope_graph_max_depth: 3,
            graph_cluster_threshold: 40,
            graph_default_max_nodes: 300,
            list_default_limit: 20,
            scheduler_enabled: true,
            expiration_interval: Duration::from_secs(300),
            document_sync_interval: Duration::from_secs(120),
            reconciliation_interval: Duration::from_secs(1800),
            expiration_batch_limit: 200,
            document_batch_limit: 50,
            reconciliation_batch_limit: 200,
            consolidation_max_candidates: 50,
            cli_app_id: "hippocampus".into(),
            log_file: "var/hippocampus.log".into(),
            log_max_bytes: 5 * 1024 * 1024,
            log_backups: 3,
            cors_max_age_seconds: 600,
            cors_allow_origins: vec!["*".into()],
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum EmbeddingBackend {
    None,
    Ollama,
}
#[derive(Debug, Clone)]
pub struct EmbeddingConfig {
    pub backend: EmbeddingBackend,
    pub model: Option<String>,
    pub profile: Option<String>,
    pub index_workspaces: Vec<String>,
    pub base_url: String,
    pub timeout: Duration,
    pub batch_limit: i64,
    pub interval: Duration,
}
impl Default for EmbeddingConfig {
    fn default() -> Self {
        Self {
            backend: EmbeddingBackend::None,
            model: None,
            profile: None,
            index_workspaces: Vec::new(),
            base_url: "http://127.0.0.1:11434".into(),
            timeout: Duration::from_secs(30),
            batch_limit: 50,
            interval: Duration::from_secs(60),
        }
    }
}

impl EmbeddingConfig {
    /// Read the shared API/CLI embedding opt-in. The default remains disabled.
    pub fn from_environment() -> Result<Self, String> {
        let values: BTreeMap<String, String> = [
            "HIPPOCAMPUS_EMBEDDING_BACKEND",
            "HIPPOCAMPUS_EMBEDDING_MODEL",
            "HIPPOCAMPUS_EMBEDDING_BASE_URL",
            "HIPPOCAMPUS_EMBEDDING_PROFILE",
            "HIPPOCAMPUS_EMBEDDING_INDEX_WORKSPACES",
            "HIPPOCAMPUS_EMBEDDING_TIMEOUT_SECONDS",
            "HIPPOCAMPUS_EMBEDDING_BATCH_LIMIT",
            "HIPPOCAMPUS_EMBEDDING_INTERVAL_SECONDS",
        ]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok().map(|value| (key.to_owned(), value)))
        .collect();
        Self::from_values(&values)
    }

    fn from_values(values: &BTreeMap<String, String>) -> Result<Self, String> {
        let mut config = Self::default();
        let backend = values
            .get("HIPPOCAMPUS_EMBEDDING_BACKEND")
            .map(String::as_str)
            .unwrap_or("none");
        config.backend = match backend {
            "none" => EmbeddingBackend::None,
            "ollama" => EmbeddingBackend::Ollama,
            _ => return Err("HIPPOCAMPUS_EMBEDDING_BACKEND must be none or ollama".into()),
        };
        config.model = values.get("HIPPOCAMPUS_EMBEDDING_MODEL").cloned();
        config.profile = values.get("HIPPOCAMPUS_EMBEDDING_PROFILE").cloned();
        config.index_workspaces = values
            .get("HIPPOCAMPUS_EMBEDDING_INDEX_WORKSPACES")
            .into_iter()
            .flat_map(|value| value.split(','))
            .map(str::trim)
            .filter(|scope| !scope.is_empty())
            .map(str::to_owned)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        if let Some(url) = values.get("HIPPOCAMPUS_EMBEDDING_BASE_URL") {
            config.base_url = validate_embedding_url(url)?;
        }
        if config.backend == EmbeddingBackend::Ollama {
            if config.model.as_deref() != Some("embeddinggemma-2:270m-q8_0-text") {
                return Err("Ollama opt-in requires the pinned EmbeddingGemma-2 text model".into());
            }
            if config.profile.as_deref() != Some(EMBEDDING_GEMMA2_PROFILE) {
                return Err("Ollama opt-in requires the pinned retrieval profile".into());
            }
            if !values.contains_key("HIPPOCAMPUS_EMBEDDING_BASE_URL") {
                return Err("Ollama opt-in requires an explicit embedding base URL".into());
            }
        }
        config.timeout = Duration::from_secs(parse_bounded(
            values,
            "HIPPOCAMPUS_EMBEDDING_TIMEOUT_SECONDS",
            30,
            1,
            120,
        )?);
        config.batch_limit =
            parse_bounded(values, "HIPPOCAMPUS_EMBEDDING_BATCH_LIMIT", 50, 1, 200)? as i64;
        config.interval = Duration::from_secs(parse_bounded(
            values,
            "HIPPOCAMPUS_EMBEDDING_INTERVAL_SECONDS",
            60,
            1,
            86_400,
        )?);
        Ok(config)
    }
}

fn parse_bounded(
    values: &BTreeMap<String, String>,
    key: &str,
    default: u64,
    minimum: u64,
    maximum: u64,
) -> Result<u64, String> {
    let Some(raw) = values.get(key) else {
        return Ok(default);
    };
    let value = raw
        .parse::<u64>()
        .map_err(|_| format!("{key} must be an integer"))?;
    if !(minimum..=maximum).contains(&value) {
        return Err(format!("{key} must be between {minimum} and {maximum}"));
    }
    Ok(value)
}

fn validate_embedding_url(raw: &str) -> Result<String, String> {
    let url = reqwest::Url::parse(raw)
        .map_err(|_| "HIPPOCAMPUS_EMBEDDING_BASE_URL must be an absolute HTTP(S) URL".to_owned())?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !matches!(url.path(), "" | "/")
    {
        return Err("HIPPOCAMPUS_EMBEDDING_BASE_URL must contain only an HTTP(S) origin".into());
    }
    Ok(url.origin().ascii_serialization())
}

#[cfg(test)]
mod embedding_config_tests {
    use super::*;

    #[test]
    fn embeddings_are_disabled_without_opt_in() {
        let config = EmbeddingConfig::from_values(&BTreeMap::new()).unwrap();
        assert_eq!(config.backend, EmbeddingBackend::None);
        assert!(config.model.is_none());
        assert!(config.index_workspaces.is_empty());
    }

    #[test]
    fn indexing_workspace_allowlist_is_trimmed_and_deduplicated() {
        let config = EmbeddingConfig::from_values(&BTreeMap::from([(
            "HIPPOCAMPUS_EMBEDDING_INDEX_WORKSPACES".into(),
            " asodya, cortex,asodya ,, ".into(),
        )]))
        .unwrap();
        assert_eq!(
            config.index_workspaces,
            vec!["asodya".to_owned(), "cortex".to_owned()]
        );
    }

    #[test]
    fn ollama_requires_the_exact_model_profile_and_explicit_origin() {
        let values = BTreeMap::from([
            ("HIPPOCAMPUS_EMBEDDING_BACKEND".into(), "ollama".into()),
            (
                "HIPPOCAMPUS_EMBEDDING_MODEL".into(),
                "embeddinggemma-2:270m-q8_0-text".into(),
            ),
            (
                "HIPPOCAMPUS_EMBEDDING_BASE_URL".into(),
                "http://127.0.0.1:11434".into(),
            ),
            (
                "HIPPOCAMPUS_EMBEDDING_PROFILE".into(),
                EMBEDDING_GEMMA2_PROFILE.into(),
            ),
        ]);
        let config = EmbeddingConfig::from_values(&values).unwrap();
        assert_eq!(config.backend, EmbeddingBackend::Ollama);
        assert_eq!(config.base_url, "http://127.0.0.1:11434");
        let mut bad = values;
        bad.insert("HIPPOCAMPUS_EMBEDDING_PROFILE".into(), "other".into());
        assert!(EmbeddingConfig::from_values(&bad).is_err());
    }

    #[test]
    fn embedding_url_rejects_credentials_paths_queries_and_fragments() {
        for value in [
            "ftp://127.0.0.1:11434",
            "http://user:secret@127.0.0.1:11434",
            "http://127.0.0.1:11434/api",
            "http://127.0.0.1:11434?token=x",
            "http://127.0.0.1:11434/#fragment",
        ] {
            assert!(validate_embedding_url(value).is_err());
        }
    }

    #[test]
    fn ollama_opt_in_fails_closed_when_required_fields_are_missing() {
        let values = BTreeMap::from([("HIPPOCAMPUS_EMBEDDING_BACKEND".into(), "ollama".into())]);
        assert!(EmbeddingConfig::from_values(&values).is_err());
    }
}
