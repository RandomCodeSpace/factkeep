//! The HTTP server and the MCP tools.

use crate::{
    api::{Find, Get, History, List, Put, Retire},
    client::Client,
    keys::{Caller, Keys},
    page,
    store::{Refused, Store},
};
use anyhow::{Context, Result};
use axum::{
    Extension, Router,
    body::{Bytes, to_bytes},
    extract::{DefaultBodyLimit, Path as UrlPath, Request, State},
    http::{StatusCode, header::AUTHORIZATION, request::Parts},
    middleware::{Next, from_fn_with_state},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use rmcp::{
    RoleServer, ServerHandler, ServiceExt,
    handler::server::wrapper::Parameters,
    model::{CallToolResult, ContentBlock},
    service::RequestContext,
    tool, tool_handler, tool_router,
    transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager},
};
use serde::Serialize;
use std::{net::SocketAddr, path::Path, sync::Arc, time::Duration};
use tokio::{net::TcpListener, task::spawn_blocking, time::timeout};

/// The same tools run in the server, or on a client that sends the calls to the server.
#[derive(Clone)]
enum Memory {
    Here(Arc<Store>),
    There(Arc<Client>),
}

type ToolResult = Result<String, CallToolResult>;

impl Memory {
    async fn call(&self, op: &'static str, args: impl Serialize, ctx: &RequestContext<RoleServer>) -> ToolResult {
        let fail = |text: String| CallToolResult::error(vec![ContentBlock::text(text)]);
        let body = serde_json::to_vec(&args).map_err(|e| fail(e.to_string()))?;
        let memory = self.clone();
        let caller = ctx.extensions.get::<Parts>().and_then(|p| p.extensions.get::<Caller>()).cloned();
        let result = spawn_blocking(move || match (memory, caller) {
            (Self::Here(store), Some(caller)) => store.call(&caller, op, &body),
            (Self::Here(_), None) => Err(Refused("no key".into()).into()),
            (Self::There(client), _) => client.call(op, &body),
        })
        .await;
        match result {
            Ok(Ok(text)) => Ok(text),
            Ok(Err(e)) if e.is::<Refused>() => Err(fail(e.to_string())),
            Ok(Err(e)) => {
                eprintln!("{op}: {e:#}");
                Err(fail("factkeep is not available. Continue without shared memory".into()))
            }
            Err(e) => Err(fail(e.to_string())),
        }
    }
}

#[tool_router]
impl Memory {
    #[tool(description = "Search the current facts of a project and the global facts")]
    async fn find(&self, Parameters(q): Parameters<Find>, ctx: RequestContext<RoleServer>) -> ToolResult {
        self.call("find", q, &ctx).await
    }
    #[tool(description = "List the names of all facts, to select by meaning when find gives nothing")]
    async fn list(&self, Parameters(q): Parameters<List>, ctx: RequestContext<RoleServer>) -> ToolResult {
        self.call("list", q, &ctx).await
    }
    #[tool(description = "Read one fact, or an old revision of it")]
    async fn get(&self, Parameters(q): Parameters<Get>, ctx: RequestContext<RoleServer>) -> ToolResult {
        self.call("get", q, &ctx).await
    }
    #[tool(
        description = "Create or update one fact. Save decisions, reasons, preferences and problems that are difficult to find again. Do not save secrets, or what the code or Git shows. To confirm that a fact is still true, put the same text again"
    )]
    async fn put(&self, Parameters(q): Parameters<Put>, ctx: RequestContext<RoleServer>) -> ToolResult {
        self.call("put", q, &ctx).await
    }
    #[tool(description = "Remove a wrong or duplicate fact from search. Its revisions stay")]
    async fn retire(&self, Parameters(q): Parameters<Retire>, ctx: RequestContext<RoleServer>) -> ToolResult {
        self.call("retire", q, &ctx).await
    }
    #[tool(description = "Search old agent sessions, for example to find why something was decided")]
    async fn history(&self, Parameters(q): Parameters<History>, ctx: RequestContext<RoleServer>) -> ToolResult {
        self.call("history", q, &ctx).await
    }
}

#[tool_handler(
    name = "factkeep",
    instructions = "Shared memory of all agents of this user. Search with find before you decide something that could be decided already. Before you finish, save new decisions, reasons and preferences with put, and correct or retire each fact that your work made wrong, for example the facts of a deleted project. Project is owner/repo from `git remote get-url origin`."
)]
impl ServerHandler for Memory {}

struct App {
    store: Arc<Store>,
    keys: Keys,
}

async fn auth(State(app): State<Arc<App>>, mut request: Request, next: Next) -> Response {
    let key = request.headers().get(AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
    match key.map(|key| app.keys.check(key)) {
        Some(Ok(Some(caller))) => {
            request.extensions_mut().insert(caller);
            next.run(request).await
        }
        Some(Err(e)) => {
            eprintln!("keys: {e:#}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
        _ => {
            // If the server closes the connection while the client still sends, the client can lose the answer.
            let _ = timeout(Duration::from_secs(2), to_bytes(request.into_body(), 64 << 10)).await;
            StatusCode::UNAUTHORIZED.into_response()
        }
    }
}

async fn call(
    State(app): State<Arc<App>>,
    Extension(caller): Extension<Caller>,
    UrlPath(op): UrlPath<String>,
    body: Bytes,
) -> Response {
    let name = op.clone();
    match spawn_blocking(move || app.store.call(&caller, &op, &body)).await {
        Ok(Ok(text)) => text.into_response(),
        Ok(Err(e)) if e.is::<Refused>() => (StatusCode::UNPROCESSABLE_ENTITY, e.to_string()).into_response(),
        Ok(Err(e)) => {
            eprintln!("{name}: {e:#}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

pub async fn serve(data: &Path, listen: SocketAddr, page: Option<SocketAddr>) -> Result<()> {
    let store = Arc::new(Store::open(&data.join("factkeep.db"))?);
    let app = Arc::new(App { store: store.clone(), keys: Keys(data.join("keys")) });
    // Each request has a key, so the host check for keyless local servers is not necessary.
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_sse_keep_alive(None)
        .disable_allowed_hosts();
    let mcp: StreamableHttpService<Memory, LocalSessionManager> =
        StreamableHttpService::new(move || Ok(Memory::Here(store.clone())), Default::default(), config);
    let router = Router::new()
        .route("/v1/{op}", post(call).layer(DefaultBodyLimit::max(8 << 20)))
        .route_service("/mcp", mcp)
        .fallback(|| async { StatusCode::NOT_FOUND })
        .layer(from_fn_with_state(app.clone(), auth))
        .route("/healthz", get(|| async { "ok" }))
        .with_state(app);
    let bind = async |address| TcpListener::bind(address).await.with_context(|| format!("cannot listen on {address}"));
    let socket = bind(listen).await?;
    println!("listening on {}", socket.local_addr()?);
    let agents = axum::serve(socket, router).with_graceful_shutdown(stop());
    let Some(address) = page else { return Ok(agents.await?) };
    let socket = bind(address).await?;
    println!("page on {}", socket.local_addr()?);
    let page = axum::serve(socket, page::router(&data.join("factkeep.db"))?).with_graceful_shutdown(stop());
    tokio::try_join!(agents, page)?;
    Ok(())
}

async fn stop() {
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        tokio::select! { _ = term.recv() => {}, _ = tokio::signal::ctrl_c() => {} }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}

/// Offers the tools on standard input and output, so that no harness must know the key.
pub async fn stdio(client: Client) -> Result<()> {
    Memory::There(Arc::new(client)).serve(rmcp::transport::stdio()).await?.waiting().await?;
    Ok(())
}
