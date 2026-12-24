//! The local control API (HTTP + WebSocket on 127.0.0.1).
//!
//! Every request must carry the token from `control.json`, either as
//! `Authorization: Bearer <token>` or `?token=<token>`. The file is readable
//! only by the user, so only the user's own processes can drive the daemon.

use std::sync::Arc;

use anyhow::Result;
use axum::{
    Json, Router,
    extract::{
        Path, Query, Request, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::net::TcpListener;
use tracing::warn;

use super::types::*;
use crate::{
    agents::attach::{AttachHandle, ClientMsg},
    daemon::Daemon,
};

type AppState = Arc<Daemon>;

/// Bind the control port, falling back to a random port if it is taken.
pub async fn bind(port: u16) -> Result<TcpListener> {
    match TcpListener::bind(("127.0.0.1", port)).await {
        Ok(listener) => Ok(listener),
        Err(err) if port != 0 => {
            warn!("control port {port} unavailable ({err}); using a random port");
            Ok(TcpListener::bind(("127.0.0.1", 0)).await?)
        }
        Err(err) => Err(err.into()),
    }
}

pub async fn serve(listener: TcpListener, daemon: Arc<Daemon>) -> Result<()> {
    axum::serve(listener, router(daemon)).await?;
    Ok(())
}

pub fn router(daemon: Arc<Daemon>) -> Router {
    let router = Router::new()
        .route("/v1/status", get(status))
        .route("/v1/circle/pair/host", post(pair_host))
        .route("/v1/circle/pair/guest", post(pair_guest))
        .route("/v1/circle/pair/{job}", get(pair_get).delete(pair_cancel))
        .route("/v1/circle/pair/{job}/confirm", post(pair_confirm))
        .route(
            "/v1/circle/members/{machine}",
            delete(remove_member).patch(rename_member),
        )
        .route("/v1/circle/leave", post(leave))
        .route("/v1/services", get(services).post(expose))
        .route("/v1/services/candidates", get(service_candidates))
        .route("/v1/services/{name}", delete(unexpose))
        .route("/v1/models", get(models))
        .route("/v1/models/share", post(share_model))
        .route("/v1/models/share/{server}", delete(unshare_model))
        .route(
            "/v1/models/register/{server}",
            post(register_model_server).delete(forget_model_server_key),
        )
        .route("/v1/models/key/{server}", post(set_model_server_key))
        .route("/v1/desktop", get(desktop_status))
        .route(
            "/v1/desktop/share",
            post(desktop_share).delete(desktop_unshare),
        )
        .route("/v1/desktop/open", post(desktop_open))
        .route("/v1/integrations", get(integrations).post(set_integration))
        .route("/v1/vscode/open", post(vscode_open))
        .route("/v1/ssh", get(ssh_view))
        .route("/v1/ssh/share", post(ssh_share))
        .route("/v1/tunnel/{machine}/{service}", get(tunnel))
        .route("/v1/projects", get(projects))
        .route("/v1/projects/share", post(share_project))
        .route("/v1/projects/unshare", post(unshare_project))
        .route("/v1/projects/mount", post(mount_project))
        .route("/v1/projects/unmount", post(unmount_project))
        .route("/v1/projects/move", post(move_work))
        .route("/v1/forwards", post(forward))
        .route("/v1/forwards/{port}", delete(unforward))
        .route("/v1/workshop", get(workshop))
        .route("/v1/workshop/approve", post(workshop_approve))
        .route("/v1/workshop/sync", post(workshop_sync))
        .route("/v1/workshop/history", get(workshop_history))
        .route("/v1/workshop/restore", post(workshop_restore))
        .route("/v1/workshop/link", post(workshop_link))
        .route("/v1/workshop/git", post(workshop_git))
        .route("/v1/doctor", get(doctor))
        .route("/v1/update", get(update))
        .route("/v1/update/check", post(update_check))
        .route("/v1/update/install", post(update_install))
        .route("/v1/update/restart", post(update_restart))
        .route("/v1/approvals", get(approvals).post(approve_on))
        .route("/v1/approvals/content", get(approval_content))
        .route("/v1/network/changed", post(network_changed))
        .route("/v1/agents", get(agents).post(start_agent))
        .route("/v1/console", get(console))
        .route("/v1/credentials", get(credentials).post(set_credential))
        .route("/v1/credentials/{name}", delete(remove_credential))
        .route("/v1/context", get(context))
        .route("/v1/external", get(external))
        .route("/v1/activity", get(activity))
        .route("/v1/board", get(board_read).post(board_post))
        .route("/v1/board/mark", post(board_mark))
        .route("/v1/board/approve", post(board_approve))
        .route("/v1/isolation", get(isolation).post(set_isolation))
        .route("/v1/push", get(push_view))
        .route("/v1/push/device", post(push_device))
        .route("/v1/push/test", post(push_test))
        .route("/v1/vault", get(vault_view))
        .route("/v1/vault/put", post(vault_put))
        .route("/v1/vault/request", post(vault_request))
        .route("/v1/vault/request/{id}", get(vault_wait))
        .route("/v1/vault/export", post(vault_export))
        .route("/v1/vault/answer", post(vault_answer))
        .route("/v1/vault/key", post(vault_key))
        .route("/v1/questions", post(question_ask))
        .route("/v1/questions/answer", post(question_answer))
        .route("/v1/steer", post(steer))
        .route("/v1/steer/take", post(steer_take))
        .route("/v1/external/resume", post(external_resume))
        .route("/v1/external/{machine}/{id}", get(external_transcript))
        .route("/v1/agents/{machine}/{id}/input", post(agent_input))
        .route("/v1/agents/{machine}/{id}/stop", post(agent_stop))
        .route("/v1/agents/{machine}/{id}/peek", get(agent_peek))
        .route("/v1/agents/{machine}/{id}/attach", get(agent_attach))
        .route("/v1/config", get(get_config).patch(patch_config))
        .route(
            "/v1/machines/{machine}/config",
            get(machine_config).patch(patch_machine_config),
        )
        .route(
            "/v1/circle/config",
            axum::routing::patch(patch_circle_config),
        )
        .route("/v1/shutdown", post(shutdown));
    // Relay usage and plans: only in editions that have them (404 elsewhere,
    // which the apps read as "no usage API").
    let router = if crate::edition::RELAY_PLANS {
        router
            .route("/v1/usage", get(usage))
            .route("/v1/usage/refresh", post(usage_refresh))
            .route("/v1/license/appstore", post(license_appstore))
    } else {
        router
    };
    router
        .layer(middleware::from_fn_with_state(daemon.clone(), auth))
        .with_state(daemon)
}

async fn auth(State(daemon): State<AppState>, request: Request, next: Next) -> Response {
    let header_ok = request
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|t| constant_time_eq(t.as_bytes(), daemon.token().as_bytes()));
    let query_ok = request.uri().query().is_some_and(|q| {
        q.split('&').any(|kv| {
            kv.strip_prefix("token=")
                .is_some_and(|t| constant_time_eq(t.as_bytes(), daemon.token().as_bytes()))
        })
    });
    if header_ok || query_ok {
        next.run(request).await
    } else {
        (
            StatusCode::UNAUTHORIZED,
            Json(ErrorBody {
                error: "missing or invalid token".into(),
            }),
        )
            .into_response()
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Errors become `400 {"error": "..."}`.
struct ApiError(anyhow::Error);

impl<E: Into<anyhow::Error>> From<E> for ApiError {
    fn from(err: E) -> Self {
        ApiError(err.into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            StatusCode::BAD_REQUEST,
            Json(ErrorBody {
                error: format!("{:#}", self.0),
            }),
        )
            .into_response()
    }
}

type ApiResult<T> = Result<Json<T>, ApiError>;

async fn status(State(d): State<AppState>) -> Json<StatusView> {
    Json(d.status().await)
}

async fn usage(State(d): State<AppState>) -> Json<UsageView> {
    Json(d.usage_view())
}

async fn usage_refresh(State(d): State<AppState>) -> Json<UsageView> {
    Json(d.refresh_usage().await)
}

/// The Worker's verdict passes through: `422` for a transaction it refused,
/// `400` for a bad request here, `502` when the Worker failed or is unreachable.
async fn license_appstore(
    State(d): State<AppState>,
    Json(body): Json<AppStoreLicenseRequest>,
) -> Response {
    match d.submit_appstore_license(&body.signed_transaction).await {
        Ok(view) => Json(view).into_response(),
        Err(err) => {
            let status = match err.status {
                Some(400) => StatusCode::BAD_REQUEST,
                Some(422) => StatusCode::UNPROCESSABLE_ENTITY,
                _ => StatusCode::BAD_GATEWAY,
            };
            (status, Json(ErrorBody { error: err.message })).into_response()
        }
    }
}

async fn pair_host(State(d): State<AppState>) -> ApiResult<PairingView> {
    d.confirm_on_screen(
        "Join a circle with this Mac?",
        "A code will be shown. The Mac where that code is typed becomes this Mac's controller: \
         it can change its settings and, once allowed here, run agents on it.",
    )
    .await?;
    Ok(Json(d.pair_host().await?))
}

async fn pair_guest(
    State(d): State<AppState>,
    Json(body): Json<GuestPairRequest>,
) -> ApiResult<PairingView> {
    Ok(Json(d.pair_guest(&body.code).await?))
}

async fn pair_get(State(d): State<AppState>, Path(job): Path<String>) -> ApiResult<PairingView> {
    Ok(Json(d.pairing(&job)?))
}

async fn pair_cancel(
    State(d): State<AppState>,
    Path(job): Path<String>,
) -> ApiResult<serde_json::Value> {
    d.pair_cancel(&job)?;
    Ok(Json(serde_json::json!({"ok": true})))
}

async fn pair_confirm(
    State(d): State<AppState>,
    Path(job): Path<String>,
    Json(body): Json<ConfirmRequest>,
) -> ApiResult<PairingView> {
    if body.accept {
        let view = d.pairing(&job)?;
        if let PairingState::ConfirmingJoin { .. } = &view.state {
            // Only the iPhone's embedded daemon waits here, and its app is
            // the one that just asked its user.
            return Ok(Json(d.pair_confirm(&job, true).await?));
        }
        let PairingState::AwaitingConfirmation { request } = &view.state else {
            return Err(anyhow::anyhow!("nothing to confirm").into());
        };
        d.confirm_on_screen(
            &format!("Add \"{}\" to your circle?", request.name),
            &format!(
                "Check words: {}\n\nThat machine will see this circle's machines, their shared \
                 folders, services and workshop. Add it only if you typed its code yourself, just \
                 now. It shows the same check words before it joins.",
                request.check
            ),
        )
        .await?;
    }
    Ok(Json(d.pair_confirm(&job, body.accept).await?))
}

async fn remove_member(
    State(d): State<AppState>,
    Path(machine): Path<String>,
) -> ApiResult<serde_json::Value> {
    d.remove_member(&machine).await?;
    Ok(Json(serde_json::json!({"ok": true})))
}

#[derive(Deserialize)]
struct RenameBody {
    name: String,
}

async fn rename_member(
    State(d): State<AppState>,
    Path(machine): Path<String>,
    Json(body): Json<RenameBody>,
) -> ApiResult<serde_json::Value> {
    d.rename_member(&machine, &body.name)?;
    Ok(Json(serde_json::json!({"ok": true})))
}

async fn leave(State(d): State<AppState>) -> ApiResult<serde_json::Value> {
    let outcome = d.leave_circle().await?;
    Ok(Json(serde_json::json!({
        "ok": true,
        "controller_told": outcome.controller_told,
        "new_identity": outcome.new_identity,
    })))
}

async fn services(State(d): State<AppState>) -> Json<ServicesView> {
    Json(d.services_view().await)
}

async fn expose(
    State(d): State<AppState>,
    Json(body): Json<ExposeRequest>,
) -> ApiResult<crate::services::ServiceInfo> {
    let mut body = body;
    // A server exposed as http that answers TLS (a dev server with --https) is https:
    // the proxy then speaks TLS to it.
    if body.protocol.as_deref() == Some("http") {
        let host = match body.host.as_deref() {
            None | Some("localhost") => "127.0.0.1",
            Some(host) => host.trim_start_matches('[').trim_end_matches(']'),
        };
        if let Ok(ip) = host.parse::<std::net::IpAddr>() {
            let addr = std::net::SocketAddr::new(ip, body.port);
            if !crate::services::ports::speaks_http(addr).await
                && crate::services::tls::speaks_tls(addr).await
            {
                body.protocol = Some("https".into());
            }
        }
    }
    d.confirm_exposing(&body).await?;
    Ok(Json(d.expose(body)?))
}

async fn unexpose(
    State(d): State<AppState>,
    Path(name): Path<String>,
) -> ApiResult<serde_json::Value> {
    let removed = d.unexpose(&name)?;
    Ok(Json(serde_json::json!({"removed": removed})))
}

async fn service_candidates(State(d): State<AppState>) -> Json<Vec<crate::services::ServiceInfo>> {
    Json(d.service_candidates().await)
}

async fn models(State(d): State<AppState>) -> Json<ModelsView> {
    Json(d.models_view().await)
}

async fn share_model(
    State(d): State<AppState>,
    Json(body): Json<ShareModelRequest>,
) -> ApiResult<crate::services::ServiceInfo> {
    Ok(Json(d.share_model(body).await?))
}

async fn register_model_server(
    State(d): State<AppState>,
    Path(server): Path<String>,
) -> ApiResult<crate::models::ServerAccess> {
    Ok(Json(d.register_model_server(&server).await?))
}

#[derive(Deserialize)]
struct ModelKeyBody {
    /// The key; absent or empty drops it.
    key: Option<String>,
}

async fn set_model_server_key(
    State(d): State<AppState>,
    Path(server): Path<String>,
    Json(body): Json<ModelKeyBody>,
) -> ApiResult<crate::models::ServerAccess> {
    Ok(Json(d.set_model_server_key(&server, body.key).await?))
}

async fn forget_model_server_key(
    State(d): State<AppState>,
    Path(server): Path<String>,
) -> ApiResult<crate::models::ServerAccess> {
    Ok(Json(d.forget_model_server_key(&server)?))
}

async fn unshare_model(
    State(d): State<AppState>,
    Path(server): Path<String>,
) -> ApiResult<serde_json::Value> {
    let removed = d.unshare_model(&server).await?;
    Ok(Json(serde_json::json!({"removed": removed})))
}

#[derive(Deserialize, Default)]
struct DesktopShareBody {
    #[serde(default)]
    allow: Vec<String>,
}

async fn desktop_status(State(d): State<AppState>) -> Json<DesktopShareView> {
    Json(d.desktop_status().await)
}

async fn desktop_share(
    State(d): State<AppState>,
    body: Option<Json<DesktopShareBody>>,
) -> ApiResult<DesktopShareView> {
    let allow = body.map(|Json(b)| b.allow).unwrap_or_default();
    Ok(Json(d.desktop_share(allow).await?))
}

async fn desktop_unshare(State(d): State<AppState>) -> ApiResult<DesktopShareView> {
    Ok(Json(d.desktop_unshare().await?))
}

async fn desktop_open(
    State(d): State<AppState>,
    Json(body): Json<DesktopOpenRequest>,
) -> ApiResult<DesktopOpened> {
    Ok(Json(d.desktop_open(&body.machine).await?))
}

async fn forward(
    State(d): State<AppState>,
    Json(body): Json<ForwardRequest>,
) -> ApiResult<ForwardView> {
    Ok(Json(d.forward(body).await?))
}

async fn unforward(
    State(d): State<AppState>,
    Path(port): Path<u16>,
) -> ApiResult<serde_json::Value> {
    let removed = d.unforward(port).await?;
    Ok(Json(serde_json::json!({"removed": removed})))
}

async fn vscode_open(
    State(d): State<AppState>,
    Json(body): Json<VsCodeOpenRequest>,
) -> ApiResult<VsCodeOpened> {
    Ok(Json(d.vscode_open(body).await?))
}

async fn integrations(
    State(d): State<AppState>,
) -> Json<Vec<crate::integrations::IntegrationView>> {
    Json(d.integrations_view())
}

async fn set_integration(
    State(d): State<AppState>,
    Json(body): Json<IntegrationRequest>,
) -> ApiResult<Vec<crate::integrations::IntegrationView>> {
    let d2 = d.clone();
    let views = tokio::task::spawn_blocking(move || d2.set_integration(body))
        .await
        .map_err(|e| anyhow::anyhow!(e))??;
    Ok(Json(views))
}

async fn projects(State(d): State<AppState>) -> Json<ProjectsView> {
    Json(d.projects_view().await)
}

async fn share_project(
    State(d): State<AppState>,
    Json(body): Json<ShareProjectRequest>,
) -> ApiResult<crate::projects::ProjectInfo> {
    Ok(Json(d.share_project(body)?))
}

async fn unshare_project(
    State(d): State<AppState>,
    Json(body): Json<UnshareProjectRequest>,
) -> ApiResult<serde_json::Value> {
    let removed = d.unshare_project(&body.name)?;
    Ok(Json(serde_json::json!({"removed": removed})))
}

async fn mount_project(
    State(d): State<AppState>,
    Json(body): Json<MountRequest>,
) -> ApiResult<MountView> {
    Ok(Json(d.mount_project(&body.machine, &body.project).await?))
}

async fn unmount_project(
    State(d): State<AppState>,
    Json(body): Json<MountRequest>,
) -> ApiResult<serde_json::Value> {
    let removed = d.unmount_project(&body.machine, &body.project).await?;
    Ok(Json(serde_json::json!({"removed": removed})))
}

async fn move_work(
    State(d): State<AppState>,
    Json(body): Json<MoveRequest>,
) -> ApiResult<MoveView> {
    Ok(Json(d.move_work(body).await?))
}

async fn workshop(State(d): State<AppState>) -> Json<WorkshopView> {
    Json(d.workshop_view().await)
}

async fn workshop_approve(
    State(d): State<AppState>,
    Json(body): Json<ApproveRequest>,
) -> ApiResult<WorkshopView> {
    // Fixed before the question is shown: the answer is about this content.
    let hash = match body.hash.clone() {
        Some(hash) => hash,
        None => d
            .waiting_hash(None, &body.path)?
            .ok_or_else(|| anyhow::anyhow!("no workshop file {}", body.path))?,
    };
    d.confirm_on_screen(
        "Let a workshop script run on this Mac?",
        &format!(
            "\"{}\" was written on another machine. Once approved, agents on this Mac can \
             run it. Read it first.",
            body.path
        ),
    )
    .await?;
    d.workshop_approve(&body.path, Some(&hash))?;
    Ok(Json(d.workshop_view().await))
}

async fn workshop_sync(State(d): State<AppState>) -> ApiResult<WorkshopView> {
    d.workshop_sync_now().await?;
    Ok(Json(d.workshop_view().await))
}

#[derive(Deserialize)]
struct PathQuery {
    path: String,
}

async fn workshop_history(
    State(d): State<AppState>,
    Query(query): Query<PathQuery>,
) -> ApiResult<Vec<crate::workshop::HistoryEntry>> {
    Ok(Json(d.workshop_history(&query.path)?))
}

async fn workshop_restore(
    State(d): State<AppState>,
    Json(body): Json<WorkshopRestoreRequest>,
) -> ApiResult<serde_json::Value> {
    d.workshop_restore(&body.path, &body.id)?;
    Ok(Json(serde_json::json!({"ok": true})))
}

async fn workshop_link(
    State(d): State<AppState>,
    Json(body): Json<WorkshopLinkRequest>,
) -> ApiResult<WorkshopLinkResult> {
    Ok(Json(d.workshop_link(body)?))
}

async fn workshop_git(
    State(d): State<AppState>,
    Json(body): Json<crate::control::types::WorkshopGitRequest>,
) -> ApiResult<WorkshopView> {
    let remote = body.remote.as_deref().map(str::trim).unwrap_or_default();
    if !remote.is_empty() && d.config().workshop_git_remote.as_deref() != Some(remote) {
        d.confirm_on_screen(
            "Push the workshop to a git repository?",
            &format!("Every file of the circle's workshop will be pushed to {remote}."),
        )
        .await?;
    }
    d.workshop_git_set(body).await?;
    Ok(Json(d.workshop_view().await))
}

async fn approvals(State(d): State<AppState>) -> Json<ApprovalsView> {
    Json(d.approvals_view().await)
}

async fn approve_on(
    State(d): State<AppState>,
    Json(body): Json<ApproveOnRequest>,
) -> ApiResult<ApprovalsView> {
    // Fixed before the question is shown: the answer is about this content.
    let hash = match body.hash.clone() {
        Some(hash) => Some(hash),
        None => d.waiting_hash(body.machine.as_deref(), &body.path)?,
    };
    // Without it the approval would be for whatever the file holds later.
    if hash.is_none() {
        return Err(anyhow::anyhow!("\"{}\" is not waiting for approval", body.path).into());
    }
    let place = match body.machine.as_deref() {
        Some(machine) => format!("on \"{machine}\""),
        None => "on this Mac".to_string(),
    };
    d.confirm_on_screen(
        &format!("Let a workshop script run {place}?"),
        &format!(
            "\"{}\" was written on another machine. Once approved, agents there can run it. \
             Read it first.",
            body.path
        ),
    )
    .await?;
    d.approve_on(body.machine.as_deref(), &body.path, hash.as_deref())
        .await?;
    Ok(Json(d.approvals_view().await))
}

#[derive(Deserialize)]
struct ContentQuery {
    machine: Option<String>,
    path: String,
}

async fn approval_content(
    State(d): State<AppState>,
    Query(query): Query<ContentQuery>,
) -> ApiResult<FileContent> {
    Ok(Json(
        d.workshop_file_on(query.machine.as_deref(), &query.path)
            .await?,
    ))
}

async fn network_changed(State(d): State<AppState>) -> Json<serde_json::Value> {
    d.network_changed().await;
    Json(serde_json::json!({"ok": true}))
}

async fn doctor(State(d): State<AppState>) -> Json<DoctorReport> {
    Json(d.doctor().await)
}

async fn update(State(d): State<AppState>) -> Json<UpdateView> {
    Json(d.update_view())
}

async fn update_check(State(d): State<AppState>) -> ApiResult<UpdateView> {
    Ok(Json(d.update_check().await?))
}

async fn update_install(State(d): State<AppState>) -> ApiResult<UpdateView> {
    Ok(Json(d.update_install().await?))
}

async fn update_restart(
    State(d): State<AppState>,
    body: Option<Json<RestartRequest>>,
) -> ApiResult<serde_json::Value> {
    let force = body.map(|Json(r)| r.force).unwrap_or(false);
    d.update_restart(force)?;
    Ok(Json(serde_json::json!({"ok": true})))
}

#[derive(Deserialize)]
struct PeekQuery {
    bytes: Option<usize>,
}

async fn agent_peek(
    State(d): State<AppState>,
    Path((machine, id)): Path<(String, String)>,
    Query(query): Query<PeekQuery>,
) -> ApiResult<SessionPeek> {
    let bytes = query.bytes.unwrap_or(8192).clamp(256, 512 * 1024);
    Ok(Json(d.agent_peek(&machine, &id, bytes).await?))
}

async fn external(State(d): State<AppState>) -> Json<ExternalView> {
    Json(d.external_view().await)
}

async fn activity(State(d): State<AppState>) -> Json<crate::control::types::ActivityView> {
    Json(d.activity_view().await)
}

#[derive(Deserialize)]
struct BoardQuery {
    /// Whose board (default: this machine's).
    machine: Option<String>,
    #[serde(default)]
    since: u64,
    thread: Option<String>,
    /// Seconds to wait for a new note on this machine's board.
    wait: Option<u64>,
}

async fn board_read(
    State(d): State<AppState>,
    Query(query): Query<BoardQuery>,
) -> ApiResult<BoardView> {
    let machine = query.machine.unwrap_or_else(|| "self".into());
    Ok(Json(
        d.board_read(&machine, query.since, query.thread, query.wait)
            .await?,
    ))
}

async fn board_post(
    State(d): State<AppState>,
    Json(body): Json<BoardPostRequest>,
) -> ApiResult<crate::board::Note> {
    Ok(Json(d.board_post(body).await?))
}

async fn board_mark(
    State(d): State<AppState>,
    Json(body): Json<BoardMarkRequest>,
) -> ApiResult<crate::board::Note> {
    Ok(Json(d.board_mark(&body.id, body.state)?))
}

async fn board_approve(
    State(d): State<AppState>,
    Json(body): Json<BoardApproveRequest>,
) -> ApiResult<crate::board::Note> {
    if body.approve {
        let place = match body.machine.as_deref() {
            Some(machine) => format!("on \"{machine}\""),
            None => "on this Mac".to_string(),
        };
        d.confirm_on_screen(
            &format!("Let the board's agent work {place} on note {}?", body.id),
            "Another machine left it on that board. Once approved, the agent there starts on it. Read it first.",
        )
        .await?;
    }
    Ok(Json(
        d.board_approve(body.machine.as_deref(), &body.id, body.approve)
            .await?,
    ))
}

async fn push_view(State(d): State<AppState>) -> Json<PushView> {
    Json(d.push_view().await)
}

async fn push_device(
    State(d): State<AppState>,
    Json(body): Json<PushDeviceRequest>,
) -> ApiResult<PushView> {
    let target = match body.token.filter(|t| !t.is_empty()) {
        Some(token) => Some(crate::push::PushTarget {
            app: body.app.unwrap_or_else(|| "agonso".into()),
            token: token.to_ascii_lowercase(),
        }),
        None => None,
    };
    d.set_push_device(target)?;
    Ok(Json(d.push_view().await))
}

async fn push_test(State(d): State<AppState>) -> ApiResult<PushTestResult> {
    Ok(Json(PushTestResult {
        sent: d.push_test().await?,
    }))
}

async fn vault_view(State(d): State<AppState>) -> Json<VaultView> {
    Json(d.vault_view().await)
}

async fn vault_put(
    State(d): State<AppState>,
    Json(body): Json<VaultPutRequest>,
) -> ApiResult<VaultSecretView> {
    use base64::Engine;
    let plain = match (body.value, body.value_b64) {
        (Some(text), None) => text.into_bytes(),
        (None, Some(b64)) => base64::engine::general_purpose::STANDARD.decode(b64.trim())?,
        _ => return Err(anyhow::anyhow!("give value or value_b64").into()),
    };
    Ok(Json(d.vault_put(&body.name, &plain, body.note)?))
}

async fn vault_request(
    State(d): State<AppState>,
    Json(body): Json<VaultAskRequest>,
) -> ApiResult<VaultRequestState> {
    Ok(Json(d.vault_request(
        &body.name,
        &body.reason,
        body.agent,
    )?))
}

async fn vault_export(State(d): State<AppState>) -> ApiResult<VaultRequestState> {
    Ok(Json(d.vault_export()?))
}

#[derive(Deserialize)]
struct VaultWaitQuery {
    #[serde(default)]
    wait: u64,
}

async fn vault_wait(
    State(d): State<AppState>,
    axum::extract::Path(id): axum::extract::Path<String>,
    axum::extract::Query(query): axum::extract::Query<VaultWaitQuery>,
) -> ApiResult<VaultRequestState> {
    Ok(Json(d.vault_wait(&id, query.wait).await?))
}

async fn vault_answer(
    State(d): State<AppState>,
    Json(body): Json<VaultAnswerRequest>,
) -> ApiResult<serde_json::Value> {
    d.vault_answer(&body.machine, &body.id, body.approve, body.sealed)
        .await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn vault_key(
    State(d): State<AppState>,
    Json(body): Json<VaultKeyRequest>,
) -> ApiResult<VaultView> {
    let key = body
        .public_key
        .filter(|k| !k.is_empty())
        .map(|public_key| crate::vault::VaultKey { public_key });
    d.set_vault_key(key)?;
    Ok(Json(d.vault_view().await))
}

async fn isolation(State(d): State<AppState>) -> Json<IsolationView> {
    Json(d.isolation_view().await)
}

async fn set_isolation(
    State(d): State<AppState>,
    Json(body): Json<IsolationRequest>,
) -> ApiResult<IsolationView> {
    Ok(Json(d.set_isolated(&body.machine, body.isolated).await?))
}

#[derive(Deserialize)]
struct TranscriptQuery {
    agent: Option<String>,
    limit: Option<usize>,
}

async fn external_transcript(
    State(d): State<AppState>,
    Path((machine, id)): Path<(String, String)>,
    Query(query): Query<TranscriptQuery>,
) -> ApiResult<crate::agents::external::ExternalTranscript> {
    Ok(Json(
        d.external_transcript(&machine, query.agent, &id, query.limit)
            .await?,
    ))
}

/// `agonso ask --hook`: open until someone answers (`null`: nothing to say).
async fn question_ask(
    State(d): State<AppState>,
    Json(input): Json<serde_json::Value>,
) -> ApiResult<Option<serde_json::Value>> {
    Ok(Json(d.question_ask(input).await?))
}

async fn question_answer(
    State(d): State<AppState>,
    Json(body): Json<QuestionAnswerRequest>,
) -> ApiResult<serde_json::Value> {
    d.question_answer(&body.machine, &body.id, body.answer)
        .await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn steer(
    State(d): State<AppState>,
    Json(body): Json<SteerRequest>,
) -> ApiResult<serde_json::Value> {
    d.steer(&body.machine, &body.id, body.text).await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn steer_take(
    State(d): State<AppState>,
    Json(input): Json<serde_json::Value>,
) -> Json<Option<serde_json::Value>> {
    Json(d.steer_take(&input))
}

async fn external_resume(
    State(d): State<AppState>,
    Json(body): Json<ExternalResumeRequest>,
) -> ApiResult<StartedAgent> {
    Ok(Json(d.external_resume(body).await?))
}

async fn context(State(d): State<AppState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "text": d.context_text().await }))
}

async fn credentials(State(d): State<AppState>) -> Json<CredentialsView> {
    Json(d.credentials_view().await)
}

async fn set_credential(
    State(d): State<AppState>,
    Json(body): Json<SetCredentialRequest>,
) -> ApiResult<CredentialsView> {
    Ok(Json(d.set_credential(body).await?))
}

async fn remove_credential(
    State(d): State<AppState>,
    Path(name): Path<String>,
) -> ApiResult<CredentialsView> {
    Ok(Json(d.remove_credential(&name).await?))
}

async fn console(State(d): State<AppState>) -> Json<ConsoleView> {
    Json(d.console_view().await)
}

async fn agents(State(d): State<AppState>) -> Json<AgentsView> {
    Json(d.agents_view().await)
}

async fn start_agent(
    State(d): State<AppState>,
    Json(body): Json<StartAgentRequest>,
) -> ApiResult<StartedAgent> {
    Ok(Json(d.start_agent(body).await?))
}

async fn agent_input(
    State(d): State<AppState>,
    Path((machine, id)): Path<(String, String)>,
    Json(body): Json<InputRequest>,
) -> ApiResult<serde_json::Value> {
    d.agent_input(&machine, &id, &body.text, body.enter).await?;
    Ok(Json(serde_json::json!({"ok": true})))
}

async fn agent_stop(
    State(d): State<AppState>,
    Path((machine, id)): Path<(String, String)>,
) -> ApiResult<serde_json::Value> {
    d.agent_stop(&machine, &id).await?;
    Ok(Json(serde_json::json!({"ok": true})))
}

#[derive(Deserialize)]
struct AttachQuery {
    cols: Option<u16>,
    rows: Option<u16>,
}

async fn agent_attach(
    State(d): State<AppState>,
    Path((machine, id)): Path<(String, String)>,
    Query(query): Query<AttachQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    match d
        .agent_attach(
            &machine,
            &id,
            query.cols.unwrap_or(0),
            query.rows.unwrap_or(0),
        )
        .await
    {
        Ok(handle) => ws.on_upgrade(move |socket| bridge_websocket(socket, handle)),
        Err(err) => ApiError(err).into_response(),
    }
}

async fn ssh_view(State(d): State<AppState>) -> Json<crate::control::types::SshView> {
    Json(d.ssh_view().await)
}

async fn ssh_share(
    State(d): State<AppState>,
    Json(body): Json<crate::control::types::SshShareRequest>,
) -> ApiResult<crate::control::types::SshView> {
    Ok(Json(d.ssh_share(body).await?))
}

/// A raw byte stream to a circle service over a WebSocket (binary frames),
/// e.g. ssh's `ProxyCommand agonso pipe <machine> ssh`.
async fn tunnel(
    State(d): State<AppState>,
    Path((machine, service)): Path<(String, String)>,
    ws: WebSocketUpgrade,
) -> Response {
    match d.tunnel(&machine, &service).await {
        Ok(stream) => ws.on_upgrade(move |socket| bridge_tunnel(socket, stream)),
        Err(err) => ApiError(err).into_response(),
    }
}

async fn bridge_tunnel(socket: WebSocket, stream: crate::services::tunnel::BoxDuplex) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut tx, mut rx) = socket.split();
    let (mut reader, mut writer) = tokio::io::split(stream);
    let outbound = tokio::spawn(async move {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match reader.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx
                        .send(Message::Binary(buf[..n].to_vec().into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
        let _ = tx.close().await;
    });
    while let Some(Ok(msg)) = rx.next().await {
        match msg {
            Message::Binary(bytes) => {
                if writer.write_all(&bytes).await.is_err() {
                    break;
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
    let _ = writer.shutdown().await;
    // Let the remaining output drain; the peer closes its side when done.
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), outbound).await;
}

/// WebSocket ⇄ attach handle: each binary frame is one attach message.
async fn bridge_websocket(socket: WebSocket, handle: AttachHandle) {
    let (mut tx, mut rx) = socket.split();
    let AttachHandle { mut output, input } = handle;
    let writer = tokio::spawn(async move {
        while let Some(msg) = output.recv().await {
            if tx.send(Message::Binary(msg.encode().into())).await.is_err() {
                break;
            }
        }
        let _ = tx.close().await;
    });
    while let Some(Ok(msg)) = rx.next().await {
        match msg {
            Message::Binary(bytes) => {
                if let Ok(msg) = ClientMsg::decode(&bytes) {
                    let detach = msg == ClientMsg::Detach;
                    if input.send(msg).await.is_err() || detach {
                        break;
                    }
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
    let _ = input.send(ClientMsg::Detach).await;
    writer.abort();
}

async fn get_config(State(d): State<AppState>) -> Json<crate::config::Config> {
    Json(d.config())
}

async fn patch_config(
    State(d): State<AppState>,
    Json(body): Json<ConfigPatch>,
) -> ApiResult<crate::config::Config> {
    Ok(Json(
        d.patch_config_asking(body, crate::daemon::THIS_MAC).await?,
    ))
}

async fn machine_config(
    State(d): State<AppState>,
    Path(machine): Path<String>,
) -> ApiResult<crate::config::Config> {
    Ok(Json(d.machine_config(&machine).await?))
}

async fn patch_machine_config(
    State(d): State<AppState>,
    Path(machine): Path<String>,
    Json(body): Json<ConfigPatch>,
) -> ApiResult<crate::config::Config> {
    Ok(Json(d.patch_machine_config(&machine, body).await?))
}

async fn patch_circle_config(
    State(d): State<AppState>,
    Json(body): Json<ConfigPatch>,
) -> ApiResult<Vec<crate::control::types::MachineConfigResult>> {
    Ok(Json(d.patch_circle_config(body).await?))
}

async fn shutdown(State(d): State<AppState>) -> Json<serde_json::Value> {
    let daemon = d.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        daemon.request_shutdown();
    });
    Json(serde_json::json!({"ok": true}))
}
