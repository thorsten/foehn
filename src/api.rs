//! REST API.

use std::sync::Arc;

use axum::extract::{Path, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value as Json_, json};

use crate::codec::EncodeError;
use crate::device::{DeviceError, DeviceHandle};
use crate::frame;
use crate::link::LinkError;
use crate::registers::Model;
use crate::store::Store;

#[derive(Clone)]
pub struct AppState {
    pub device: DeviceHandle,
    pub store: Arc<Store>,
    pub model: Arc<Model>,
    pub token: Option<String>,
    pub read_only: bool,
}

pub fn router(state: AppState) -> Router {
    // Everything that puts a telegram on the wire needs the token (when one is set).
    let wire = Router::new()
        .route("/api/v1/registers/{name}", put(set))
        .route("/api/v1/registers/{name}/refresh", post(refresh))
        .route("/api/v1/raw/{address}", get(raw))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_token));
    Router::new()
        .route("/", get(index))
        .route("/api/v1/health", get(health))
        .route("/api/v1/registers", get(registers))
        .route("/api/v1/registers/{name}", get(register))
        .route("/api/v1/readings", get(readings))
        .route("/api/v1/readings/{key}", get(reading))
        .merge(wire)
        .with_state(state)
}

/// Compares without stopping at the first difference, so timing tells nothing.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn require_token(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if let Some(token) = &state.token {
        let given = request
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "));
        if !given.is_some_and(|given| same(given.as_bytes(), token.as_bytes())) {
            return Err(ApiError(
                StatusCode::UNAUTHORIZED,
                "missing or wrong bearer token".into(),
            ));
        }
    }
    Ok(next.run(request).await)
}

pub struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl From<DeviceError> for ApiError {
    fn from(e: DeviceError) -> Self {
        let status = match &e {
            DeviceError::UnknownRegister(_) => StatusCode::NOT_FOUND,
            DeviceError::ReadOnly => StatusCode::FORBIDDEN,
            DeviceError::NotConnected => StatusCode::SERVICE_UNAVAILABLE,
            DeviceError::Encode(EncodeError::NotWritable(_)) => StatusCode::METHOD_NOT_ALLOWED,
            DeviceError::Encode(_) => StatusCode::BAD_REQUEST,
            DeviceError::Link(LinkError::Frame(f)) if f.is_unsupported() => StatusCode::NOT_FOUND,
            DeviceError::Link(_) | DeviceError::Mismatch(_) => StatusCode::BAD_GATEWAY,
        };
        Self(status, e.to_string())
    }
}

type ApiResult = Result<Json<Json_>, ApiError>;

fn not_found(what: &str, name: &str) -> ApiError {
    ApiError(StatusCode::NOT_FOUND, format!("unknown {what} '{name}'"))
}

async fn index() -> Json<Json_> {
    Json(json!({
        "name": "foehn",
        "version": env!("CARGO_PKG_VERSION"),
        "endpoints": [
            "GET /api/v1/health",
            "GET /api/v1/registers",
            "GET /api/v1/registers/{name}",
            "PUT /api/v1/registers/{name}  {\"value\": ...}",
            "POST /api/v1/registers/{name}/refresh",
            "GET /api/v1/readings[?register=name]",
            "GET /api/v1/readings/{key}",
            "GET /api/v1/raw/{address}",
        ],
    }))
}

async fn health(State(state): State<AppState>) -> Response {
    let link = state.store.status();
    let code = if link.connected {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    let body = json!({
        "status": if link.connected { "ok" } else { "disconnected" },
        "version": env!("CARGO_PKG_VERSION"),
        "firmware": state.model.firmware,
        "tables": state.model.source,
        "read_only": state.read_only,
        "readings": state.store.all().len(),
        "link": link,
    });
    (code, Json(body)).into_response()
}

fn describe(state: &AppState, register: &crate::registers::Register) -> Json_ {
    let mut value = serde_json::to_value(register).unwrap_or_default();
    let fields: Vec<Json_> = state
        .model
        .fields(register)
        .iter()
        .filter(|f| f.kind != crate::registers::FieldKind::Na)
        .map(|f| {
            json!({
                "name": f.name,
                "key": state.model.key(register, &f.name),
                "unit": state.model.unit(register, f),
            })
        })
        .collect();
    value["writable"] = json!(register.writable && !state.read_only);
    value["fields"] = json!(fields);
    value
}

async fn registers(State(state): State<AppState>) -> Json<Json_> {
    let list: Vec<Json_> = state
        .model
        .registers
        .values()
        .map(|r| describe(&state, r))
        .collect();
    Json(json!(list))
}

async fn register(State(state): State<AppState>, Path(name): Path<String>) -> ApiResult {
    let register = state
        .model
        .register(&name)
        .ok_or_else(|| not_found("register", &name))?;
    let mut value = describe(&state, register);
    value["readings"] = json!(state.store.of_register(&name));
    Ok(Json(value))
}

#[derive(Deserialize)]
struct ReadingsQuery {
    register: Option<String>,
}

async fn readings(
    State(state): State<AppState>,
    Query(query): Query<ReadingsQuery>,
) -> Json<Json_> {
    Json(match query.register {
        Some(register) => json!(state.store.of_register(&register)),
        None => json!(state.store.all()),
    })
}

async fn reading(State(state): State<AppState>, Path(key): Path<String>) -> ApiResult {
    state
        .store
        .get(&key)
        .map(|r| Json(json!(r)))
        .ok_or_else(|| not_found("reading", &key))
}

async fn refresh(State(state): State<AppState>, Path(name): Path<String>) -> ApiResult {
    Ok(Json(json!(state.device.refresh(&name).await?)))
}

async fn raw(State(state): State<AppState>, Path(address): Path<String>) -> ApiResult {
    let cmd = frame::parse_hex(&address)
        .filter(|cmd| cmd.len() <= 3)
        .ok_or_else(|| {
            ApiError(
                StatusCode::BAD_REQUEST,
                "address must be 1 to 3 bytes in hex, for example FB or 0A0112".into(),
            )
        })?;
    let answer = state.device.raw(cmd).await?;
    Ok(Json(
        json!({ "address": address.to_uppercase(), "answer": answer }),
    ))
}

#[derive(Deserialize)]
struct SetBody {
    value: Json_,
}

async fn set(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(body): Json<SetBody>,
) -> ApiResult {
    let value = match body.value {
        Json_::String(text) => text,
        Json_::Number(number) => number.to_string(),
        other => {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                format!("value must be a number or a string, got {other}"),
            ));
        }
    };
    Ok(Json(json!(state.device.set(&name, &value).await?)))
}
