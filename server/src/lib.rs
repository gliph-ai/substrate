//! substrate-server: the Substrate cloud (docs/architecture.md).
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

pub mod admin;
pub mod app;
pub mod auth;
pub mod aws;
pub mod domain;
pub mod files;
pub mod gliph;
pub mod appapi;
pub mod chat;
pub mod sing;
pub mod links;
pub mod mail;
pub mod mcp;
pub mod oauth;
pub mod push;
pub mod relay;
pub mod safety;
pub mod web;
pub mod worklog;
pub mod logweb;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::extract::{DefaultBodyLimit, Path};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;

pub use app::{App, AppInner};

/// The caller's address for rate limits. Behind Pushleft's edge the first
/// X-Forwarded-For hop is the client; the container is only reachable through it.
pub fn client_ip(h: &HeaderMap) -> String {
    h.get("x-forwarded-for").and_then(|v| v.to_str().ok()).and_then(|v| v.split(',').next()).map(|s| s.trim().to_string()).unwrap_or_else(|| "local".into())
}

static STATIC: &[(&str, &str, &[u8])] = &[
    ("app.css", "text/css; charset=utf-8", include_bytes!("../static/app.css")),
    ("app.js", "text/javascript; charset=utf-8", include_bytes!("../static/app.js")),
    ("favicon.svg", "image/svg+xml", include_bytes!("../static/favicon.svg")),
    ("og.png", "image/png", include_bytes!("../static/og.png")),
    ("logos/claude.svg", "image/svg+xml", include_bytes!("../static/logos/claude.svg")),
    ("logos/openai.svg", "image/svg+xml", include_bytes!("../static/logos/openai.svg")),
    ("logos/gemini.svg", "image/svg+xml", include_bytes!("../static/logos/gemini.svg")),
    ("logos/copilot.svg", "image/svg+xml", include_bytes!("../static/logos/copilot.svg")),
    ("logos/cursor.svg", "image/svg+xml", include_bytes!("../static/logos/cursor.svg")),
    ("logos/github-actions.svg", "image/svg+xml", include_bytes!("../static/logos/github-actions.svg")),
    ("logos/gitlab.svg", "image/svg+xml", include_bytes!("../static/logos/gitlab.svg")),
    ("logos/gliph.png", "image/png", include_bytes!("../static/logos/gliph.png")),
    ("logos/chimera.png", "image/png", include_bytes!("../static/logos/chimera.png")),
    ("logos/substrate.png", "image/png", include_bytes!("../static/logos/substrate.png")),
];

/// A short hash of the stylesheet and script, put in their URLs so a deploy
/// is never hidden behind the hour-long cache.
pub fn asset_v() -> &'static str {
    static V: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    V.get_or_init(|| {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        STATIC.iter().filter(|(n, _, _)| n.starts_with("app.")).for_each(|(_, _, b)| b.hash(&mut h));
        format!("{:x}", h.finish() & 0xffff_ffff)
    })
}

async fn static_file(Path(p): Path<String>) -> Response {
    match STATIC.iter().find(|(n, _, _)| *n == p) {
        Some((_, ct, b)) => ([(header::CONTENT_TYPE, *ct), (header::CACHE_CONTROL, "public, max-age=3600")], *b).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn security_headers(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let mut r = next.run(req).await;
    let h = r.headers_mut();
    h.entry(header::X_CONTENT_TYPE_OPTIONS).or_insert(HeaderValue::from_static("nosniff"));
    h.entry(header::REFERRER_POLICY).or_insert(HeaderValue::from_static("strict-origin-when-cross-origin"));
    h.entry(header::X_FRAME_OPTIONS).or_insert(HeaderValue::from_static("DENY"));
    h.entry(header::STRICT_TRANSPORT_SECURITY).or_insert(HeaderValue::from_static("max-age=31536000"));
    h.entry(header::CONTENT_SECURITY_POLICY).or_insert(HeaderValue::from_static(
        "default-src 'self'; style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; font-src https://fonts.gstatic.com; img-src 'self' data:; script-src 'self' https://challenges.cloudflare.com; frame-src https://challenges.cloudflare.com; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self' https: http://localhost:* http://127.0.0.1:*",
    ));
    r
}

pub fn router(app: App) -> Router {
    Router::new()
        .route("/", get(web::home))
        .route("/healthz", get(web::healthz))
        .route("/static/{*p}", get(static_file))
        .route("/install", get(web::install_sh))
        .route("/install.sh", get(web::install_sh))
        .route("/downloads/substrate/{*rest}", get(web::download))
        // sign-in
        .route("/login", get(web::login_get).post(auth::login_post))
        .route("/logout", post(auth::logout))
        .route("/auth/magic", get(auth::magic_get).post(auth::magic_post))
        .route("/auth/gliph", get(auth::gliph_start))
        .route("/auth/gliph/callback", get(auth::gliph_cb))
        // developer + tester pages
        .route("/projects/{pid}", get(web::project_page))
        .route("/projects/{pid}/live", get(web::project_live))
        .route("/projects/{pid}/icon", get(web::project_icon_file))
        .route("/projects/{pid}/mode", post(web::project_mode))
        .route("/projects/{pid}/settings", post(web::project_settings))
        .route("/projects/{pid}/invites", post(web::invite_create))
        .route("/projects/{pid}/invites/{iid}/revoke", post(web::invite_revoke))
        .route("/projects/{pid}/members/{aid}/trust", post(web::member_trust))
        .route("/projects/{pid}/members/{aid}/remove", post(web::member_remove))
        .route("/projects/{pid}/members/{aid}/deploy", post(web::member_deploy))
        .route("/projects/{pid}/unlink-gliph", post(web::unlink_gliph))
        .route("/projects/{pid}/delete", post(web::project_delete))
        .route("/conversations/{cid}", get(web::conversation))
        .route("/conversations/{cid}/live", get(web::conversation_live))
        .route("/conversations/{cid}/answer", post(web::answer))
        .route("/conversations/{cid}/release/{seq}", post(web::release_held))
        .route("/messages/{mid}/{action}", post(web::message_action))
        .route("/attachments/{aid}", get(web::file_session))
        .route("/files/{aid}", get(web::file_signed))
        .route("/upload/{t}", get(web::upload_get).post(web::upload_post))
        .route("/invites/{t}", get(web::invite_get).post(web::invite_post))
        .route("/connect", get(web::connect))
        .route("/connect/token", post(web::pat_create))
        .route("/connect/token/{prefix}/revoke", post(web::pat_revoke))
        .route("/pair", get(web::pair_get).post(web::pair_post))
        .route("/machines", get(web::machines))
        .route("/machines/{mid}", get(web::machine_detail))
        .route("/machines/{mid}/revoke", post(web::machine_revoke))
        .route("/projects/{pid}/bind", post(web::project_bind))
        .route("/audit", get(web::audit_page))
        // MCP + OAuth
        .route("/mcp", get(mcp::get).post(mcp::post))
        .route("/mcp/{secret}", get(chat::link_page).post(mcp::post_link))
        .route("/api/v1/auth/code", post(appapi::auth_code))
        .route("/api/v1/auth/verify", post(appapi::auth_verify))
        .route("/api/v1/auth/logout", post(appapi::auth_logout))
        .route("/api/v1/me", get(appapi::me))
        .route("/api/v1/dashboard", get(appapi::dashboard))
        .route("/api/v1/messages/{mid}/{action}", post(appapi::decide))
        .route("/api/v1/conversations/{cid}", get(appapi::conversation))
        .route("/api/v1/sessions", get(appapi::sessions))
        .route("/api/v1/sessions/{sid}", get(appapi::session).patch(appapi::session_update))
        .route("/api/v1/machines", get(appapi::machines))
        .route("/api/v1/live", get(appapi::live))
        .route("/api/v1/devices", post(appapi::device_add))
        .route("/api/v1/devices/{token}", axum::routing::delete(appapi::device_remove))
        .route("/api/v1/log/pulse", get(worklog::api_pulse))
        .route("/api/v1/log/repos", get(worklog::api_repos))
        .route("/api/v1/log/repos/{id}", get(worklog::api_repo).patch(worklog::api_repo_update))
        .route("/api/v1/log/repos/{id}/icon", post(worklog::api_repo_icon))
        .route("/api/v1/log/repos/{id}/export", get(worklog::api_export))
        .route("/api/v1/log/turns/{id}", get(worklog::api_turn))
        .route("/api/v1/log/turns/{id}/images/{n}", get(worklog::api_turn_image))
        .route("/api/v1/log/turns/{id}/resummarize", post(worklog::api_resummarize))
        .route("/api/v1/log/watch/{id}/{action}", post(worklog::api_watch))
        .route("/api/v1/log/decisions/{id}/{action}", post(worklog::api_decision))
        .route("/api/v1/log/jobs/retry-failed", post(worklog::api_retry_failed))
        .route("/api/v1/log/search", get(worklog::api_search))
        .route("/api/v1/agents", get(worklog::api_agents))
        .route("/api/v1/agents/{machine}/{pane}/{action}", post(worklog::api_agent_action))
        .route("/api/v1/agents/{machine}/{pane}/ask-files/{n}", get(worklog::api_ask_file))
        .route("/log", get(logweb::pulse_page))
        .route("/log/search", get(logweb::search_page))
        .route("/log/repos/{id}", get(logweb::repo_page))
        .route("/log/repos/{id}/icon", get(worklog::repo_icon))
        .route("/log/repos/{id}/export", get(logweb::export))
        .route("/log/repos/{id}/settings", post(logweb::repo_settings))
        .route("/log/turns/{id}", get(logweb::turn_page))
        .route("/log/turns/{id}/images/{n}", get(logweb::turn_image))
        .route("/log/turns/{id}/resummarize", post(logweb::resummarize))
        .route("/log/watch/{id}/{action}", post(logweb::watch_action))
        .route("/log/decisions/{id}/{action}", post(logweb::decision_action))
        .route("/log/jobs/retry-failed", post(logweb::retry_failed))
        .route("/agents", get(logweb::agents_page))
        .route("/agents/{machine}/{pane}/ask-files/{n}", get(logweb::ask_file))
        .route("/agents/{machine}/{pane}/{action}", post(logweb::agent_action))
        .route("/chat", get(chat::page))
        .route("/chat/live", get(chat::live))
        .route("/mcp/{secret}/live", get(chat::link_live))
        .route("/live", get(web::live))
        .route("/profile", get(web::profile).post(web::profile_post))
        .route("/accounts/{aid}/avatar", get(web::avatar))
        .route("/approvals/{mid}/{action}", post(web::approval_action))
        .route("/chat/rpc", post(chat::rpc))
        .route("/sing", post(sing::sing))
        .route("/sessions", get(links::page).post(links::create_post))
        .route("/sessions/new", get(links::new_page))
        .route("/sessions/{lid}", get(links::detail))
        .route("/sessions/{lid}/revoke", post(links::revoke_post))
        .route("/sessions/{lid}/permissions", post(links::permissions_post))
        .route("/sessions/{lid}/agent", post(links::agent_post))
        .route("/.well-known/oauth-protected-resource", get(oauth::protected_resource))
        .route("/.well-known/oauth-protected-resource/mcp", get(oauth::protected_resource))
        .route("/.well-known/oauth-authorization-server", get(oauth::auth_server))
        .route("/oauth/register", post(oauth::register))
        .route("/oauth/authorize", get(oauth::authorize).post(oauth::authorize_post))
        .route("/oauth/token", post(oauth::token_endpoint))
        // relay
        .route("/relay/pair/start", post(relay::pair_start))
        .route("/relay/pair/token", post(relay::pair_token))
        .route("/relay/token", post(relay::refresh))
        .route("/relay/ws", get(relay::ws))
        .route("/relay/report", post(relay::report))
        .route("/relay/report/attachment", post(relay::report_attachment))
        .route("/relay/attachments/{aid}", get(relay::attachment_download))
        .route("/relay/log/turns", post(worklog::ingest))
        .route("/relay/log/summary", post(worklog::summary))
        .route("/relay/log/icon", post(worklog::relay_icon))
        .route("/relay/api/whoami", get(relay::api_whoami))
        .route("/relay/api/logout", post(relay::api_logout))
        .route("/relay/api/projects", get(relay::api_projects))
        .route("/relay/api/projects/{handle}/mode", post(relay::api_mode))
        .route("/relay/api/projects/{handle}/icon", post(relay::api_icon))
        .route("/relay/api/projects/{handle}/description", post(relay::api_description))
        .route("/relay/api/approvals", get(relay::api_approvals))
        .route("/relay/api/inbox", get(relay::api_inbox))
        .route("/relay/api/messages/{mid}/{action}", post(relay::api_decide))
        // Pushleft's Admin page (src/admin.rs): signed requests only.
        .route("/_pushleft/admin/{*rest}", axum::routing::any(admin::handle))
        .fallback(|| async { (StatusCode::NOT_FOUND, web::not_found()) })
        .layer(DefaultBodyLimit::max(16 * 1024 * 1024))
        .layer(axum::middleware::from_fn(security_headers))
        .with_state(app)
}

pub async fn build(db: sqlx::PgPool, cfg: app::Config) -> anyhow::Result<App> {
    sqlx::migrate!("./migrations").run(&db).await?;
    Ok(Arc::new(AppInner {
        db,
        cfg,
        mail: mail::Mailer::from_env(),
        files: files::Files::from_env(&std::env::var("SUBSTRATE_FILES").unwrap_or_else(|_| "./data".into())),
        hub: Mutex::new(HashMap::new()),
        waiters: Mutex::new(HashMap::new()),
        limiter: app::Limiter::new(),
        gliph_out: Mutex::new(None),
        pending: Mutex::new(HashMap::new()),
        since: Mutex::new(HashMap::new()),
    }))
}

