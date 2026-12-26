//! Reads old agent sessions and sends only the conversation text. Claude Code and Codex files are read one line at a
//! time. OpenCode and T3 Code keep their messages in a SQLite database.

use crate::{
    api::{Import, Message},
    client::{self, Client},
    redact,
};
use anyhow::{Context, Result, bail};
use memchr::memmem;
use regex::Regex;
use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet, hash_map::DefaultHasher},
    fs::{self, File},
    hash::{Hash, Hasher},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};

const BATCH_BYTES: usize = 1 << 20;

#[derive(clap::Args)]
pub struct Options {
    /// Count the messages and send nothing
    #[arg(long)]
    dry_run: bool,
    /// Default: ~/.claude
    #[arg(long)]
    claude: Option<PathBuf>,
    /// Default: ~/.codex
    #[arg(long)]
    codex: Option<PathBuf>,
    /// Default: ~/.local/share/opencode/opencode.db
    #[arg(long)]
    opencode: Option<PathBuf>,
    /// Default: ~/.t3/userdata/statev2.sqlite
    #[arg(long)]
    t3: Option<PathBuf>,
    /// Files to read at the same time
    #[arg(long, default_value_t = 4)]
    threads: usize,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Harness {
    Claude,
    Codex,
}

/// Only the fields that the import needs. Serde skips the rest without a copy.
#[derive(Deserialize)]
struct Line<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
    #[serde(borrow)]
    timestamp: Option<Cow<'a, str>>,
    #[serde(borrow)]
    cwd: Option<Cow<'a, str>>,
    #[serde(rename = "isMeta", default)]
    meta: bool,
    #[serde(borrow)]
    message: Option<Body<'a>>,
    #[serde(borrow)]
    payload: Option<Body<'a>>,
}

#[derive(Deserialize)]
struct Body<'a> {
    #[serde(rename = "type", borrow)]
    kind: Option<Cow<'a, str>>,
    #[serde(borrow)]
    role: Option<Cow<'a, str>>,
    content: Option<Content>,
    #[serde(borrow)]
    cwd: Option<Cow<'a, str>>,
    git: Option<Git>,
}

#[derive(Deserialize)]
struct Git {
    repository_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Content {
    Text(String),
    Blocks(Vec<Block>),
}

#[derive(Deserialize)]
struct Block {
    #[serde(rename = "type")]
    kind: String,
    text: Option<String>,
}

/// Text that a harness puts into user messages. The user did not write it.
const INJECTED: &[&str] = &[
    "# AGENTS.md instructions",
    "<INSTRUCTIONS",
    "<codex_internal_context",
    "<command-message",
    "<command-name",
    "<environment_context",
    "<fork-boilerplate",
    "<hook_prompt",
    "<local-command",
    "<permissions",
    "<recommended_plugins",
    "<skill",
    "<system-reminder",
    "<task-notification",
    "<turn_aborted",
    "<user_instructions",
    "Background command \"",
    "Background task completed",
    "[Request interrupted",
    "Caveat: The messages below",
];

/// Blocks that a harness puts inside a message.
static INSIDE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)<oai-mem-citation>.*?(?:</oai-mem-citation>|\z)|<system-reminder>.*?(?:</system-reminder>|\z)")
        .expect("the block pattern is valid")
});

impl Content {
    fn text(self) -> String {
        let blocks = match self {
            Self::Text(text) => vec![text],
            Self::Blocks(blocks) => blocks
                .into_iter()
                .filter(|b| matches!(b.kind.as_str(), "text" | "input_text" | "output_text"))
                .filter_map(|b| b.text)
                .collect(),
        };
        let kept: Vec<&str> =
            blocks.iter().map(|b| b.trim()).filter(|b| !b.is_empty() && !INJECTED.iter().any(|i| b.starts_with(i))).collect();
        INSIDE.replace_all(&kept.join("\n"), "").trim().to_owned()
    }
}

fn has(line: &[u8], text: &str) -> bool {
    memmem::find(line, text.as_bytes()).is_some()
}

/// Most lines are tool output or internal records. This check skips them before the JSON parser.
fn is_candidate(harness: Harness, line: &[u8]) -> bool {
    match harness {
        Harness::Claude => {
            (has(line, r#""type":"user""#) || has(line, r#""type":"assistant""#))
                && (has(line, r#""type":"text""#) || has(line, r#""content":""#))
        }
        Harness::Codex => has(line, r#""response_item""#) && has(line, r#""message""#) || has(line, r#""session_meta""#),
    }
}

fn open(path: &Path) -> Result<Box<dyn BufRead>> {
    let file = File::open(path)?;
    Ok(if path.extension().is_some_and(|e| e == "zst") {
        Box::new(BufReader::with_capacity(1 << 17, zstd::stream::read::Decoder::new(file)?))
    } else {
        Box::new(BufReader::with_capacity(1 << 17, file))
    })
}

fn files(folder: &Path, harness: Harness, out: &mut Vec<(Harness, PathBuf)>) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let (path, Ok(kind)) = (entry.path(), entry.file_type()) else { continue };
        let name = entry.file_name().to_string_lossy().into_owned();
        if kind.is_dir() {
            files(&path, harness, out);
        } else if kind.is_file() && (name.ends_with(".jsonl") || name.ends_with(".jsonl.zst")) {
            out.push((harness, path));
        }
    }
}

/// Finds the project for the folder of a session. Many old folders do not exist now.
#[derive(Default)]
struct Projects {
    by_folder: HashMap<String, String>,
    /// Repository name to `owner/repo`, from folders that still exist.
    by_name: HashMap<String, String>,
}

impl Projects {
    fn learn(&mut self, folder: &str, remote: Option<&str>) {
        if self.by_folder.contains_key(folder) {
            return;
        }
        if let Some(project) = remote.and_then(client::repo_name).or_else(|| client::git_project(folder)) {
            if let Some((_, repo)) = project.split_once('/') {
                self.by_name.insert(repo.to_owned(), project.clone());
            }
            self.by_folder.insert(folder.to_owned(), project);
        }
    }

    fn get(&self, folder: &str) -> String {
        if let Some(project) = self.by_folder.get(folder) {
            return project.clone();
        }
        let mut parts = folder.rsplit(['/', '\\']);
        parts.find_map(|part| self.by_name.get(&part.to_lowercase()).cloned()).unwrap_or_else(|| client::local_project(folder))
    }
}

/// Reads only the start of a file to find its folder and its Git remote.
fn first_folder(path: &Path) -> Option<(String, Option<String>)> {
    let mut reader = open(path).ok()?;
    let mut line = Vec::new();
    for _ in 0..30 {
        line.clear();
        if reader.read_until(b'\n', &mut line).ok()? == 0 {
            return None;
        }
        if !has(&line, r#""cwd""#) {
            continue;
        }
        let Ok(line) = serde_json::from_slice::<Line>(&line) else { continue };
        if let Some(cwd) = line.cwd {
            return Some((cwd.into_owned(), None));
        }
        if let Some(Body { cwd: Some(cwd), git, .. }) = line.payload {
            return Some((cwd.into_owned(), git.and_then(|g| g.repository_url)));
        }
    }
    None
}

/// The queries for the databases: the table that must exist, and a query for harness, folder, session, role, author,
/// time and text. A program can have an old and a new form of the same data.
const OPENCODE: &[(&str, &str)] = &[
    (
        "part",
        "select 'opencode', s.directory, s.id, json_extract(m.data, '$.role'), iif(s.parent_id is null, 'user', 'agent'),
           strftime('%Y-%m-%dT%H:%M:%fZ', p.time_created / 1000.0, 'unixepoch'), json_extract(p.data, '$.text')
         from part p join message m on m.id = p.message_id join session s on s.id = p.session_id
         where json_extract(p.data, '$.type') = 'text' and json_extract(p.data, '$.synthetic') is null
         order by s.time_created, s.id, p.time_created, p.id",
    ),
    (
        "session_message",
        "select 'opencode', s.directory, s.id, m.type, iif(s.parent_id is null, 'user', 'agent'),
           strftime('%Y-%m-%dT%H:%M:%fZ', m.time_created / 1000.0, 'unixepoch'),
           iif(m.type = 'user', json_extract(m.data, '$.text'), (select group_concat(json_extract(value, '$.text'), char(10))
             from json_each(m.data, '$.content') where json_extract(value, '$.type') = 'text'))
         from session_message m join session_v2 s on s.id = m.session_id
         where m.type in ('user', 'assistant') order by s.time_created, s.id, m.seq",
    ),
];
const T3: &[(&str, &str)] = &[(
    "orchestration_v2_projection_messages",
    "select t.default_provider, p.workspace_root, t.thread_id, m.role, json_extract(m.payload_json, '$.createdBy'),
       m.created_at, json_extract(m.payload_json, '$.text')
     from orchestration_v2_projection_messages m join orchestration_v2_projection_threads t on t.thread_id = m.thread_id
     left join projection_projects p on p.project_id = t.project_id
     where not m.streaming order by t.created_at, t.thread_id, m.created_at, m.rowid",
)];

/// The messages that this run read. T3 Code keeps a copy of most messages of the other programs, with a time that
/// differs by some seconds, and sometimes with other words before a prompt.
#[derive(Default)]
struct Known(HashMap<u64, Vec<i64>>);

impl Known {
    const END: usize = 100;

    /// The end of a text, and if it is long enough to be the same message at any time.
    fn end(text: &str) -> (u64, bool) {
        let mut hash = DefaultHasher::new();
        let mut length = 0;
        for c in text.chars().rev().filter(|c| c.is_alphanumeric()).take(Self::END) {
            c.hash(&mut hash);
            length += 1;
        }
        (hash.finish(), length == Self::END)
    }

    /// Returns false if the message is a copy.
    fn add(&mut self, at: &str, text: &str) -> bool {
        let ((end, long), at) = (Self::end(text), seconds(at));
        let times = self.0.entry(end).or_default();
        let new = !times.iter().any(|time| long || (time - at).abs() < 600);
        times.push(at);
        new
    }
}

/// The seconds of a time such as `2026-01-31T10:20:30Z`, from a fixed start.
fn seconds(at: &str) -> i64 {
    let n = |from: usize, to: usize| at.get(from..to).and_then(|part| part.parse::<i64>().ok()).unwrap_or(0);
    // The year starts in March, so that a leap day is its last day.
    let (year, month) = if n(5, 7) < 3 { (n(0, 4) - 1, n(5, 7) + 9) } else { (n(0, 4), n(5, 7) - 3) };
    let days = year * 365 + year / 4 - year / 100 + year / 400 + (month * 153 + 2) / 5 + n(8, 10);
    ((days * 24 + n(11, 13)) * 60 + n(14, 16)) * 60 + n(17, 19)
}

/// Reads the messages of one database that the other sources do not have.
fn read_database(
    path: &Path,
    queries: &[(&str, &str)],
    projects: &mut Projects,
    known: &mut Known,
    counts: &Counts,
) -> Result<Vec<Message>> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_secs(5))?;
    let (mut out, mut folders) = (vec![], HashSet::new());
    for (table, query) in queries {
        if !db.query_row("select exists(select 1 from sqlite_master where name = ?1)", [table], |r| r.get(0))? {
            continue;
        }
        let mut statement = db.prepare(query)?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let field = |i| Ok::<_, rusqlite::Error>(row.get::<_, Option<String>>(i)?.unwrap_or_default());
            let (harness, folder, role, author, at) = (field(0)?, field(1)?, field(3)?, field(4)?, field(5)?);
            let harness = if harness.starts_with("codex") { "codex" } else { harness.trim_end_matches("Agent") };
            // A prompt that one agent wrote for a different agent.
            let role = if role == "user" && author == "agent" { "agent" } else { &role };
            let text = Content::Text(field(6)?).text();
            if text.is_empty() {
                continue;
            }
            if !known.add(&at, &text) {
                counts.copies.fetch_add(1, Relaxed);
                continue;
            }
            if !folders.contains(&folder) {
                projects.learn(&folder, None);
                folders.insert(folder.clone());
            }
            out.push(counts.message(projects, harness, &folder, &field(2)?, role, &at, &text));
        }
    }
    Ok(out)
}

#[derive(Default)]
struct Counts {
    copies: AtomicUsize,
    files: AtomicUsize,
    bytes: AtomicUsize,
    messages: AtomicUsize,
    text: AtomicUsize,
    redacted: AtomicUsize,
    new: AtomicUsize,
    bad_lines: AtomicUsize,
    bad_files: AtomicUsize,
}

impl Counts {
    /// Removes the secrets of a message and counts it.
    #[allow(clippy::too_many_arguments)]
    fn message(
        &self,
        projects: &Projects,
        harness: &str,
        folder: &str,
        session: &str,
        role: &str,
        at: &str,
        text: &str,
    ) -> Message {
        let clean = redact::redact(text);
        if clean != text {
            self.redacted.fetch_add(1, Relaxed);
        }
        self.messages.fetch_add(1, Relaxed);
        self.text.fetch_add(clean.len(), Relaxed);
        Message {
            project: projects.get(folder),
            harness: harness.into(),
            session: session.into(),
            role: role.into(),
            at: at.into(),
            text: clean.into_owned(),
        }
    }
}

fn read_file(
    harness: Harness,
    path: &Path,
    projects: &Projects,
    counts: &Counts,
    send: &mut dyn FnMut(Message) -> Result<()>,
) -> Result<()> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let session = name.split('.').next().unwrap_or_default();
    let mut reader = open(path)?;
    let (mut line, mut folder) = (Vec::new(), String::new());
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line).with_context(|| format!("cannot read {}", path.display()))?;
        if read == 0 {
            return Ok(());
        }
        counts.bytes.fetch_add(read, Relaxed);
        if !is_candidate(harness, &line) {
            continue;
        }
        let Ok(parsed) = serde_json::from_slice::<Line>(&line) else {
            counts.bad_lines.fetch_add(1, Relaxed);
            continue;
        };
        let body = match (harness, parsed.kind.as_ref()) {
            (Harness::Claude, "user" | "assistant") if !parsed.meta => parsed.message,
            (Harness::Codex, "response_item") => parsed.payload.filter(|p| p.kind.as_deref() == Some("message")),
            (Harness::Codex, "session_meta") => {
                if let Some(cwd) = parsed.payload.and_then(|p| p.cwd) {
                    folder = cwd.into_owned();
                }
                None
            }
            _ => None,
        };
        if let Some(cwd) = parsed.cwd {
            folder = cwd.into_owned();
        }
        let Some(Body { role: Some(role), content: Some(content), .. }) = body else { continue };
        if role != "user" && role != "assistant" {
            continue;
        }
        let text = content.text();
        if text.is_empty() {
            continue;
        }
        let harness = if harness == Harness::Claude { "claude" } else { "codex" };
        send(counts.message(projects, harness, &folder, session, &role, &parsed.timestamp.unwrap_or_default(), &text))?;
    }
}

fn upload(client: &Client, batch: &mut Vec<Message>, counts: &Counts) -> Result<()> {
    if batch.is_empty() {
        return Ok(());
    }
    let body = serde_json::to_vec(&Import { messages: std::mem::take(batch) })?;
    for wait in [1, 4, 0] {
        match client.call("import", &body) {
            Ok(answer) => {
                let new = answer.split(' ').next().and_then(|n| n.parse().ok()).context("the server sent a bad answer")?;
                counts.new.fetch_add(new, Relaxed);
                return Ok(());
            }
            Err(e) if wait == 0 => return Err(e),
            Err(_) => thread::sleep(Duration::from_secs(wait)),
        }
    }
    Ok(())
}

pub fn run(options: &Options) -> Result<()> {
    let start = Instant::now();
    let home = client::home()?;
    let claude = options.claude.clone().unwrap_or_else(|| home.join(".claude"));
    let codex = options.codex.clone().unwrap_or_else(|| home.join(".codex"));
    let mut all = Vec::new();
    files(&claude.join("projects"), Harness::Claude, &mut all);
    for folder in ["sessions", "archived_sessions"] {
        files(&codex.join(folder), Harness::Codex, &mut all);
    }
    let opencode = options.opencode.clone().unwrap_or_else(|| home.join(".local/share/opencode/opencode.db"));
    let t3 = options.t3.clone().unwrap_or_else(|| home.join(".t3/userdata/statev2.sqlite"));
    // T3 Code is last, because it has copies of the messages of all others.
    let databases: Vec<_> = [(opencode, OPENCODE), (t3, T3)].into_iter().filter(|(path, _)| path.is_file()).collect();
    if all.is_empty() && databases.is_empty() {
        bail!("there are no sessions in {} or {}", claude.display(), codex.display());
    }
    let client = if options.dry_run { None } else { Some(Client::new(Duration::from_secs(60))?) };

    let mut projects = Projects::default();
    for (_, path) in &all {
        if let Some((folder, remote)) = first_folder(path) {
            projects.learn(&folder, remote.as_deref());
        }
    }

    let (counts, next, failed) = (Counts::default(), AtomicUsize::new(0), Mutex::new(None));
    let known = Mutex::new(Known::default());
    thread::scope(|scope| {
        for _ in 0..options.threads.clamp(1, 16) {
            scope.spawn(|| {
                let (mut batch, mut size) = (Vec::new(), 0);
                while let Some((harness, path)) = all.get(next.fetch_add(1, Relaxed)) {
                    let mut lost = None;
                    let result = read_file(*harness, path, &projects, &counts, &mut |message| {
                        known.lock().unwrap_or_else(|e| e.into_inner()).add(&message.at, &message.text);
                        let Some(client) = &client else { return Ok(()) };
                        size += message.text.len() + 200;
                        batch.push(message);
                        if size >= BATCH_BYTES {
                            size = 0;
                            upload(client, &mut batch, &counts).inspect_err(|e| lost = Some(format!("{e:#}")))?;
                        }
                        Ok(())
                    });
                    if let Some(e) = lost {
                        // Stop all threads. The next run continues, because the server skips known messages.
                        next.store(all.len(), Relaxed);
                        *failed.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
                        return;
                    }
                    if let Err(e) = result {
                        eprintln!("{e:#}");
                        counts.bad_files.fetch_add(1, Relaxed);
                    }
                    counts.files.fetch_add(1, Relaxed);
                }
                if let Some(client) = &client
                    && let Err(e) = upload(client, &mut batch, &counts)
                {
                    *failed.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("{e:#}"));
                }
            });
        }
    });

    let (mut known, mut failed) =
        (known.into_inner().unwrap_or_else(|e| e.into_inner()), failed.into_inner().unwrap_or_else(|e| e.into_inner()));
    for (path, queries) in databases {
        if failed.is_some() {
            break;
        }
        let messages = match read_database(&path, queries, &mut projects, &mut known, &counts) {
            Ok(messages) => messages,
            Err(e) => {
                eprintln!("cannot read {}: {e:#}", path.display());
                counts.bad_files.fetch_add(1, Relaxed);
                continue;
            }
        };
        println!("{} new messages in {}", messages.len(), path.display());
        counts.files.fetch_add(1, Relaxed);
        let Some(client) = &client else { continue };
        let (mut batch, mut size) = (Vec::new(), 0);
        for message in messages {
            size += message.text.len() + 200;
            batch.push(message);
            if size >= BATCH_BYTES {
                size = 0;
                failed = failed.or(upload(client, &mut batch, &counts).err().map(|e| format!("{e:#}")));
            }
        }
        failed = failed.or(upload(client, &mut batch, &counts).err().map(|e| format!("{e:#}")));
    }

    let n = |count: &AtomicUsize| count.load(Relaxed);
    println!(
        "{} files, {:.1} GB, {} messages, {:.1} MB of text, {} with secrets replaced, {} copies left out, {} new on the server, {:.1} s",
        n(&counts.files),
        n(&counts.bytes) as f64 / 1e9,
        n(&counts.messages),
        n(&counts.text) as f64 / 1e6,
        n(&counts.redacted),
        n(&counts.copies),
        n(&counts.new),
        start.elapsed().as_secs_f64()
    );
    if n(&counts.bad_lines) + n(&counts.bad_files) > 0 {
        println!("skipped: {} damaged lines, {} damaged files", n(&counts.bad_lines), n(&counts.bad_files));
    }
    match failed {
        Some(e) => bail!("the import stopped: {e}. Run it again to continue"),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn messages(harness: Harness, lines: &str) -> Vec<Message> {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("s1.jsonl.zst");
        fs::write(&path, zstd::encode_all(lines.as_bytes(), 1).unwrap()).unwrap();
        let mut projects = Projects::default();
        projects.learn("/gone/a", Some("https://github.com/Me/App.git"));
        let mut out = vec![];
        read_file(harness, &path, &projects, &Counts::default(), &mut |m| {
            out.push(m);
            Ok(())
        })
        .unwrap();
        out
    }

    #[test]
    fn keeps_only_conversation_text() {
        let claude = messages(
            Harness::Claude,
            r#"{"type":"user","timestamp":"2026-01-01T00:00:00Z","cwd":"/gone/worktrees/app/t3-1","message":{"role":"user","content":"Ship it"}}
{"type":"user","cwd":"/x","message":{"role":"user","content":[{"type":"tool_result","content":[{"type":"text","text":"tool output"}]}]}}
{"type":"assistant","cwd":"/x","message":{"role":"assistant","content":[{"type":"thinking","thinking":"hm"},{"type":"text","text":"Done, password=abcd1234efgh"}]}}
{"type":"user","isMeta":true,"message":{"role":"user","content":"meta"}}
{"type":"user","message":{"role":"user","content":"<task-notification>x"}}
{"type":"user","message":{"role":"user","content":"half
"#,
        );
        let seen: Vec<_> = claude.iter().map(|m| (m.project.as_str(), m.role.as_str(), m.text.as_str())).collect();
        assert_eq!(seen, [("me/app", "user", "Ship it"), ("local/x", "assistant", "Done, password=[redacted]")]);

        let codex = messages(
            Harness::Codex,
            r##"{"type":"session_meta","payload":{"cwd":"/gone/a","git":{"repository_url":"x"}}}
{"type":"response_item","timestamp":"t","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"rules"}]}}
{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"# AGENTS.md instructions for x"},{"type":"input_text","text":"Fix the message"}]}}
{"type":"response_item","payload":{"type":"function_call_output","output":"\"message\""}}
{"type":"event_msg","payload":{"type":"agent_message","message":"Fixed"}}
{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Fixed\n<oai-mem-citation>\nx\n</oai-mem-citation>"}]}}
"##,
        );
        let seen: Vec<_> = codex.iter().map(|m| (m.project.as_str(), m.session.as_str(), m.text.as_str())).collect();
        assert_eq!(seen, [("me/app", "s1", "Fix the message"), ("me/app", "s1", "Fixed")]);
    }

    #[test]
    fn reads_databases_and_leaves_out_copies() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.db");
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                r#"
create table session(id, directory, parent_id, time_created);
create table message(id, data);
create table part(id, message_id, session_id, time_created, data);
insert into session values('o1', '/gone/app', null, 1), ('o2', '/gone/app', 'o1', 2);
insert into message values('m1', '{"role":"user"}'), ('m2', '{"role":"assistant"}'), ('m3', '{"role":"user"}');
insert into part values
  ('p1', 'm1', 'o1', 1767225600000, '{"type":"text","text":"Select a color"}'),
  ('p2', 'm1', 'o1', 1767225600001, '{"type":"text","synthetic":true,"text":"file content"}'),
  ('p3', 'm2', 'o1', 1767225601000, '{"type":"reasoning","text":"hm"}'),
  ('p4', 'm2', 'o1', 1767225602000, '{"type":"text","text":"Yellow"}'),
  ('p5', 'm3', 'o2', 1767225603000, '{"type":"text","text":"Check the color"}');
create table projection_projects(project_id, workspace_root);
create table orchestration_v2_projection_threads(thread_id, project_id, default_provider, created_at);
create table orchestration_v2_projection_messages(thread_id, role, streaming, created_at, payload_json);
insert into projection_projects values('p', '/gone/app');
insert into orchestration_v2_projection_threads values('t1', 'p', 'claudeAgent', '1');
insert into orchestration_v2_projection_messages values
  ('t1', 'user', 0, '2026-01-01T00:00:09.000Z', '{"createdBy":"user","text":"Yellow"}'),
  ('t1', 'user', 0, '2026-01-01T03:00:00.000Z', '{"createdBy":"user","text":"Yellow"}'),
  ('t1', 'user', 0, '2026-01-01T03:00:01.000Z', '{"createdBy":"agent","text":"Background command \"x\" ended"}'),
  ('t1', 'user', 0, '2026-01-01T03:00:02.000Z', '{"createdBy":"agent","text":"Do this task"}'),
  ('t1', 'assistant', 1, '2026-01-01T03:00:03.000Z', '{"createdBy":"agent","text":"Not comple"}');
"#,
            )
            .unwrap();
        let (mut projects, mut known, counts) = (Projects::default(), Known::default(), Counts::default());
        projects.learn("/gone/a", Some("https://github.com/Me/App.git"));
        let mut read = |queries| -> Vec<_> {
            let all = read_database(&path, queries, &mut projects, &mut known, &counts).unwrap();
            assert!(all.iter().all(|m| m.project == "me/app"));
            all.into_iter().map(|m| (m.harness, m.session, m.role, m.at, m.text)).collect()
        };
        let row = |harness: &str, session: &str, role: &str, at: &str, text: &str| {
            (harness.to_owned(), session.to_owned(), role.to_owned(), format!("2026-01-01T{at}Z"), text.to_owned())
        };
        assert_eq!(
            read(OPENCODE),
            [
                row("opencode", "o1", "user", "00:00:00.000", "Select a color"),
                row("opencode", "o1", "assistant", "00:00:02.000", "Yellow"),
                row("opencode", "o2", "agent", "00:00:03.000", "Check the color"),
            ]
        );
        assert_eq!(
            read(T3),
            [row("claude", "t1", "user", "03:00:00.000", "Yellow"), row("claude", "t1", "agent", "03:00:02.000", "Do this task"),]
        );
        assert_eq!(counts.copies.load(Relaxed), 1);
    }

    #[test]
    fn finds_copies_by_time_or_by_a_long_end() {
        let mut known = Known::default();
        let long = "A long answer with many words. ".repeat(6);
        assert!(known.add("2026-02-28T23:59:50Z", "Go"));
        assert!(!known.add("2026-03-01T00:00:10.123Z", "Go!"));
        assert!(known.add("2026-03-01T01:00:00Z", "Go"));
        assert!(known.add("2026-01-01T00:00:00Z", &long));
        assert!(!known.add("2026-09-01T00:00:00Z", &format!("[T3 Code: from an agent]\n{long}")));
        assert_eq!(seconds("2028-03-01T00:00:00Z") - seconds("2028-02-28T00:00:00Z"), 2 * 86400);
        assert_eq!(seconds("2027-01-01T00:00:01Z") - seconds("2026-12-31T23:59:59Z"), 2);
    }
}
