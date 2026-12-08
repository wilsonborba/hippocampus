use chrono::{DateTime, Utc};
use hippocampus::{
    dal::remote::embeddings::DisabledEmbedding,
    domain::{
        models::{embedding::*, error::Error},
        tasks::embeddings::{content_hash, run},
    },
};
use std::collections::BTreeSet;
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};
struct MemoryCopy {
    rows: Mutex<Vec<EmbeddingMemory>>,
    batches: AtomicUsize,
    workspaces_seen: Mutex<Vec<Vec<String>>>,
    vectors: Mutex<BTreeSet<(String, String, String)>>,
}
impl EmbeddingStore for MemoryCopy {
    fn batch<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        workspaces: &'a [String],
        after: &'a str,
        limit: i64,
    ) -> Pending<'a, Result<Vec<EmbeddingMemory>, Error>> {
        Box::pin(async move {
            self.batches.fetch_add(1, Ordering::SeqCst);
            self.workspaces_seen
                .lock()
                .unwrap()
                .push(workspaces.to_vec());
            Ok(self
                .rows
                .lock()
                .unwrap()
                .iter()
                .filter(|m| m.id.as_str() > after)
                .take(limit as usize)
                .cloned()
                .collect())
        })
    }
    fn save<'a>(
        &'a self,
        id: &'a str,
        model: &'a str,
        model_version: &'a str,
        vector: &'a [f64],
        hash: &'a str,
        _: DateTime<Utc>,
    ) -> Pending<'a, Result<(), Error>> {
        Box::pin(async move {
            assert_eq!(vector.len(), 2);
            self.vectors.lock().unwrap().insert((
                id.to_owned(),
                model.to_owned(),
                model_version.to_owned(),
            ));
            self.rows
                .lock()
                .unwrap()
                .iter_mut()
                .find(|m| m.id == id)
                .unwrap()
                .current_hash = Some(hash.into());
            Ok(())
        })
    }
    fn delete<'a>(
        &'a self,
        id: &'a str,
        model: &'a str,
        model_version: &'a str,
    ) -> Pending<'a, Result<(), Error>> {
        Box::pin(async move {
            self.vectors.lock().unwrap().remove(&(
                id.to_owned(),
                model.to_owned(),
                model_version.to_owned(),
            ));
            if let Some(memory) = self.rows.lock().unwrap().iter_mut().find(|m| m.id == id) {
                memory.current_hash = None;
            }
            Ok(())
        })
    }
}
struct ModelDouble(AtomicUsize);
impl EmbeddingSource for ModelDouble {
    fn name(&self) -> &str {
        "fixture"
    }
    fn model_version(&self) -> &str {
        "fixture-profile-v1"
    }
    fn embed<'a>(&'a self, _: &'a str) -> Pending<'a, Option<Vec<f64>>> {
        Box::pin(async move {
            self.0.fetch_add(1, Ordering::SeqCst);
            Some(vec![1.0, 0.0])
        })
    }
}
fn copy() -> MemoryCopy {
    MemoryCopy {
        rows: Mutex::new(
            (0..500)
                .map(|i| EmbeddingMemory {
                    id: format!("{i:04}"),
                    title: Some(format!("Memory {i}")),
                    summary: None,
                    content: None,
                    current_hash: None,
                })
                .collect(),
        ),
        batches: AtomicUsize::new(0),
        workspaces_seen: Mutex::new(Vec::new()),
        vectors: Mutex::new(BTreeSet::new()),
    }
}
#[tokio::test]
async fn clearing_all_text_removes_the_current_profile_vector() {
    let store = copy();
    store.rows.lock().unwrap().truncate(1);
    let model = ModelDouble(AtomicUsize::new(0));
    let workspaces = vec!["asodya".to_owned()];
    let clock = Utc::now();

    let first = run(&store, &model, &workspaces, 1, clock).await.unwrap();
    assert_eq!(first.embedded, 1);
    let key = (
        "0000".to_owned(),
        "fixture".to_owned(),
        "fixture-profile-v1".to_owned(),
    );
    assert!(store.vectors.lock().unwrap().contains(&key));

    {
        let mut rows = store.rows.lock().unwrap();
        rows[0].title = Some(" \n".into());
        rows[0].summary = Some("\t".into());
        rows[0].content = Some("  ".into());
    }
    let second = run(&store, &model, &workspaces, 1, clock).await.unwrap();
    assert_eq!(second.processed, 1);
    assert_eq!(second.embedded, 0);
    assert_eq!(model.0.load(Ordering::SeqCst), 1);
    assert!(!store.vectors.lock().unwrap().contains(&key));
    assert!(store.rows.lock().unwrap()[0].current_hash.is_none());
}
#[tokio::test]
async fn all_500_memories_cross_batch_boundaries() {
    let store = copy();
    let model = ModelDouble(AtomicUsize::new(0));
    let clock = DateTime::parse_from_rfc3339("2030-01-01T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let workspaces = vec!["asodya".to_owned(), "cortex".to_owned()];
    let report = run(&store, &model, &workspaces, 50, clock).await.unwrap();
    assert_eq!(report.processed, 500);
    assert_eq!(report.embedded, 500);
    assert_eq!(store.batches.load(Ordering::SeqCst), 11);
    assert_eq!(model.0.load(Ordering::SeqCst), 500);
    assert!(
        store
            .rows
            .lock()
            .unwrap()
            .iter()
            .all(|m| m.current_hash.is_some())
    );
    let repeat = run(&store, &model, &workspaces, 50, clock).await.unwrap();
    assert_eq!(repeat.embedded, 0);
    assert_eq!(model.0.load(Ordering::SeqCst), 500);
    store.rows.lock().unwrap()[0].title = Some("Changed old memory".into());
    assert_eq!(
        run(&store, &model, &workspaces, 50, clock)
            .await
            .unwrap()
            .embedded,
        1
    );
    assert!(
        store
            .workspaces_seen
            .lock()
            .unwrap()
            .iter()
            .all(|scopes| scopes == &workspaces)
    );
}
#[tokio::test]
async fn disabled_model_has_no_storage_or_network_work() {
    let store = copy();
    let report = run(&store, &DisabledEmbedding, &[], 50, Utc::now())
        .await
        .unwrap();
    assert_eq!(report.processed, 0);
    assert_eq!(report.embedded, 0);
    assert_eq!(store.batches.load(Ordering::SeqCst), 0);
    assert_eq!(
        hippocampus::dal::remote::embeddings::configured(&Default::default()).name(),
        "none"
    );
    assert_eq!(
        content_hash("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}
#[tokio::test]
async fn enabled_embedding_index_requires_an_explicit_workspace_allowlist() {
    let store = copy();
    let model = ModelDouble(AtomicUsize::new(0));
    let error = run(&store, &model, &[], 50, Utc::now()).await.unwrap_err();
    assert!(
        error
            .message
            .contains("HIPPOCAMPUS_EMBEDDING_INDEX_WORKSPACES")
    );
    assert_eq!(store.batches.load(Ordering::SeqCst), 0);
    assert_eq!(model.0.load(Ordering::SeqCst), 0);
}
struct DatabaseScopeEmbedding;
impl EmbeddingSource for DatabaseScopeEmbedding {
    fn name(&self) -> &str {
        "fixture-scope"
    }
    fn model_version(&self) -> &str {
        "fixture-scope-v1"
    }
    fn embed<'a>(&'a self, _: &'a str) -> Pending<'a, Option<Vec<f64>>> {
        Box::pin(async {
            let mut vector = vec![0.0; EMBEDDING_VECTOR_DIMENSIONS];
            vector[0] = 1.0;
            Some(vector)
        })
    }
}

#[tokio::test]
#[ignore = "Root-only: requires an explicitly admitted, empty disposable smoke database"]
async fn postgres_embedding_batch_filters_workspace_and_pages_at_one() {
    use hippocampus::{
        dal::local::{store::Store, test_database},
        domain::{models::api::MemoryCreateRequest, services::memories::MemoryService},
    };
    use serde_json::json;

    let database = std::env::var("HIPPOCAMPUS_TEST_DATABASE_NAME").unwrap();
    let role = std::env::var("HIPPOCAMPUS_TEST_DATABASE_ROLE").unwrap();
    let db_token = database.strip_prefix("hippocampus_smoke_").unwrap();
    let role_token = role.strip_prefix("hippocampus_smoke_").unwrap();
    assert!(!db_token.is_empty() && db_token == role_token);

    // No dotenv load: Root's admitted disposable target supplies this tuple.
    let pool = test_database::connect().await.unwrap();
    let existing: i64 = sqlx::query_scalar("SELECT count(*)::bigint FROM memory")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(existing, 0, "refusing a non-empty disposable database");
    let store = Store { pool: pool.clone() };
    let service = MemoryService {
        store: store.clone(),
    };
    let mut ids = Vec::new();
    for (workspace, title) in [
        ("asodya", "allowed page one"),
        ("asodya", "allowed page two"),
        ("work", "excluded workspace"),
    ] {
        let request: MemoryCreateRequest = serde_json::from_value(json!({
            "app_id": "fixture-scope",
            "workspace_id": workspace,
            "title": title,
            "content": "synthetic scope filter fixture"
        }))
        .unwrap();
        let created = service.create(request).await.unwrap();
        ids.push(created["id"].as_str().unwrap().to_owned());
    }

    let model = DatabaseScopeEmbedding;
    let allowlist = vec!["asodya".to_owned()];
    let report = run(&store, &model, &allowlist, 1, Utc::now())
        .await
        .unwrap();
    assert_eq!(report.processed, 2);
    assert_eq!(report.embedded, 2);
    let (allowed_count, excluded_count): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE m.workspace_id='asodya'), \
         count(*) FILTER (WHERE m.workspace_id='work') \
         FROM memory_embedding e JOIN memory m ON m.id=e.memory_id \
         WHERE m.id=ANY($1::text[]) AND e.model=$2 AND e.model_version=$3",
    )
    .bind(&ids)
    .bind(model.name())
    .bind(model.model_version())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(allowed_count, 2);
    assert_eq!(excluded_count, 0);
}

#[tokio::test]
#[ignore = "requires hippocampus_v2_test"]
async fn postgres_vector_and_model_off_word_search() {
    use hippocampus::{
        dal::local::{store::Store, test_database},
        domain::{
            models::api::MemoryCreateRequest,
            services::memories::{Filters, MemoryService},
        },
    };
    use serde_json::json;
    dotenvy::dotenv().ok();
    let pool = test_database::connect().await.unwrap();
    let store = Store { pool: pool.clone() };
    let service = MemoryService {
        store: store.clone(),
    };
    let workspace = format!("embedding-{}", uuid::Uuid::new_v4().simple());
    let request: MemoryCreateRequest = serde_json::from_value(
        json!({"app_id":"fixture","workspace_id":workspace,"title":"needle"}),
    )
    .unwrap();
    let m = service.create(request).await.unwrap();
    let id = m["id"].as_str().unwrap();
    assert_eq!(
        service
            .list(&Filters::from([
                ("workspace_id".into(), workspace),
                ("text".into(), "needle".into())
            ]))
            .await
            .unwrap()
            .len(),
        1
    );
    let clock = DateTime::parse_from_rfc3339("2030-01-01T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let mut first_vector = vec![0.0; 768];
    first_vector[0] = 1.0;
    store
        .save(
            id,
            "fixture",
            "fixture-profile-v1",
            &first_vector,
            "first",
            clock,
        )
        .await
        .unwrap();
    let mut second_vector = vec![0.0; 768];
    second_vector[1] = 1.0;
    store
        .save(
            id,
            "fixture",
            "fixture-profile-v1",
            &second_vector,
            "second",
            clock,
        )
        .await
        .unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_embedding WHERE memory_id=$1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
    let (dimensions, source_hash, vector_text): (i32, String, String) = sqlx::query_as(
        "SELECT dimensions,source_text_hash,embedding::text FROM memory_embedding WHERE memory_id=$1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(dimensions, 768);
    assert_eq!(source_hash, "second");
    let stored_vector: Vec<f64> = serde_json::from_str(&vector_text).unwrap();
    assert_eq!(stored_vector, second_vector);
    sqlx::query("DELETE FROM memory_embedding WHERE memory_id=$1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM memory_event WHERE memory_id=$1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM memory WHERE id=$1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
}
