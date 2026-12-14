use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::accounts::{is_valid_account_id, now_ms};
use crate::campaigns::access::{account_id, Role};
use crate::campaigns::model::Follow;
use crate::campaigns::ops::{self, Outcome, Preview, Refusal};
use crate::campaigns::store;
use crate::http::cloud::{extract_token_hash, unauthorized};
use crate::http::connect::authorize;
use crate::http::{internal, with_db};
use crate::state::AppState;

/// Compte Ashfall pour lequel Connect agit. Il n'est cru que parce que le jeton de service
/// a été vérifié avant.
const ACTOR_HEADER: &str = "x-ashfall-account";
const LINK_TTL_MS: i64 = 10 * 60 * 1000;
const DEFAULT_INVITE_HOURS: i64 = 24 * 7;

type Reply = (StatusCode, Json<Value>);

fn bad_request(code: &str) -> Reply {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": code })))
}

fn not_found() -> Reply {
    (StatusCode::NOT_FOUND, Json(json!({ "error": "Not found" })))
}

fn refused(refusal: Refusal) -> Reply {
    match refusal {
        Refusal::NotFound => not_found(),
        Refusal::Forbidden => (StatusCode::FORBIDDEN, Json(json!({ "error": "forbidden" }))),
        Refusal::Conflict(code) => (StatusCode::CONFLICT, Json(json!({ "error": code }))),
        Refusal::Invalid(rejection) => (StatusCode::BAD_REQUEST, Json(json!(rejection))),
    }
}

fn actor(state: &AppState, headers: &HeaderMap) -> Result<String, Reply> {
    authorize(state, headers)?;
    headers
        .get(ACTOR_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(account_id)
        .ok_or_else(|| bad_request("missing_account"))
}

async fn run<F>(state: &AppState, headers: &HeaderMap, op: F) -> Reply
where
    F: FnOnce(&rusqlite::Connection, &str) -> Outcome<Value> + Send + 'static,
{
    let actor = match actor(state, headers) {
        Ok(a) => a,
        Err(e) => return e,
    };
    match with_db(state, move |conn| op(conn, &actor)).await {
        Some(Ok(Ok(value))) => (StatusCode::OK, Json(value)),
        Some(Ok(Err(refusal))) => refused(refusal),
        Some(Err(e)) => {
            tracing::error!("Opération de campagne échouée : {}", e);
            internal()
        }
        None => internal(),
    }
}

fn done(outcome: Outcome<()>) -> Outcome<Value> {
    outcome.map(|result| result.map(|()| json!({ "ok": true })))
}

/// Modèle du coffre à suivre. Le compte du plugin vient de Connect, qui a vérifié qu'il
/// appartient au compte de la session.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TemplateBody {
    me_account: String,
    document_id: String,
}

impl TemplateBody {
    fn into_follow(self) -> Result<Follow, Reply> {
        let well_formed = is_valid_account_id(&self.me_account)
            && !self.document_id.is_empty()
            && self.document_id.len() <= 64;
        if !well_formed {
            return Err(bad_request("invalid_template"));
        }
        Ok(Follow {
            account: self.me_account,
            document: self.document_id,
        })
    }
}

#[derive(Deserialize)]
struct CampaignBody {
    name: String,
    #[serde(default)]
    description: String,
    ruleset: Option<Value>,
    template: Option<TemplateBody>,
    #[serde(default)]
    version: i64,
}

#[derive(Deserialize)]
struct RulesetBody {
    ruleset: Value,
    version: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InviteBody {
    role: String,
    max_uses: Option<i64>,
    hours: Option<i64>,
}

#[derive(Deserialize)]
struct JoinBody {
    code: String,
}

#[derive(Deserialize)]
struct RoleBody {
    role: String,
}

#[derive(Deserialize)]
struct SheetBody {
    name: String,
    #[serde(default)]
    data: Value,
    /// Fiche reprise du coffre, dont l'expérience suit.
    #[serde(default, rename = "fromVault")]
    from_vault: bool,
    #[serde(default)]
    version: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct XpBody {
    delta: i64,
    #[serde(default)]
    reason: String,
    request_key: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreviewBody {
    #[serde(default)]
    data: Value,
    ruleset: Option<Value>,
    sheet_id: Option<String>,
    xp: Option<i64>,
}

async fn list(State(state): State<AppState>, headers: HeaderMap) -> Reply {
    run(&state, &headers, |conn, actor| {
        ops::list(conn, actor).map(Ok)
    })
    .await
}

async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CampaignBody>,
) -> Reply {
    let model = match body.template.map(TemplateBody::into_follow).transpose() {
        Ok(model) => model,
        Err(e) => return e,
    };
    run(&state, &headers, move |conn, actor| {
        ops::create(conn, actor, &body.name, &body.description, body.ruleset, model)
    })
    .await
}

async fn join(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<JoinBody>,
) -> Reply {
    let actor = match actor(&state, &headers) {
        Ok(a) => a,
        Err(e) => return e,
    };
    if !state.campaign_join_rate_limiter.check(&actor) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "Too many requests" })),
        );
    }
    run(&state, &headers, move |conn, actor| {
        ops::join(conn, actor, &body.code)
    })
    .await
}

async fn detail(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Reply {
    run(&state, &headers, move |conn, actor| {
        ops::detail(conn, actor, &id)
    })
    .await
}

async fn update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<CampaignBody>,
) -> Reply {
    run(&state, &headers, move |conn, actor| {
        ops::update(
            conn,
            actor,
            &id,
            &body.name,
            &body.description,
            body.version,
        )
    })
    .await
}

async fn archive(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Reply {
    run(&state, &headers, move |conn, actor| {
        done(ops::archive(conn, actor, &id))
    })
    .await
}

async fn set_ruleset(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<RulesetBody>,
) -> Reply {
    run(&state, &headers, move |conn, actor| {
        ops::set_ruleset(conn, actor, &id, body.ruleset, body.version)
    })
    .await
}

async fn set_template(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<TemplateBody>,
) -> Reply {
    let model = match body.into_follow() {
        Ok(model) => model,
        Err(e) => return e,
    };
    run(&state, &headers, move |conn, actor| {
        ops::set_template(conn, actor, &id, &model)
    })
    .await
}

async fn unfollow_template(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Reply {
    run(&state, &headers, move |conn, actor| {
        ops::unfollow_template(conn, actor, &id)
    })
    .await
}

async fn model_players(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Reply {
    run(&state, &headers, move |conn, actor| {
        ops::model_players(conn, actor, &id)
    })
    .await
}

async fn invite_player(
    State(state): State<AppState>,
    Path((id, target)): Path<(String, String)>,
    headers: HeaderMap,
) -> Reply {
    let Some(target) = account_id(&target) else {
        return not_found();
    };
    run(&state, &headers, move |conn, actor| {
        ops::invite_player(conn, actor, &id, &target)
    })
    .await
}

async fn invitations(State(state): State<AppState>, headers: HeaderMap) -> Reply {
    run(&state, &headers, |conn, actor| {
        ops::invitations(conn, actor).map(Ok)
    })
    .await
}

async fn decline(
    State(state): State<AppState>,
    Path(code): Path<String>,
    headers: HeaderMap,
) -> Reply {
    run(&state, &headers, move |conn, actor| {
        done(ops::decline(conn, actor, &code))
    })
    .await
}

async fn create_invite(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<InviteBody>,
) -> Reply {
    let Some(role) = Role::parse(&body.role) else {
        return bad_request("invalid_role");
    };
    let max_uses = body.max_uses.unwrap_or(1);
    let hours = body.hours.unwrap_or(DEFAULT_INVITE_HOURS);
    run(&state, &headers, move |conn, actor| {
        ops::create_invite(conn, actor, &id, role, max_uses, hours)
    })
    .await
}

async fn revoke_invite(
    State(state): State<AppState>,
    Path((id, code)): Path<(String, String)>,
    headers: HeaderMap,
) -> Reply {
    run(&state, &headers, move |conn, actor| {
        done(ops::revoke_invite(conn, actor, &id, &code))
    })
    .await
}

async fn set_role(
    State(state): State<AppState>,
    Path((id, target)): Path<(String, String)>,
    headers: HeaderMap,
    Json(body): Json<RoleBody>,
) -> Reply {
    let Some(role) = Role::parse(&body.role) else {
        return bad_request("invalid_role");
    };
    let Some(target) = account_id(&target) else {
        return not_found();
    };
    run(&state, &headers, move |conn, actor| {
        ops::set_role(conn, actor, &id, &target, role)
    })
    .await
}

async fn remove_member(
    State(state): State<AppState>,
    Path((id, target)): Path<(String, String)>,
    headers: HeaderMap,
) -> Reply {
    let Some(target) = account_id(&target) else {
        return not_found();
    };
    run(&state, &headers, move |conn, actor| {
        done(ops::remove_member(conn, actor, &id, &target))
    })
    .await
}

async fn preview(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<PreviewBody>,
) -> Reply {
    let input = Preview {
        data: body.data,
        ruleset: body.ruleset,
        sheet_id: body.sheet_id,
        xp: body.xp,
    };
    run(&state, &headers, move |conn, actor| {
        ops::preview(conn, actor, &id, input)
    })
    .await
}

async fn create_sheet(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<SheetBody>,
) -> Reply {
    run(&state, &headers, move |conn, actor| {
        match body.from_vault {
            true => ops::import_sheet(conn, actor, &id, &body.name, body.data),
            false => ops::create_sheet(conn, actor, &id, &body.name, body.data),
        }
    })
    .await
}

async fn sheet(
    State(state): State<AppState>,
    Path((id, sheet_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Reply {
    run(&state, &headers, move |conn, actor| {
        ops::sheet(conn, actor, &id, &sheet_id)
    })
    .await
}

async fn update_sheet(
    State(state): State<AppState>,
    Path((id, sheet_id)): Path<(String, String)>,
    headers: HeaderMap,
    Json(body): Json<SheetBody>,
) -> Reply {
    run(&state, &headers, move |conn, actor| {
        ops::update_sheet(
            conn,
            actor,
            &id,
            &sheet_id,
            &body.name,
            body.data,
            body.version,
        )
    })
    .await
}

async fn delete_sheet(
    State(state): State<AppState>,
    Path((id, sheet_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Reply {
    run(&state, &headers, move |conn, actor| {
        done(ops::delete_sheet(conn, actor, &id, &sheet_id))
    })
    .await
}

async fn grant_xp(
    State(state): State<AppState>,
    Path((id, sheet_id)): Path<(String, String)>,
    headers: HeaderMap,
    Json(body): Json<XpBody>,
) -> Reply {
    run(&state, &headers, move |conn, actor| {
        ops::grant_xp(
            conn,
            actor,
            &id,
            &sheet_id,
            body.delta,
            &body.reason,
            &body.request_key,
        )
    })
    .await
}

async fn xp_log(
    State(state): State<AppState>,
    Path((id, sheet_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Reply {
    run(&state, &headers, move |conn, actor| {
        ops::xp_log(conn, actor, &id, &sheet_id)
    })
    .await
}

/// Compte Ashfall du porteur de ce LeaderToken. Connect est redemandé au plus toutes les dix
/// minutes ; s'il ne répond pas, la dernière réponse connue reste valable, pour que le plugin
/// garde ses fiches pendant une panne de Connect.
async fn linked_account(state: &AppState, token_hash: [u8; 32]) -> Result<Option<String>, Reply> {
    let found = with_db(state, move |conn| store::plugin_account(conn, &token_hash)).await;
    let account = match found {
        Some(Ok(Some(account))) => account,
        Some(Ok(None)) => return Ok(None),
        Some(Err(e)) => {
            tracing::error!("Lecture du compte du plugin échouée : {}", e);
            return Err(internal());
        }
        None => return Err(internal()),
    };

    if now_ms() - account.checked_at < LINK_TTL_MS {
        return Ok(account.ashfall_account);
    }
    let Ok(linked) = state.connect.get_linked_account(&account.id).await else {
        return Ok(account.ashfall_account);
    };
    let stored = linked.clone();
    let saved = with_db(state, move |conn| {
        store::set_ashfall_link(conn, &account.id, stored.as_deref())
    })
    .await;
    if let Some(Err(e)) = saved {
        tracing::error!("Mémorisation du compte Ashfall échouée : {}", e);
    }
    Ok(linked)
}

/// Lecture seule pour le plugin : ses campagnes et ses fiches déjà calculées. L'ETag est
/// l'empreinte du contenu, donc une interrogation sans changement ne renvoie rien.
async fn plugin_sheets(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(token_hash) = extract_token_hash(&headers) else {
        return unauthorized().into_response();
    };
    let linked = match linked_account(&state, token_hash).await {
        Ok(linked) => linked,
        Err(e) => return e.into_response(),
    };

    let is_linked = linked.is_some();
    let mut view = match linked {
        None => json!({ "campaigns": [] }),
        Some(account) => match with_db(&state, move |conn| ops::for_plugin(conn, &account)).await {
            Some(Ok(view)) => view,
            Some(Err(e)) => {
                tracing::error!("Lecture des campagnes du plugin échouée : {}", e);
                return internal().into_response();
            }
            None => return internal().into_response(),
        },
    };
    ops::put(&mut view, "linked", json!(is_linked));

    let body = view.to_string();
    let etag = format!("\"{:x}\"", Sha256::digest(body.as_bytes()));
    let known = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|sent| sent.split(',').any(|tag| tag.trim() == etag));
    if known {
        return (StatusCode::NOT_MODIFIED, [(header::ETAG, etag)]).into_response();
    }
    (
        StatusCode::OK,
        [
            (header::ETAG, etag),
            (header::CONTENT_TYPE, "application/json".to_string()),
        ],
        body,
    )
        .into_response()
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/connect/campaigns", get(list).post(create))
        .route("/api/connect/campaigns/join", post(join))
        .route("/api/connect/campaigns/invitations", get(invitations))
        .route(
            "/api/connect/campaigns/invitations/{code}",
            delete(decline),
        )
        .route(
            "/api/connect/campaigns/{id}",
            get(detail).put(update).delete(archive),
        )
        .route("/api/connect/campaigns/{id}/ruleset", put(set_ruleset))
        .route(
            "/api/connect/campaigns/{id}/template",
            put(set_template).delete(unfollow_template),
        )
        .route("/api/connect/campaigns/{id}/players", get(model_players))
        .route(
            "/api/connect/campaigns/{id}/players/{account}/invite",
            post(invite_player),
        )
        .route("/api/connect/campaigns/{id}/invites", post(create_invite))
        .route(
            "/api/connect/campaigns/{id}/invites/{code}",
            delete(revoke_invite),
        )
        .route(
            "/api/connect/campaigns/{id}/members/{account}",
            put(set_role).delete(remove_member),
        )
        .route("/api/connect/campaigns/{id}/preview", post(preview))
        .route("/api/connect/campaigns/{id}/sheets", post(create_sheet))
        .route(
            "/api/connect/campaigns/{id}/sheets/{sheet}",
            get(sheet).put(update_sheet).delete(delete_sheet),
        )
        .route(
            "/api/connect/campaigns/{id}/sheets/{sheet}/xp",
            get(xp_log).post(grant_xp),
        )
        .route("/api/campaigns/sheets", get(plugin_sheets))
}
