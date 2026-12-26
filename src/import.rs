//! Reads old Claude Code and Codex sessions one line at a time and sends only the conversation text.

use crate::{
    api::{Import, Message},
    client::{self, Client},
    redact,
};
use anyhow::{Context, Result, bail};
use memchr::memmem;
use regex::Regex;
use serde::Deserialize;
use std::{
    borrow::Cow,
    collections::HashMap,
    fs::{self, File},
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

#[derive(Default)]
struct Counts {
    files: AtomicUsize,
    bytes: AtomicUsize,
    messages: AtomicUsize,
    text: AtomicUsize,
    redacted: AtomicUsize,
    new: AtomicUsize,
    bad_lines: AtomicUsize,
    bad_files: AtomicUsize,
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
        let clean = redact::redact(&text);
        if matches!(clean, Cow::Owned(_)) && clean != text {
            counts.redacted.fetch_add(1, Relaxed);
        }
        counts.messages.fetch_add(1, Relaxed);
        counts.text.fetch_add(clean.len(), Relaxed);
        send(Message {
            project: projects.get(&folder),
            harness: if harness == Harness::Claude { "claude" } else { "codex" }.into(),
            session: session.into(),
            role: role.into(),
            at: parsed.timestamp.unwrap_or_default().into(),
            text: clean.into_owned(),
        })?;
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
    if all.is_empty() {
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
    thread::scope(|scope| {
        for _ in 0..options.threads.clamp(1, 16) {
            scope.spawn(|| {
                let (mut batch, mut size) = (Vec::new(), 0);
                while let Some((harness, path)) = all.get(next.fetch_add(1, Relaxed)) {
                    let mut lost = None;
                    let result = read_file(*harness, path, &projects, &counts, &mut |message| {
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

    let n = |count: &AtomicUsize| count.load(Relaxed);
    println!(
        "{} files, {:.1} GB, {} messages, {:.1} MB of text, {} with secrets replaced, {} new on the server, {:.1} s",
        n(&counts.files),
        n(&counts.bytes) as f64 / 1e9,
        n(&counts.messages),
        n(&counts.text) as f64 / 1e6,
        n(&counts.redacted),
        n(&counts.new),
        start.elapsed().as_secs_f64()
    );
    if n(&counts.bad_lines) + n(&counts.bad_files) > 0 {
        println!("skipped: {} damaged lines, {} damaged files", n(&counts.bad_lines), n(&counts.bad_files));
    }
    match failed.into_inner().unwrap_or_else(|e| e.into_inner()) {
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
}
