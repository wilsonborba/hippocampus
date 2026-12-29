use crate::presentation::validation::{ApiJson, ApiQuery};
use crate::{
    dal::{local::store::Table, remote::documents::Documents},
    domain::{
        models::{api::*, error::Error},
        services::memories::{Filters, MemoryService, projection},
    },
};
use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Clone)]
pub struct AppState {
    pub embedding: Arc<dyn crate::domain::models::embedding::EmbeddingSource>,
    pub filestore: Arc<dyn crate::domain::models::files::FileStore>,
    pub service: MemoryService,
    pub documents: Documents,
    pub api_keys: Arc<BTreeMap<String, String>>,
}
fn data(value: Value) -> Json<Value> {
    Json(json!({"data":value,"pagination":null}))
}
fn out(value: Value, table: Table) -> Json<Value> {
    data(projection(&value, table))
}
fn outs(values: Vec<Value>, table: Table) -> Json<Value> {
    data(Value::Array(
        values.iter().map(|v| projection(v, table)).collect(),
    ))
}

pub fn router(state: AppState) -> Router {
    let private = Router::new()
        .route("/api/v1/search", post(search))
        .route("/api/v1/embed", post(embed))
        .route("/api/v1/memories/delete", post(delete_memories))
        .route("/api/v1/graph", get(scope_graph))
        .route("/api/v1/graph/nodes/{id}", get(node_context))
        .route("/api/v1/tags/search", get(search_tags))
        .route("/api/v1/entities/search", get(search_entities))
        .route("/api/v1/entities", get(list_personas).post(create_persona))
        .route("/api/v1/entities/match", post(match_personas))
        .route("/api/v1/persona-schemas", post(draft_persona_schema))
        .route("/api/v1/persona-schemas/{name}", get(latest_persona_schema))
        .route(
            "/api/v1/persona-schemas/{name}/versions/{version}",
            get(read_persona_schema),
        )
        .route(
            "/api/v1/persona-schemas/{name}/versions/{version}/publish",
            post(publish_persona_schema),
        )
        .route("/api/v1/consolidation", post(consolidate))
        .route("/api/v1/files", post(upload_file))
        .route(
            "/api/v1/resources/{id}/content",
            get(download_file).on(axum::routing::MethodFilter::HEAD, wrong_method),
        )
        .route(
            "/api/v1/memories",
            get(list)
                .post(create)
                .on(axum::routing::MethodFilter::HEAD, wrong_method),
        )
        .route(
            "/api/v1/memories/{id}",
            get(read)
                .on(axum::routing::MethodFilter::HEAD, wrong_method)
                .patch(update),
        )
        .route("/api/v1/memories/{id}/tags", post(tag))
        .route(
            "/api/v1/memories/{id}/tags/{tag}",
            axum::routing::delete(untag),
        )
        .route("/api/v1/memories/{id}/entities", post(entity))
        .route("/api/v1/memories/{id}/resources", post(resource_link))
        .route("/api/v1/memories/{id}/relationships", post(relationship))
        .route(
            "/api/v1/memories/{id}/neighbors",
            get(neighbors).on(axum::routing::MethodFilter::HEAD, wrong_method),
        )
        .route("/api/v1/memories/{id}/reinforce", post(reinforce))
        .route("/api/v1/memories/{id}/supersede", post(supersede))
        .route("/api/v1/memories/{id}/correct", post(correct))
        .route("/api/v1/memories/{id}/archive", post(archive))
        .route("/api/v1/memories/{id}/forget", post(forget))
        .route("/api/v1/memories/{id}/restore", post(restore))
        .route(
            "/api/v1/memories/{id}/events",
            get(events).on(axum::routing::MethodFilter::HEAD, wrong_method),
        )
        .route(
            "/api/v1/memories/{id}/document",
            get(document).on(axum::routing::MethodFilter::HEAD, wrong_method),
        )
        .route(
            "/api/v1/memories/{id}/graph",
            get(graph).on(axum::routing::MethodFilter::HEAD, wrong_method),
        )
        .route("/api/v1/resources", post(register_resource))
        .route(
            "/api/v1/resources/{id}",
            get(read_resource).on(axum::routing::MethodFilter::HEAD, wrong_method),
        )
        .route(
            "/api/v1/entities/{id}",
            get(read_entity)
                .patch(update_persona)
                .delete(delete_persona)
                .on(axum::routing::MethodFilter::HEAD, wrong_method),
        )
        .route_layer(middleware::from_fn_with_state(state.clone(), auth));
    Router::new()
        .route(
            "/docs",
            get(scalar_docs).on(axum::routing::MethodFilter::HEAD, wrong_method),
        )
        .route(
            "/docs/scalar",
            get(scalar_docs).on(axum::routing::MethodFilter::HEAD, wrong_method),
        )
        .route("/openapi.json", get(openapi))
        .route(
            "/health",
            get(|| async { Json(json!({"status":"ok"})) })
                .on(axum::routing::MethodFilter::HEAD, wrong_method),
        )
        .route(
            "/ready",
            get(ready).on(axum::routing::MethodFilter::HEAD, wrong_method),
        )
        .merge(private)
        .layer(axum::extract::DefaultBodyLimit::disable())
        .fallback(not_found)
        .method_not_allowed_fallback(wrong_method)
        .layer(middleware::from_fn(cors))
        .with_state(state)
}
async fn auth(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, Error> {
    if !state.api_keys.is_empty() {
        let header = request
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|s| s.to_str().ok());
        let Some(header) = header.filter(|s| s.to_lowercase().starts_with("bearer ")) else {
            return Err(Error::new(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "missing or malformed Authorization header",
            ));
        };
        let token = header.split_once(' ').expect("bearer prefix").1.trim();
        if !state
            .api_keys
            .values()
            .any(|key| constant_time_equal(key.as_bytes(), token.as_bytes()))
        {
            return Err(Error::new(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "invalid API key",
            ));
        }
    }
    Ok(next.run(request).await)
}
fn constant_time_equal(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        diff |= (a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0)) as usize;
    }
    diff == 0
}
pub async fn ready(State(s): State<AppState>) -> Json<Value> {
    let pg = s.service.store.available().await;
    let couch = if std::env::var("HIPPOCAMPUS_COUCHDB_URL").is_ok_and(|v| !v.is_empty()) {
        if s.documents.available().await {
            "ok"
        } else {
            "degraded"
        }
    } else {
        "unconfigured"
    };
    Json(
        json!({"status":if pg{"ready"}else{"not_ready"},"dependencies":{"postgresql":if pg{"ok"}else{"unavailable"},"couchdb":couch,"filestore":if std::env::var("HIPPOCAMPUS_FILESTORE_URL").is_ok_and(|v| !v.is_empty()){"ok"}else{"unconfigured"},"embedding_provider":if s.embedding.name()=="none"{"none"}else{"ollama"}}}),
    )
}
async fn create(
    State(s): State<AppState>,
    ApiJson(body): ApiJson<MemoryCreateRequest>,
) -> Result<impl IntoResponse, Error> {
    Ok((
        StatusCode::CREATED,
        out(s.service.create(body).await?, Table::Memory),
    ))
}
async fn list(State(s): State<AppState>, ApiQuery(f): ApiQuery) -> Result<Json<Value>, Error> {
    Ok(outs(s.service.list(&f).await?, Table::Memory))
}
async fn embed(
    State(s): State<AppState>,
    ApiJson(body): ApiJson<EmbedRequest>,
) -> Result<Json<Value>, Error> {
    if body.texts.is_empty() || body.texts.len() > 128 {
        return Err(Error::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_embed_batch",
            "texts must contain between 1 and 128 non-empty items",
        ));
    }
    let mode = body
        .mode
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .unwrap_or("query");
    if mode != "query" && mode != "document" {
        return Err(Error::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_embed_mode",
            "mode must be 'query' or 'document'",
        ));
    }
    let mut cleaned = Vec::with_capacity(body.texts.len());
    for text in &body.texts {
        let trimmed = text.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 4096 {
            return Err(Error::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_embed_text",
                "each text must be between 1 and 4096 characters",
            ));
        }
        cleaned.push(trimmed.to_owned());
    }
    if s.embedding.name() == "none" {
        return Err(Error::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "embedding_unavailable",
            "Embedding provider is not configured",
        ));
    }
    let mut embeddings = Vec::with_capacity(cleaned.len());
    let mut dimensions = 0usize;
    for text in cleaned {
        let vector = if mode == "document" {
            let mem = crate::domain::models::embedding::EmbeddingMemory {
                id: String::new(),
                title: None,
                summary: None,
                content: Some(text),
                current_hash: None,
            };
            s.embedding.embed_document(&mem).await
        } else {
            s.embedding.embed_query(&text).await
        };
        let Some(vec) = vector.filter(|v| !v.is_empty()) else {
            return Err(Error::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "embedding_unavailable",
                "Embedding provider could not compute vectors",
            ));
        };
        if dimensions == 0 {
            dimensions = vec.len();
        }
        embeddings.push(vec);
    }
    Ok(data(json!({
        "model": s.embedding.name(),
        "model_version": s.embedding.model_version(),
        "dimensions": dimensions,
        "embeddings": embeddings,
    })))
}
async fn read(
    State(s): State<AppState>,
    Path(id): Path<String>,
    ApiQuery(f): ApiQuery,
) -> Result<Json<Value>, Error> {
    Ok(out(s.service.get(&id, &f, true).await?, Table::Memory))
}
async fn update(
    State(s): State<AppState>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<MemoryUpdateRequest>,
) -> Result<Json<Value>, Error> {
    Ok(out(s.service.update(&id, body).await?, Table::Memory))
}
async fn tag(
    State(s): State<AppState>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<TagRequest>,
) -> Result<Json<Value>, Error> {
    Ok(outs(s.service.tag(&id, body).await?, Table::Tag))
}
async fn untag(
    State(s): State<AppState>,
    Path((id, tag)): Path<(String, String)>,
) -> Result<StatusCode, Error> {
    s.service.untag(&id, &tag).await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn entity(
    State(s): State<AppState>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<EntityAssociateRequest>,
) -> Result<Json<Value>, Error> {
    Ok(out(
        s.service.associate_entity(&id, body, None).await?,
        Table::Entity,
    ))
}
async fn resource_link(
    State(s): State<AppState>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<ResourceLinkRequest>,
) -> Result<Json<Value>, Error> {
    Ok(out(
        s.service.associate_resource(&id, body).await?,
        Table::Resource,
    ))
}
async fn relationship(
    State(s): State<AppState>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<RelationshipCreateRequest>,
) -> Result<impl IntoResponse, Error> {
    Ok((
        StatusCode::CREATED,
        out(
            s.service.relationship(&id, body, true).await?,
            Table::Relationship,
        ),
    ))
}
async fn neighbors(
    State(s): State<AppState>,
    Path(id): Path<String>,
    ApiQuery(f): ApiQuery,
) -> Result<Json<Value>, Error> {
    let depth = f.get("depth").and_then(|s| s.parse().ok()).unwrap_or(1);
    Ok(outs(
        s.service
            .neighbors(&id, f.get("relation_type").map(String::as_str), depth)
            .await?,
        Table::Relationship,
    ))
}
async fn reinforce(
    State(s): State<AppState>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<ReinforceRequest>,
) -> Result<Json<Value>, Error> {
    Ok(out(s.service.reinforce(&id, body).await?, Table::Memory))
}
async fn supersede(
    State(s): State<AppState>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<SupersedeRequest>,
) -> Result<Json<Value>, Error> {
    s.service.replace(&id, &body.new_memory_id, false).await?;
    Ok(data(json!({"memory_id":id,"status":"superseded"})))
}
async fn correct(
    State(s): State<AppState>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<CorrectRequest>,
) -> Result<Json<Value>, Error> {
    s.service.replace(&id, &body.new_memory_id, true).await?;
    Ok(data(json!({"memory_id":id,"status":"superseded"})))
}
async fn archive(State(s): State<AppState>, Path(id): Path<String>) -> Result<Json<Value>, Error> {
    s.service
        .status(&id, "archived", json!({}), &Filters::new())
        .await?;
    Ok(data(json!({"memory_id":id,"status":"archived"})))
}
async fn forget(
    State(s): State<AppState>,
    Path(id): Path<String>,
    ApiQuery(f): ApiQuery,
    ApiJson(body): ApiJson<ForgetRequest>,
) -> Result<Json<Value>, Error> {
    s.service
        .status(&id, "forgotten", json!({"reason":body.reason}), &f)
        .await?;
    Ok(data(json!({"memory_id":id,"status":"forgotten"})))
}
async fn restore(State(s): State<AppState>, Path(id): Path<String>) -> Result<Json<Value>, Error> {
    Ok(out(
        s.service
            .status(&id, "active", json!({}), &Filters::new())
            .await?,
        Table::Memory,
    ))
}
async fn events(State(s): State<AppState>, Path(id): Path<String>) -> Result<Json<Value>, Error> {
    s.service.get(&id, &Filters::new(), false).await?;
    Ok(outs(s.service.store.events(&id).await?, Table::Event))
}
async fn document(State(s): State<AppState>, Path(id): Path<String>) -> Result<Json<Value>, Error> {
    s.service.get(&id, &Filters::new(), false).await?;
    Ok(data(s.documents.get(&id).await.unwrap_or(Value::Null)))
}
async fn register_resource(
    State(s): State<AppState>,
    ApiJson(body): ApiJson<ResourceRegisterRequest>,
) -> Result<impl IntoResponse, Error> {
    Ok((
        StatusCode::CREATED,
        out(s.service.register_resource(body).await?, Table::Resource),
    ))
}
async fn read_resource(
    State(s): State<AppState>,
    Path(id): Path<String>,
    ApiQuery(mut scope): ApiQuery,
) -> Result<Json<Value>, Error> {
    if let Some(workspace) = scope.get_mut("workspace_id") {
        *workspace = crate::domain::services::memories::normalize(workspace);
    }
    if ["workspace_id", "app_id", "user_id"]
        .iter()
        .any(|key| scope.contains_key(*key))
        && !s.service.store.resource_in_scope(&id, &scope).await?
    {
        return Err(Error::not_found("resource", &id));
    }
    Ok(out(
        s.service
            .store
            .get(Table::Resource, &id)
            .await?
            .ok_or_else(|| Error::not_found("resource", &id))?,
        Table::Resource,
    ))
}
async fn read_entity(
    State(s): State<AppState>,
    Path(id): Path<String>,
    ApiQuery(f): ApiQuery,
) -> Result<Json<Value>, Error> {
    let entity = s
        .service
        .store
        .get(Table::Entity, &id)
        .await?
        .ok_or_else(|| Error::not_found("entity", &id))?;
    let persona = matches!(entity["entity_type"].as_str(), Some("person" | "bot"));
    if persona || f.contains_key("workspace_id") {
        let scope = persona_scope(&f)?;
        let user_matches = match &scope.user_id {
            crate::domain::models::scope::UserFilter::Any => true,
            crate::domain::models::scope::UserFilter::AppOnly => {
                entity["user_id"].as_str().is_none_or(str::is_empty)
            }
            crate::domain::models::scope::UserFilter::User(user) => entity["user_id"] == *user,
        };
        if entity["workspace_id"]
            != crate::domain::services::memories::normalize(&scope.workspace_id)
            || scope
                .app_id
                .as_ref()
                .is_some_and(|app| entity["app_id"] != *app)
            || !user_matches
        {
            return Err(Error::not_found("entity", &id));
        }
        if persona {
            return Ok(data(
                crate::domain::services::personas::get(&s.service.store, &s.documents, &id, scope)
                    .await?,
            ));
        }
    }
    Ok(out(entity, Table::Entity))
}

async fn graph(
    State(s): State<AppState>,
    Path(id): Path<String>,
    ApiQuery(f): ApiQuery,
) -> Result<Response, Error> {
    let graph = s.service.graph(&id, &f).await?;
    crate::presentation::graph::render(graph, f.get("format").map(String::as_str).unwrap_or("json"))
        .await
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(json!({"error":{"code":self.name,"message":self.message,"details":self.details}})),
        )
            .into_response()
    }
}

async fn not_found() -> Response {
    (StatusCode::NOT_FOUND, Json(json!({"detail":"Not Found"}))).into_response()
}
async fn wrong_method() -> Response {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        Json(json!({"detail":"Method Not Allowed"})),
    )
        .into_response()
}
async fn cors(request: Request, next: Next) -> Response {
    let config = crate::core::config::Config::default();
    let wildcard = config.cors_allow_origins.iter().any(|x| x == "*");
    let origin = request.headers().get("origin").cloned().filter(|o| {
        wildcard
            || o.to_str()
                .is_ok_and(|o| config.cors_allow_origins.iter().any(|x| x == o))
    });
    if let Some(preflight_origin) = origin.clone()
        && request.method() == axum::http::Method::OPTIONS
        && request
            .headers()
            .contains_key("access-control-request-method")
    {
        let method = request
            .headers()
            .get("access-control-request-method")
            .unwrap()
            .to_str()
            .unwrap_or("");
        let allowed =
            ["DELETE", "GET", "HEAD", "OPTIONS", "PATCH", "POST", "PUT"].contains(&method);
        let mut response = (
            if allowed {
                StatusCode::OK
            } else {
                StatusCode::BAD_REQUEST
            },
            if allowed {
                "OK"
            } else {
                "Disallowed CORS method"
            },
        )
            .into_response();
        for (key, val) in [
            ("access-control-allow-origin", preflight_origin),
            (
                "access-control-allow-credentials",
                header::HeaderValue::from_static("true"),
            ),
            (
                "access-control-allow-methods",
                header::HeaderValue::from_static("DELETE, GET, HEAD, OPTIONS, PATCH, POST, PUT"),
            ),
            (
                "access-control-max-age",
                header::HeaderValue::from_str(&config.cors_max_age_seconds.to_string())
                    .expect("max age"),
            ),
            ("vary", header::HeaderValue::from_static("Origin")),
        ] {
            response
                .headers_mut()
                .insert(header::HeaderName::from_static(key), val);
        }
        if let Some(headers) = request.headers().get("access-control-request-headers") {
            response.headers_mut().insert(
                header::HeaderName::from_static("access-control-allow-headers"),
                headers.clone(),
            );
        }
        return response;
    }
    let cookie = request.headers().contains_key(header::COOKIE);
    let mut response = next.run(request).await;
    if let Some(origin) = origin {
        response.headers_mut().insert(
            header::HeaderName::from_static("access-control-allow-origin"),
            if cookie {
                origin
            } else {
                header::HeaderValue::from_static("*")
            },
        );
        response.headers_mut().insert(
            header::HeaderName::from_static("access-control-allow-credentials"),
            header::HeaderValue::from_static("true"),
        );
        if cookie {
            response
                .headers_mut()
                .append(header::VARY, header::HeaderValue::from_static("Origin"));
        }
    }
    response
}

async fn consolidate(
    State(s): State<AppState>,
    ApiJson(body): ApiJson<ConsolidationRequest>,
) -> Result<Json<Value>, Error> {
    Ok(data(s.service.consolidate(body).await?))
}

async fn scalar_docs() -> axum::response::Html<&'static str> {
    axum::response::Html(include_str!("scalar.html"))
}
async fn openapi() -> Json<Value> {
    Json(serde_json::from_str(include_str!("openapi.json")).expect("OpenAPI contract"))
}

async fn upload_file(
    State(s): State<AppState>,
    multipart: Result<axum::extract::Multipart, axum::extract::multipart::MultipartRejection>,
) -> Result<impl IntoResponse, Error> {
    let mut multipart = multipart.map_err(|_| Error::invalid("A multipart form is required"))?;
    let mut fields = std::collections::BTreeMap::new();
    let mut file = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|_| Error::invalid("The multipart form is not valid"))?
    {
        let name = field.name().unwrap_or("").to_owned();
        if name == "file" {
            let filename = field.file_name().unwrap_or("upload.bin").to_owned();
            let content_type = field
                .content_type()
                .unwrap_or("application/octet-stream")
                .to_owned();
            file = Some((
                filename,
                content_type,
                field
                    .bytes()
                    .await
                    .map_err(|_| Error::invalid("The file body is not valid"))?
                    .to_vec(),
            ));
        } else {
            fields.insert(
                name,
                field
                    .text()
                    .await
                    .map_err(|_| Error::invalid("The multipart form is not valid"))?,
            );
        }
    }
    let required = |key: &str| {
        fields
            .get(key)
            .cloned()
            .ok_or_else(|| Error::invalid(format!("{key} is required")))
    };
    let (filename, content_type, bytes) = file.ok_or_else(|| Error::invalid("file is required"))?;
    let scope = crate::domain::models::scope::WriteScope {
        workspace_id: required("workspace_id")?,
        app_id: required("app_id")?,
        user_id: fields
            .get("user_uuid_id")
            .or_else(|| fields.get("user_id"))
            .cloned()
            .filter(|s| !s.is_empty()),
    };
    let upload = crate::domain::models::files::FileUpload {
        scope,
        filename,
        content_type,
        bytes,
        extracted_text: fields.get("extracted_text").cloned().unwrap_or_default(),
    };
    Ok((
        StatusCode::CREATED,
        data(json!(
            s.service.upload_file(upload, s.filestore.as_ref()).await?
        )),
    ))
}
async fn download_file(
    State(s): State<AppState>,
    Path(id): Path<String>,
    ApiQuery(scope): ApiQuery,
) -> Result<Response, Error> {
    let file = s
        .service
        .download_file(&id, &scope, s.filestore.as_ref())
        .await?;
    let encoded = file
        .filename
        .as_bytes()
        .iter()
        .map(|b| {
            if b.is_ascii_alphanumeric() || [b'.', b'_', b'-'].contains(b) {
                (*b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect::<String>();
    let mut response = axum::body::Body::from(file.bytes).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_str(&file.content_type)
            .map_err(|_| Error::invalid("The file content type is not valid"))?,
    );
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        header::HeaderValue::from_str(&format!("attachment; filename*=UTF-8''{encoded}"))
            .expect("encoded filename"),
    );
    Ok(response)
}

async fn search(
    State(state): State<AppState>,
    ApiJson(request): ApiJson<crate::domain::models::search::SearchRequest>,
) -> Result<Json<Value>, Error> {
    Ok(data(
        crate::domain::services::search::search(
            &state.service.store,
            state.embedding.as_ref(),
            request,
        )
        .await?,
    ))
}

async fn scope_graph(
    State(s): State<AppState>,
    ApiQuery(f): ApiQuery,
) -> Result<Json<Value>, Error> {
    Ok(data(
        crate::domain::services::scoped_graph::graph(&s.service.store, &f, None).await?,
    ))
}
async fn node_context(
    State(s): State<AppState>,
    Path(id): Path<String>,
    ApiQuery(f): ApiQuery,
) -> Result<Json<Value>, Error> {
    Ok(data(
        crate::domain::services::scoped_graph::graph(&s.service.store, &f, Some(&id)).await?,
    ))
}
async fn search_tags(
    State(s): State<AppState>,
    ApiQuery(f): ApiQuery,
) -> Result<Json<Value>, Error> {
    Ok(data(
        crate::domain::services::scoped_graph::names(&s.service.store, &f, Table::Tag).await?,
    ))
}
async fn search_entities(
    State(s): State<AppState>,
    ApiQuery(f): ApiQuery,
) -> Result<Json<Value>, Error> {
    Ok(data(
        crate::domain::services::scoped_graph::names(&s.service.store, &f, Table::Entity).await?,
    ))
}

async fn delete_memories(
    State(s): State<AppState>,
    ApiJson(request): ApiJson<crate::domain::models::deletion::DeleteRequest>,
) -> Result<Json<Value>, Error> {
    Ok(data(json!(
        crate::domain::services::deletion::delete(
            &s.service.store,
            s.filestore.as_ref(),
            &s.documents,
            request
        )
        .await?
    )))
}

fn persona_scope(
    f: &crate::domain::services::memories::Filters,
) -> Result<crate::domain::models::scope::ReadScope, Error> {
    serde_json::from_value(serde_json::to_value(f).expect("query values"))
        .map_err(|_| Error::invalid("workspace_id is required"))
}
async fn list_personas(
    State(s): State<AppState>,
    ApiQuery(f): ApiQuery,
) -> Result<Json<Value>, Error> {
    let mut values =
        crate::domain::services::personas::list(&s.service.store, &s.documents, persona_scope(&f)?)
            .await?;
    if let Some(q) = f.get("q") {
        values.retain(|v| {
            v["canonical_name"]
                .as_str()
                .unwrap()
                .to_lowercase()
                .contains(&q.to_lowercase())
        });
    }
    if let Some(kind) = f.get("type") {
        values.retain(|v| v["entity_type"] == *kind);
    }
    Ok(data(json!(values)))
}
async fn create_persona(
    State(s): State<AppState>,
    ApiJson(r): ApiJson<crate::domain::models::personas::PersonaCreate>,
) -> Result<(StatusCode, Json<Value>), Error> {
    Ok((
        StatusCode::CREATED,
        data(crate::domain::services::personas::create(&s.service.store, &s.documents, r).await?),
    ))
}
async fn update_persona(
    State(s): State<AppState>,
    Path(id): Path<String>,
    ApiJson(r): ApiJson<crate::domain::models::personas::PersonaUpdate>,
) -> Result<Json<Value>, Error> {
    Ok(data(
        crate::domain::services::personas::update(&s.service.store, &s.documents, &id, r).await?,
    ))
}
async fn match_personas(
    State(s): State<AppState>,
    ApiJson(r): ApiJson<crate::domain::models::personas::PersonaMatch>,
) -> Result<Json<Value>, Error> {
    Ok(data(json!(
        crate::domain::services::personas::matches(&s.service.store, &s.documents, r).await?
    )))
}

async fn delete_persona(
    State(s): State<AppState>,
    Path(id): Path<String>,
    ApiQuery(f): ApiQuery,
) -> Result<Json<Value>, Error> {
    let scope = serde_json::from_value(serde_json::to_value(f).expect("query values"))
        .map_err(|_| Error::invalid("workspace_id and app_id are required"))?;
    crate::domain::services::personas::delete(&s.service.store, &s.documents, &id, scope).await?;
    Ok(data(Value::Null))
}
async fn draft_persona_schema(
    State(s): State<AppState>,
    ApiJson(r): ApiJson<crate::domain::models::persona_schema::SchemaDraft>,
) -> Result<(StatusCode, Json<Value>), Error> {
    Ok((
        StatusCode::CREATED,
        data(json!(
            crate::domain::services::persona_schemas::draft(&s.service.store, r).await?
        )),
    ))
}
async fn latest_persona_schema(
    State(s): State<AppState>,
    Path(name): Path<String>,
) -> Result<Json<Value>, Error> {
    Ok(data(json!(s.service.store.schema(&name, None).await?)))
}
fn schema_version(s: &str) -> Result<i64, Error> {
    s.parse::<i64>()
        .ok()
        .filter(|v| *v > 0)
        .ok_or_else(|| Error::invalid("Schema version must be positive"))
}
async fn read_persona_schema(
    State(s): State<AppState>,
    Path((name, version)): Path<(String, String)>,
) -> Result<Json<Value>, Error> {
    Ok(data(json!(
        s.service
            .store
            .schema(&name, Some(schema_version(&version)?))
            .await?
    )))
}
async fn publish_persona_schema(
    State(s): State<AppState>,
    Path((name, version)): Path<(String, String)>,
) -> Result<Json<Value>, Error> {
    Ok(data(json!(
        s.service
            .store
            .publish_schema(&name, schema_version(&version)?)
            .await?
    )))
}
