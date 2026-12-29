use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use hippocampus::{
    dal::{local::store::Store, remote::documents::Documents},
    domain::services::memories::MemoryService,
    presentation::api::{AppState, router},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};
use tower::ServiceExt;
#[tokio::test]
async fn optional_bearer_contract() {
    // A lazy pool proves rejected calls never use PostgreSQL.
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://localhost/hippocampus_v2_test")
        .unwrap();
    let state = AppState {
        embedding: hippocampus::dal::remote::embeddings::configured(&Default::default()),
        filestore: std::sync::Arc::new(hippocampus::dal::remote::files::FsmClient::default()),
        service: MemoryService {
            store: Store { pool },
        },
        documents: Documents::default(),
        api_keys: Arc::new(BTreeMap::from([("fixture".into(), "fixture-only".into())])),
    };
    for header in [None, Some("Basic fixture-only"), Some("Bearer wrong")] {
        let mut request = Request::builder().uri("/api/v1/memories");
        if let Some(header) = header {
            request = request.header("authorization", header);
        }
        let response = router(state.clone())
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let value: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(value["error"]["code"], "unauthorized");
        assert_eq!(value["error"]["details"], json!({}));
    }
    let response = router(state)
        .oneshot(
            Request::builder()
                .uri("/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

struct StubEmbedder;
impl hippocampus::domain::models::embedding::EmbeddingSource for StubEmbedder {
    fn name(&self) -> &str {
        "stub-embed-v1"
    }
    fn model_version(&self) -> &str {
        "stub-digest"
    }
    fn embed<'a>(
        &'a self,
        text: &'a str,
    ) -> hippocampus::domain::models::embedding::Pending<'a, Option<Vec<f64>>> {
        let len = text.len() as f64;
        Box::pin(async move { Some(vec![len, 1.0, 0.5]) })
    }
}

#[tokio::test]
async fn stateless_embed_endpoint_contract() {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://localhost/hippocampus_v2_test")
        .unwrap();
    let state = AppState {
        embedding: Arc::new(StubEmbedder),
        filestore: Arc::new(hippocampus::dal::remote::files::FsmClient::default()),
        service: MemoryService {
            store: Store { pool: pool.clone() },
        },
        documents: Documents::default(),
        api_keys: Arc::new(BTreeMap::new()),
    };

    // Valid query batch
    let resp = router(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/embed")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"texts": ["Pay rent", "Review PR"], "mode": "query"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&to_bytes(resp.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(body["data"]["model"], "stub-embed-v1");
    assert_eq!(body["data"]["dimensions"], 3);
    assert_eq!(body["data"]["embeddings"].as_array().unwrap().len(), 2);

    // Invalid mode -> 422
    let bad = router(state)
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/embed")
                .header("content-type", "application/json")
                .body(Body::from(json!({"texts": ["ok"], "mode": "bogus"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // Disabled provider -> 503
    let disabled_state = AppState {
        embedding: hippocampus::dal::remote::embeddings::configured(&Default::default()),
        filestore: Arc::new(hippocampus::dal::remote::files::FsmClient::default()),
        service: MemoryService {
            store: Store { pool },
        },
        documents: Documents::default(),
        api_keys: Arc::new(BTreeMap::new()),
    };
    let unavail = router(disabled_state)
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/embed")
                .header("content-type", "application/json")
                .body(Body::from(json!({"texts": ["Pay rent"]}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unavail.status(), StatusCode::SERVICE_UNAVAILABLE);
}
