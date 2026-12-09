use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use chrono::Utc;
use hippocampus::{
    core::config::{EMBEDDING_GEMMA2_PROFILE, EmbeddingBackend, EmbeddingConfig},
    dal::{
        local::{store::Store, test_database},
        remote::{
            embeddings::{DisabledEmbedding, configured},
            files::FsmClient,
        },
    },
    domain::{
        models::embedding::{EmbeddingSource, Pending},
        services::memories::MemoryService,
        tasks::embeddings::run as run_embeddings,
    },
    presentation::api::{AppState, router},
};
use serde_json::{Value, json};
use sqlx::Row;
use std::{
    collections::{BTreeMap, BTreeSet},
    net::IpAddr,
    str::FromStr,
    sync::Arc,
    time::Duration,
};
use tower::ServiceExt;

const MODEL: &str = "embeddinggemma-2:270m-q8_0-text";
const DIGEST: &str = "c21dd30c1e38444d3b4faa091407b6fa97221447b4965d74931d43d7f09bbbfd";
const PROFILE_VERSION: &str = "8f924b3414041ddfed4b72a0e6307388";
const FIXTURE_LIMIT: usize = 6;
const TOTAL_TIMEOUT: Duration = Duration::from_secs(420);
const FIXTURES: [(&str, &str, &str, &str, &str); FIXTURE_LIMIT] = [
    (
        "Road collision response",
        "Paramedics treated an injured passenger after a road collision.",
        "The passenger was transported for observation.",
        "Who offered emergency care to the traveler following a highway mishap?",
        "F1",
    ),
    (
        "Frozen pond",
        "Pond water became solid ice during freezing weather.",
        "The change from liquid to solid was caused by cold temperatures.",
        "What did the liquid become after temperatures plunged below zero?",
        "F2",
    ),
    (
        "Sleepy puppy",
        "A young dog rested on a warm sofa.",
        "The puppy slept in the living room.",
        "Where did the little canine take a nap?",
        "F3",
    ),
    (
        "Dry garden",
        "The garden plants wilted during a long drought.",
        "The soil became dry without rain.",
        "What happened to the vegetation when rainfall was absent for weeks?",
        "F4",
    ),
    (
        "Guitar tuning",
        "A standard six-string guitar uses E A D G B E tuning.",
        "The strings are tuned from low to high.",
        "Which notes describe the instrument's tuning from lowest to highest?",
        "F5",
    ),
    (
        "Academic award",
        "A student felt delighted after receiving a scholarship.",
        "The award recognized academic achievement.",
        "How did the recipient react to getting financial support for university?",
        "F6",
    ),
];

#[tokio::test]
#[ignore = "Root-only: requires an explicitly admitted empty hippocampus_smoke_<token> database and pinned Ollama model"]
async fn isolated_six_fixture_hybrid_search_smoke() {
    let attempt_id = match std::env::var("HIPPOCAMPUS_P3_ATTEMPT_ID") {
        Ok(value) if uuid::Uuid::parse_str(&value).is_ok() => value,
        _ => {
            println!(
                "P3_SMOKE_STATUS {}",
                json!({"state":"FAILED","reason":"exact Root attempt UUID missing"})
            );
            panic!("P3 smoke lease attempt identity is missing or invalid");
        }
    };
    let outcome = tokio::time::timeout(TOTAL_TIMEOUT, run_smoke(&attempt_id)).await;
    match outcome {
        Ok(Ok(())) => println!(
            "P3_SMOKE_STATUS {}",
            json!({"attempt_id":attempt_id,"state":"PASS"})
        ),
        Ok(Err(reason)) => {
            println!(
                "P3_SMOKE_STATUS {}",
                json!({"attempt_id":attempt_id,"state":"FAILED","reason":reason})
            );
            panic!("P3 smoke admission or acceptance failed");
        }
        Err(_) => {
            println!(
                "P3_SMOKE_STATUS {}",
                json!({"attempt_id":attempt_id,"state":"TIMEOUT","deadline_seconds":420})
            );
            panic!("P3 smoke exceeded its 420 second total deadline");
        }
    }
}

async fn run_smoke(attempt_id: &str) -> Result<(), &'static str> {
    // Require the complete disposable target tuple before opening any connection.
    // No dotenv load: Root's isolated lease supplies the exact private environment.
    let expected_db = std::env::var("HIPPOCAMPUS_TEST_DATABASE_NAME")
        .map_err(|_| "explicit smoke database name is required")?;
    let expected_role = std::env::var("HIPPOCAMPUS_TEST_DATABASE_ROLE")
        .map_err(|_| "explicit smoke role is required")?;
    let expected_host = std::env::var("HIPPOCAMPUS_P3_EXPECTED_DB_HOST")
        .map_err(|_| "exact database host is required")?;
    let expected_port = std::env::var("HIPPOCAMPUS_P3_EXPECTED_DB_PORT")
        .map_err(|_| "exact database port is required")?
        .parse::<u16>()
        .map_err(|_| "database port is invalid")?;
    if expected_port == 0 {
        return Err("database port is invalid");
    }
    let expected_host_ip = expected_host
        .parse::<IpAddr>()
        .map_err(|_| "database host must be an exact IP address")?;
    let db_token = expected_db
        .strip_prefix("hippocampus_smoke_")
        .ok_or("database is outside the explicit smoke namespace")?;
    let role_token = expected_role
        .strip_prefix("hippocampus_smoke_")
        .ok_or("role is outside the explicit smoke namespace")?;
    if db_token.len() < 8
        || db_token.len() > 32
        || !db_token
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        || db_token != role_token
    {
        return Err("database and role must share one lowercase hex smoke token");
    }
    let database_url = std::env::var("HIPPOCAMPUS_TEST_DATABASE_URL")
        .map_err(|_| "isolated database URL is missing")?;
    let database_url = database_url.replacen("postgresql+psycopg://", "postgresql://", 1);
    let options = sqlx::postgres::PgConnectOptions::from_str(&database_url)
        .map_err(|_| "isolated database URL is invalid")?;
    if options.get_database() != Some(expected_db.as_str())
        || options.get_username() != expected_role.as_str()
        || options.get_host() != expected_host.as_str()
        || options.get_port() != expected_port
    {
        return Err("database URL does not match the exact leased host, port, name, and role");
    }
    let pool = test_database::connect()
        .await
        .map_err(|_| "isolated test database connection failed")?;
    let identity = sqlx::query(
        "SELECT current_database() AS db, current_user AS role, session_user AS session_role, \
         COALESCE(host(inet_server_addr()), 'local') AS server, inet_server_port() AS server_port, \
         r.rolsuper AS is_superuser, r.rolinherit AS inherits_roles, \
         r.rolcreatedb AS can_create_db, r.rolcreaterole AS can_create_role, \
         r.rolreplication AS can_replicate, r.rolbypassrls AS bypass_rls, \
         EXISTS (SELECT 1 FROM pg_auth_members m WHERE m.member=r.oid) AS has_role_memberships, \
         (SELECT count(*)::bigint FROM pg_stat_activity a \
           WHERE a.datname=current_database() AND a.pid<>pg_backend_pid()) AS other_sessions \
         FROM pg_roles r WHERE r.rolname=current_user",
    )
    .fetch_one(&pool)
    .await
    .map_err(|_| "isolated database identity query failed")?;
    let db_name: String = identity
        .try_get("db")
        .map_err(|_| "database identity unavailable")?;
    let db_role: String = identity
        .try_get("role")
        .map_err(|_| "database role unavailable")?;
    let session_role: String = identity
        .try_get("session_role")
        .map_err(|_| "database session role unavailable")?;
    let server: String = identity
        .try_get("server")
        .map_err(|_| "database server identity unavailable")?;
    let server_port: Option<i32> = identity
        .try_get("server_port")
        .map_err(|_| "database port identity unavailable")?;
    let is_superuser: bool = identity
        .try_get("is_superuser")
        .map_err(|_| "database privilege identity unavailable")?;
    let inherits_roles: bool = identity
        .try_get("inherits_roles")
        .map_err(|_| "database role inheritance state unavailable")?;
    let can_create_db: bool = identity
        .try_get("can_create_db")
        .map_err(|_| "database role privilege state unavailable")?;
    let can_create_role: bool = identity
        .try_get("can_create_role")
        .map_err(|_| "database role privilege state unavailable")?;
    let can_replicate: bool = identity
        .try_get("can_replicate")
        .map_err(|_| "database role privilege state unavailable")?;
    let bypass_rls: bool = identity
        .try_get("bypass_rls")
        .map_err(|_| "database role privilege state unavailable")?;
    let has_role_memberships: bool = identity
        .try_get("has_role_memberships")
        .map_err(|_| "database role membership state unavailable")?;
    let other_sessions: i64 = identity
        .try_get("other_sessions")
        .map_err(|_| "database concurrent-session state unavailable")?;
    let server_ip = server
        .parse::<IpAddr>()
        .map_err(|_| "database server address unavailable")?;
    if db_name != expected_db
        || db_role != expected_role
        || session_role != expected_role
        || server_ip != expected_host_ip
        || server_port != Some(expected_port as i32)
        || is_superuser
        || inherits_roles
        || can_create_db
        || can_create_role
        || can_replicate
        || bypass_rls
        || has_role_memberships
        || other_sessions != 0
    {
        return Err("connected session is not the exact restricted smoke database identity");
    }
    let migrations: Vec<(i64, bool)> =
        sqlx::query_as("SELECT version, success FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&pool)
            .await
            .map_err(|_| "test schema migration inventory unavailable")?;
    if migrations != vec![(1_i64, true), (2, true), (3, true), (4, true), (5, true)] {
        return Err("test database does not have the exact successful five-migration schema");
    }
    let vector_extension: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_extension WHERE extname='vector')")
            .fetch_one(&pool)
            .await
            .map_err(|_| "pgvector extension inventory unavailable")?;
    if !vector_extension {
        return Err("test database is missing the expected pgvector extension");
    }
    let columns: Vec<(String, String, bool)> = sqlx::query_as(
        "SELECT a.attname, format_type(a.atttypid,a.atttypmod), a.attnotnull \
         FROM pg_attribute a JOIN pg_class c ON c.oid=a.attrelid \
         JOIN pg_namespace n ON n.oid=c.relnamespace \
         WHERE n.nspname='public' AND c.relname='memory_embedding' \
           AND a.attnum>0 AND NOT a.attisdropped ORDER BY a.attnum",
    )
    .fetch_all(&pool)
    .await
    .map_err(|_| "embedding table column inventory unavailable")?;
    let expected_columns = vec![
        ("id".to_string(), "character varying(64)".to_string(), true),
        (
            "memory_id".to_string(),
            "character varying(64)".to_string(),
            true,
        ),
        (
            "model".to_string(),
            "character varying(128)".to_string(),
            true,
        ),
        (
            "model_version".to_string(),
            "character varying(32)".to_string(),
            false,
        ),
        ("dimensions".to_string(), "integer".to_string(), true),
        ("embedding".to_string(), "vector".to_string(), true),
        (
            "source_text_hash".to_string(),
            "character varying(64)".to_string(),
            false,
        ),
        (
            "created_at".to_string(),
            "timestamp with time zone".to_string(),
            true,
        ),
    ];
    if columns != expected_columns {
        return Err("memory_embedding columns differ from the owner-reviewed schema");
    }
    let constraints: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT conname, contype::text, pg_get_constraintdef(oid) \
         FROM pg_constraint WHERE conrelid='public.memory_embedding'::regclass \
         ORDER BY conname",
    )
    .fetch_all(&pool)
    .await
    .map_err(|_| "embedding table constraint inventory unavailable")?;
    let expected_constraints = vec![
        (
            "memory_embedding_memory_id_fkey".to_string(),
            "f".to_string(),
            "FOREIGN KEY (memory_id) REFERENCES memory(id)".to_string(),
        ),
        (
            "memory_embedding_pkey".to_string(),
            "p".to_string(),
            "PRIMARY KEY (id)".to_string(),
        ),
        (
            "uq_memory_embedding_model".to_string(),
            "u".to_string(),
            "UNIQUE (memory_id, model, model_version)".to_string(),
        ),
    ];
    if constraints != expected_constraints {
        return Err("memory_embedding constraints differ from the owner-reviewed schema");
    }
    let indexes: Vec<(String, bool, bool, bool)> = sqlx::query_as(
        "SELECT x.relname, i.indisunique, i.indisvalid, i.indisready \
         FROM pg_index i JOIN pg_class t ON t.oid=i.indrelid \
         JOIN pg_namespace n ON n.oid=t.relnamespace \
         JOIN pg_class x ON x.oid=i.indexrelid \
         WHERE n.nspname='public' AND t.relname='memory_embedding' ORDER BY x.relname",
    )
    .fetch_all(&pool)
    .await
    .map_err(|_| "embedding table index inventory unavailable")?;
    let expected_indexes = vec![
        (
            "ix_memory_embedding_memory_id".to_string(),
            false,
            true,
            true,
        ),
        ("memory_embedding_pkey".to_string(), true, true, true),
        ("uq_memory_embedding_model".to_string(), true, true, true),
    ];
    if indexes != expected_indexes {
        return Err("memory_embedding indexes differ from the owner-reviewed schema");
    }
    let initial_memory: i64 = sqlx::query_scalar("SELECT count(*)::bigint FROM memory")
        .fetch_one(&pool)
        .await
        .map_err(|_| "initial memory aggregate unavailable")?;
    let initial_vectors: i64 = sqlx::query_scalar("SELECT count(*)::bigint FROM memory_embedding")
        .fetch_one(&pool)
        .await
        .map_err(|_| "initial vector aggregate unavailable")?;
    if initial_memory != 0 || initial_vectors != 0 {
        return Err("refusing nonempty smoke database; no fixture writes performed");
    }

    let config =
        EmbeddingConfig::from_environment().map_err(|_| "embedding configuration rejected")?;
    if config.backend != EmbeddingBackend::Ollama
        || config.model.as_deref() != Some(MODEL)
        || config.profile.as_deref() != Some(EMBEDDING_GEMMA2_PROFILE)
        || config.timeout > Duration::from_secs(10)
        || config.batch_limit != 2
    {
        return Err("embedding profile or request budget differs from the pinned smoke contract");
    }
    let model = configured(&config);
    if model.name() != MODEL || model.model_version() != PROFILE_VERSION {
        return Err("configured embedding identity differs from the pinned source profile");
    }
    let probe = model
        .embed_query(FIXTURES[0].3)
        .await
        .ok_or("pinned model digest or 768-dimensional inference check failed")?;
    if probe.len() != 768 || probe.iter().any(|v| !v.is_finite()) {
        return Err("pinned model response is not a finite 768-vector");
    }
    let norm = probe.iter().map(|v| v * v).sum::<f64>().sqrt();
    if !norm.is_finite() || (norm - 1.0).abs() > 1e-6 {
        return Err("pinned model response normalization check failed");
    }
    let first_query_vector = probe;

    let store = Store { pool: pool.clone() };
    let state = AppState {
        embedding: model.clone(),
        filestore: Arc::new(FsmClient::default()),
        service: MemoryService {
            store: store.clone(),
        },
        documents: Default::default(),
        api_keys: Arc::new(BTreeMap::new()),
    };
    let app = router(state);
    let token = format!("p3smoke{}", uuid::Uuid::new_v4().simple());
    let workspace = token.clone();
    let app_id = token.clone();
    let mut fixture_ids = Vec::with_capacity(FIXTURE_LIMIT);
    for (title, summary, content, _, label) in FIXTURES {
        let request = json!({
            "title": title,
            "summary": summary,
            "content": content,
            "memory_type": "semantic",
            "workspace_id": workspace,
            "app_id": app_id,
            "user_uuid_id": null
        });
        let response = call(&app, "/api/v1/memories", request, StatusCode::CREATED).await?;
        let id = response["data"]["id"]
            .as_str()
            .ok_or("fixture create returned no memory id")?
            .to_owned();
        fixture_ids.push((label, id));
    }
    if fixture_ids.len() != FIXTURE_LIMIT {
        return Err("fixture cap mismatch");
    }
    let expected_fixture_ids: BTreeSet<String> =
        fixture_ids.iter().map(|(_, id)| id.clone()).collect();
    if expected_fixture_ids.len() != FIXTURE_LIMIT {
        return Err("fixture creation did not produce six distinct IDs");
    }
    let after_create: i64 = sqlx::query_scalar("SELECT count(*)::bigint FROM memory")
        .fetch_one(&pool)
        .await
        .map_err(|_| "post-create memory aggregate unavailable")?;
    if after_create != FIXTURE_LIMIT as i64 {
        return Err("database contains rows beyond the six-fixture cap");
    }

    let index_workspaces = vec![workspace.clone()];
    let report = run_embeddings(
        &store,
        model.as_ref(),
        &index_workspaces,
        config.batch_limit,
        Utc::now(),
    )
    .await
    .map_err(|_| "isolated embedding pass failed")?;
    if report.processed != FIXTURE_LIMIT
        || report.embedded != FIXTURE_LIMIT
        || report.skipped_no_provider != 0
        || report.failed != 0
    {
        return Err("embedding pass did not process exactly six fixture rows");
    }
    let groups: Vec<(String, String, i32, i64)> = sqlx::query_as(
        "SELECT model, model_version, dimensions, count(*)::bigint \
         FROM memory_embedding GROUP BY model, model_version, dimensions",
    )
    .fetch_all(&pool)
    .await
    .map_err(|_| "embedding metadata aggregate unavailable")?;
    if groups.len() != 1
        || groups[0].0 != MODEL
        || groups[0].1 != PROFILE_VERSION
        || groups[0].2 != 768
        || groups[0].3 != FIXTURE_LIMIT as i64
    {
        return Err("stored profile metadata differs from the six-fixture contract");
    }

    let fixture_by_label: BTreeMap<&str, &str> = fixture_ids
        .iter()
        .map(|(label, id)| (*label, id.as_str()))
        .collect();
    // Compare every semantic-enabled API ranking to a backend-none counterfactual.
    // This avoids treating the RRF `semantic` label itself as quality evidence.
    let lexical_state = AppState {
        embedding: Arc::new(DisabledEmbedding),
        filestore: Arc::new(FsmClient::default()),
        service: MemoryService {
            store: store.clone(),
        },
        documents: Default::default(),
        api_keys: Arc::new(BTreeMap::new()),
    };
    let lexical_app = router(lexical_state);
    let mut ranked = Vec::with_capacity(FIXTURE_LIMIT);
    let mut hybrid_top3 = 0usize;
    let mut hybrid_ahead_of_four_of_five = 0usize;
    let mut semantic_gain = 0usize;
    for (_, _, _, question, label) in FIXTURES.iter() {
        let expected_id = fixture_by_label
            .get(label)
            .copied()
            .ok_or("fixture label missing")?;
        let response = call(
            &app,
            "/api/v1/search",
            json!({"text":question,"workspace_id":workspace,"app_id":app_id,
                   "user_uuid_id":null,"limit":6,"expand":0,"historical":false}),
            StatusCode::OK,
        )
        .await?;
        let rows = response["data"]
            .as_array()
            .ok_or("search response is not an array")?;
        let mut ids = Vec::with_capacity(rows.len());
        let mut expected_rank = None;
        let mut expected_has_semantic = false;
        for (index, row) in rows.iter().enumerate() {
            let id = row["memory"]["id"]
                .as_str()
                .ok_or("search result id missing")?;
            if !fixture_ids.iter().any(|(_, fixture_id)| fixture_id == id) {
                return Err("search returned an ID outside the six-fixture scope");
            }
            ids.push(id.to_owned());
            if fixture_by_label.get(label).copied() == Some(id) {
                expected_rank = Some(index + 1);
                expected_has_semantic = row["match_reasons"]
                    .as_array()
                    .is_some_and(|reasons| reasons.iter().any(|r| r == "semantic"));
            }
        }
        let returned_fixture_ids: BTreeSet<String> = ids.iter().cloned().collect();
        if ids.len() != FIXTURE_LIMIT
            || returned_fixture_ids.len() != FIXTURE_LIMIT
            || returned_fixture_ids != expected_fixture_ids
        {
            return Err(
                "hybrid search must return the six distinct fixture IDs before rank acceptance",
            );
        }
        let rank = expected_rank.ok_or("expected fixture absent from scoped search")?;
        if rank <= 3 {
            hybrid_top3 += 1;
        }
        // With exactly six scoped rows, rank <= 2 means the expected result
        // ranks ahead of at least four of the five unrelated fixtures.
        if rank <= 2 {
            hybrid_ahead_of_four_of_five += 1;
        }
        if !expected_has_semantic {
            return Err("hybrid expected result lacks a semantic candidate contribution");
        }
        let lexical_response = call(
            &lexical_app,
            "/api/v1/search",
            json!({"text":question,"workspace_id":workspace,"app_id":app_id,
                   "user_uuid_id":null,"limit":6,"expand":0,"historical":false}),
            StatusCode::OK,
        )
        .await?;
        let lexical_rows = lexical_response["data"]
            .as_array()
            .ok_or("lexical counterfactual is not an array")?;
        let mut lexical_ids = Vec::with_capacity(lexical_rows.len());
        for row in lexical_rows {
            let id = row["memory"]["id"]
                .as_str()
                .ok_or("lexical counterfactual result id missing")?;
            if !fixture_ids.iter().any(|(_, fixture_id)| fixture_id == id) {
                return Err("lexical counterfactual returned an ID outside the six-fixture scope");
            }
            if row["match_reasons"].as_array().is_none_or(|reasons| {
                !reasons.iter().any(|reason| reason == "word")
                    || reasons.iter().any(|reason| reason == "semantic")
            }) {
                return Err("backend-none counterfactual included non-lexical evidence");
            }
            lexical_ids.push(id.to_owned());
        }
        let lexical_rank = lexical_ids
            .iter()
            .position(|id| id == expected_id)
            .map(|i| i + 1);
        if lexical_rank.is_none_or(|lexical| rank < lexical) {
            semantic_gain += 1;
        }
        ranked.push(
            json!({"expected":label,"hybrid_rank":rank,"lexical_only_rank":lexical_rank,
            "hybrid_returned_ids":ids,"lexical_only_returned_ids":lexical_ids}),
        );
    }
    if hybrid_top3 < 5 || hybrid_ahead_of_four_of_five < 5 || semantic_gain == 0 {
        return Err(
            "hybrid quality needs five top-three answers, five answers ahead of four unrelated fixtures, and an improvement over lexical-only ranking",
        );
    }

    // Exercise application/user filters on the semantic vector path too. The
    // provider reuses the already captured actual query vector, so these checks
    // add no Ollama calls and test only database/API scope isolation.
    let scope_app = router(AppState {
        embedding: Arc::new(CachedProbeEmbedding {
            vector: first_query_vector.clone(),
        }),
        filestore: Arc::new(FsmClient::default()),
        service: MemoryService {
            store: store.clone(),
        },
        documents: Default::default(),
        api_keys: Arc::new(BTreeMap::new()),
    });
    let wrong_app = call(
        &scope_app,
        "/api/v1/search",
        json!({"text":"paramedics treated passenger","workspace_id":workspace,
               "app_id":format!("{app_id}-other"),"user_uuid_id":null,"limit":6,"expand":0}),
        StatusCode::OK,
    )
    .await?;
    if wrong_app["data"]
        .as_array()
        .is_none_or(|rows| !rows.is_empty())
    {
        return Err("cross-app scope returned a fixture");
    }
    let wrong_user = call(
        &scope_app,
        "/api/v1/search",
        json!({"text":"paramedics treated passenger","workspace_id":workspace,
               "app_id":app_id,"user_uuid_id":"p3-smoke-user-probe","limit":6,"expand":0}),
        StatusCode::OK,
    )
    .await?;
    if wrong_user["data"]
        .as_array()
        .is_none_or(|rows| !rows.is_empty())
    {
        return Err("user-specific scope returned app-only fixtures");
    }

    let lexical = call(
        &lexical_app,
        "/api/v1/search",
        json!({"text":"paramedics treated passenger","workspace_id":workspace,
               "app_id":app_id,"user_uuid_id":null,"limit":6,"expand":0}),
        StatusCode::OK,
    )
    .await?;
    let lexical_rows = lexical["data"]
        .as_array()
        .ok_or("lexical response is not an array")?;
    let lexical_f1 = fixture_by_label
        .get("F1")
        .copied()
        .ok_or("F1 fixture missing")?;
    if !lexical_rows.iter().any(|row| {
        row["memory"]["id"] == lexical_f1
            && row["match_reasons"].as_array().is_some_and(|reasons| {
                reasons.iter().any(|reason| reason == "word")
                    && reasons.iter().all(|reason| reason != "semantic")
            })
    }) {
        return Err("disabled backend did not preserve lexical-only exact-overlap search");
    }

    let final_memory: i64 = sqlx::query_scalar("SELECT count(*)::bigint FROM memory")
        .fetch_one(&pool)
        .await
        .map_err(|_| "final memory aggregate unavailable")?;
    let final_vectors: i64 = sqlx::query_scalar("SELECT count(*)::bigint FROM memory_embedding")
        .fetch_one(&pool)
        .await
        .map_err(|_| "final vector aggregate unavailable")?;
    if final_memory != FIXTURE_LIMIT as i64 || final_vectors != FIXTURE_LIMIT as i64 {
        return Err("final aggregates differ from six isolated fixture rows");
    }
    println!(
        "P3_SMOKE_RECEIPT {}",
        json!({
            "attempt_id":attempt_id,"source_head":"d480d75c62bb70f46d060adc6fb454d7bf351887",
            "model":MODEL,"model_digest":DIGEST,"profile_version":PROFILE_VERSION,
            "db_name":db_name,"db_role":db_role,"db_session_role":session_role,
            "db_server":server,"db_port":server_port,"scope_token":token,
            "fixture_ids":fixture_ids.iter().map(|(label,id)|json!({"fixture":label,"id":id})).collect::<Vec<_>>(),
            "ranked_queries":ranked,"hybrid_top3":hybrid_top3,
            "hybrid_ahead_of_four_of_five":hybrid_ahead_of_four_of_five,
            "semantic_gain_over_lexical":semantic_gain,
            "memory_count":final_memory,
            "embedding_count":final_vectors,"profile_groups":groups,
            "lexical_fallback_fixture":"F1"
        })
    );
    pool.close().await;
    Ok(())
}

async fn call(
    app: &Router,
    path: &str,
    payload: Value,
    expected: StatusCode,
) -> Result<Value, &'static str> {
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(payload.to_string()))
        .map_err(|_| "failed to construct in-process API request")?;
    let response = app
        .clone()
        .oneshot(request)
        .await
        .map_err(|_| "in-process API request failed")?;
    if response.status() != expected {
        return Err("in-process API returned unexpected status");
    }
    let bytes = to_bytes(response.into_body(), 65_536)
        .await
        .map_err(|_| "in-process API response exceeded the small-body cap")?;
    serde_json::from_slice(&bytes).map_err(|_| "in-process API response was invalid JSON")
}

struct CachedProbeEmbedding {
    vector: Vec<f64>,
}

impl EmbeddingSource for CachedProbeEmbedding {
    fn name(&self) -> &str {
        MODEL
    }

    fn model_version(&self) -> &str {
        PROFILE_VERSION
    }

    fn embed<'a>(&'a self, _text: &'a str) -> Pending<'a, Option<Vec<f64>>> {
        let vector = self.vector.clone();
        Box::pin(async move { Some(vector) })
    }
}
