use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};

use crate::http::connect::{guard, not_found};
use crate::http::templates::broadcast_template_updated;
use crate::http::{internal, with_db};
use crate::sharing::{self, PublishOutcome};
use crate::state::AppState;

fn refused(status: StatusCode, code: &str) -> (StatusCode, Json<Value>) {
    (status, Json(json!({ "error": code })))
}

/// Publie un modèle du coffre sous son code de partage : les abonnés connectés le reçoivent
/// tout de suite, les autres au lancement suivant du plugin.
async fn publish(
    State(state): State<AppState>,
    Path((identifier, doc_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    let account = match guard(&state, &headers, &identifier).await {
        Ok(a) => a,
        Err(e) => return e,
    };
    let outcome = with_db(&state, move |conn| {
        sharing::publish(conn, &account.id, &doc_id)
    })
    .await;
    match outcome {
        Some(Ok(PublishOutcome::Published {
            code,
            version,
            name,
        })) => {
            tracing::info!("Modèle {} publié depuis Connect (v{})", code, version);
            broadcast_template_updated(&state, &code, version, &name);
            (
                StatusCode::OK,
                Json(json!({ "code": code, "version": version })),
            )
        }
        Some(Ok(PublishOutcome::NotFound)) => not_found(),
        Some(Ok(PublishOutcome::NotShared)) => refused(StatusCode::CONFLICT, "template_not_shared"),
        Some(Ok(PublishOutcome::NotAuthor)) => {
            refused(StatusCode::FORBIDDEN, "not_template_author")
        }
        Some(Ok(PublishOutcome::CodeGone)) => refused(StatusCode::GONE, "share_code_gone"),
        Some(Ok(PublishOutcome::TooLarge)) => {
            refused(StatusCode::PAYLOAD_TOO_LARGE, "template_too_large")
        }
        Some(Err(e)) => {
            tracing::error!("Publication depuis Connect échouée : {}", e);
            internal()
        }
        None => internal(),
    }
}

/// Fiches rattachées au modèle, avec leur répartition faite ou non, et ses abonnés s'il est
/// publié depuis ce coffre.
async fn audience(
    State(state): State<AppState>,
    Path((identifier, doc_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    let account = match guard(&state, &headers, &identifier).await {
        Ok(a) => a,
        Err(e) => return e,
    };
    match with_db(&state, move |conn| {
        sharing::audience(conn, &account.id, &doc_id)
    })
    .await
    {
        Some(Ok(Some(audience))) => (StatusCode::OK, Json(audience.to_json())),
        Some(Ok(None)) => not_found(),
        Some(Err(e)) => {
            tracing::error!("État des fiches d'un modèle échoué : {}", e);
            internal()
        }
        None => internal(),
    }
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/connect/documents/{identifier}/{doc_id}/publish",
            post(publish),
        )
        .route(
            "/api/connect/documents/{identifier}/{doc_id}/audience",
            get(audience),
        )
}
