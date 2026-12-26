//! The web page. It shows the facts, the old sessions and the use of the memory, and it cannot change them.

use crate::store::{ROLE, Refused, matcher, words};
use anyhow::Result;
use axum::{
    Router,
    extract::{Path as UrlPath, Query, State},
    http::{HeaderName, HeaderValue, StatusCode, header},
    middleware::map_response,
    response::{IntoResponse, Response},
    routing::get,
};
use rusqlite::{Connection, OpenFlags, Params, params, types::ValueRef};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    collections::HashSet,
    path::Path,
    sync::{Arc, Mutex},
};
use tokio::task::spawn_blocking;

/// The page has its own connection, so that a slow request does not stop the agents.
type Db = Arc<Mutex<Connection>>;

const FILES: [(&str, &str, &[u8]); 7] = [
    ("/", "text/html; charset=utf-8", include_bytes!("../page/index.html")),
    ("/page.css", "text/css; charset=utf-8", include_bytes!("../page/page.css")),
    ("/page.js", "text/javascript; charset=utf-8", include_bytes!("../page/page.js")),
    ("/icon.svg", "image/svg+xml", include_bytes!("../page/icon.svg")),
    ("/icon.png", "image/png", include_bytes!("../page/icon.png")),
    ("/manifest.webmanifest", "application/manifest+json", include_bytes!("../page/manifest.webmanifest")),
    ("/jost.woff2", "font/woff2", include_bytes!("../page/jost.woff2")),
];

/// Old messages contain any text, so the browser must not run or load anything from them.
const HEADERS: [(HeaderName, &str); 5] = [
    (
        header::CONTENT_SECURITY_POLICY,
        "default-src 'self'; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
    ),
    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    (header::REFERRER_POLICY, "no-referrer"),
    (header::CACHE_CONTROL, "private, no-cache"),
    (HeaderName::from_static("x-robots-tag"), "noindex, nofollow"),
];

#[derive(Default, Deserialize)]
struct Ask {
    project: Option<String>,
    name: Option<String>,
    day: Option<String>,
    /// The difference between the time of the reader and UTC.
    minutes: Option<i64>,
    id: Option<i64>,
    before: Option<u8>,
    after: Option<u8>,
    q: Option<String>,
}

pub fn router(db: &Path) -> Result<Router> {
    let db = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    let mut router = Router::new().route("/data/{what}", get(data));
    for (path, kind, bytes) in FILES {
        router = router.route(path, get(move || async move { ([(header::CONTENT_TYPE, kind)], bytes) }));
    }
    Ok(router
        .layer(map_response(|mut response: Response| async move {
            response.headers_mut().extend(HEADERS.map(|(name, value)| (name, HeaderValue::from_static(value))));
            response
        }))
        .with_state(Arc::new(Mutex::new(db))))
}

async fn data(State(db): State<Db>, UrlPath(what): UrlPath<String>, Query(ask): Query<Ask>) -> Response {
    let name = what.clone();
    match spawn_blocking(move || read(&db.lock().unwrap_or_else(|e| e.into_inner()), &what, &ask)).await {
        Ok(Ok(value)) => ([(header::CONTENT_TYPE, "application/json")], value.to_string()).into_response(),
        Ok(Err(e)) if e.is::<Refused>() => (StatusCode::UNPROCESSABLE_ENTITY, e.to_string()).into_response(),
        Ok(Err(e)) => {
            eprintln!("page {name}: {e:#}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn read(db: &Connection, what: &str, ask: &Ask) -> Result<Value> {
    let zone = format!("{:+} minutes", ask.minutes.unwrap_or(0).clamp(-900, 900));
    match what {
        "facts" => rows(
            db,
            "select project, name, rev, text, terms, retired, substr(checked_at, 1, 10) checked from facts order by name, project",
            [],
        ),
        "revisions" => rows(
            db,
            "select r.rev, r.text, r.retired, substr(r.at, 1, 10) day, r.key from revisions r join facts f on f.id = r.fact_id
             where f.project = ?1 and f.name = ?2 order by r.rev desc",
            params![ask.project, ask.name],
        ),
        "days" => rows(db, "select date(at, ?1) day, project, count(*) messages from messages group by 1, 2", [zone]),
        // The first message that a user wrote tells most about a session. Sessions that an agent started come last.
        "day" => rows(
            db,
            &format!(
                "select s.id, s.messages, s.at, m.project, m.harness, m.machine,
                   substr(m.text, 1, 280) || iif(length(m.text) > 280, '…', '') text
                 from (select min(id) id, count(*) messages, min(at) at, ifnull(min(iif(role = 'user', id, null)), min(id)) first
                       from messages where at >= date(?1, '-1 day') and at < date(?1, '+2 days') and date(at, ?2) = ?1
                       group by session, project) s
                 join messages m on m.id = s.first order by ({ROLE}) = 'agent', s.messages desc"
            ),
            params![ask.day, zone],
        ),
        "session" => session(db, ask, &zone),
        "message" => rows(db, "select text from messages where id = ?1", [ask.id]),
        "search" => search(db, ask, &zone),
        "use" => rows(db, "select day, key, op, count from usage where day > date('now', '-14 days')", []),
        _ => Err(Refused(format!("there is no {what}")).into()),
    }
}

/// A part of one session: from one message, or the messages before or after it.
fn session(db: &Connection, ask: &Ask, zone: &str) -> Result<Value> {
    let session = rows(
        db,
        "select project, harness, machine, date(at, ?2) day, messages, first, last from messages m join
           (select count(*) messages, min(id) first, max(id) last from messages where session = (select session from messages where id = ?1))
         where m.id = ?1",
        params![ask.id, zone],
    )?;
    let Some(session) = session.get(0) else { return Err(Refused("there is no such message".into()).into()) };
    let (sign, order) = match (ask.before, ask.after) {
        (Some(_), _) => ("<", "desc"),
        (_, Some(_)) => (">", "asc"),
        _ => (">=", "asc"),
    };
    let messages = rows(
        db,
        &format!(
            "select * from (select id, at, harness, {ROLE} role, substr(text, 1, 6000) text, length(text) > 6000 cut from messages m
             where session = (select session from messages where id = ?1) and id {sign} ?1 order by id {order} limit 40) order by id"
        ),
        [ask.id],
    )?;
    Ok(json!({"session": session, "messages": messages}))
}

fn search(db: &Connection, ask: &Ask, zone: &str) -> Result<Value> {
    let words = words(ask.q.as_deref().unwrap_or_default());
    let project = ask.project.as_deref().filter(|p| !p.is_empty());
    for join in [" ", " OR "] {
        if words.is_empty() {
            break;
        }
        let found = rows(
            db,
            &format!(
                "select m.id, date(m.at, ?3) day, m.project, m.harness, {ROLE} role, snippet(messages_fts, 0, char(1), char(2), '…', 40) text
                 from messages_fts join messages m on m.id = messages_fts.rowid
                 where messages_fts match ?1 and (?2 is null or m.project = ?2) order by bm25(messages_fts), m.id desc limit 120"
            ),
            params![matcher(&words, join), project, zone],
        )?;
        // Agents repeat summaries. Show each one only one time.
        let mut seen = HashSet::new();
        let start = |m: &Value| -> String {
            m["text"].as_str().unwrap_or_default().chars().filter(|c| c.is_alphanumeric()).take(80).collect()
        };
        let hits: Vec<&Value> = found.as_array().into_iter().flatten().filter(|m| seen.insert(start(m))).take(40).collect();
        if !hits.is_empty() {
            return Ok(json!({"all": join == " ", "hits": hits}));
        }
    }
    Ok(json!({"all": true, "hits": []}))
}

/// Each row becomes one object with the names of the columns.
fn rows(db: &Connection, sql: &str, params: impl Params) -> Result<Value> {
    let mut statement = db.prepare_cached(sql)?;
    let names: Vec<String> = statement.column_names().map(str::to_owned).collect();
    let mut rows = statement.query(params)?;
    let mut out: Vec<Value> = vec![];
    while let Some(row) = rows.next()? {
        let mut item = Map::new();
        for (i, name) in names.iter().enumerate() {
            let value = match row.get_ref(i)? {
                ValueRef::Integer(n) => n.into(),
                ValueRef::Real(n) => n.into(),
                ValueRef::Text(text) => String::from_utf8_lossy(text).into(),
                ValueRef::Null | ValueRef::Blob(_) => Value::Null,
            };
            item.insert(name.clone(), value);
        }
        out.push(item.into());
    }
    Ok(out.into())
}
