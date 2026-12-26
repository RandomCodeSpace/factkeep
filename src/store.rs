//! Facts and history in one SQLite file. All rules about facts are here.

use crate::{
    api::{Find, Get, History, Hook, Import, List, Put, Retire},
    keys::Caller,
    redact,
};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write,
    path::Path,
    sync::{Mutex, MutexGuard},
};

const GLOBAL: &str = "global";
const MAX_FACT_BYTES: usize = 2000;
/// The first line of a fact is the fact itself. The web page shows only this line.
const MAX_LINE: usize = 120;
const FIND_BYTES: usize = 3000;
const HOOK_BYTES: usize = 1500;
const MESSAGE_BYTES: usize = 6000;
/// A prompt gets a fact only from this score. Measured with real prompts, see DESIGN.md.
const HOOK_SCORE: f64 = 2.75;
/// Below this score, a fact is not worth a place in a search result.
const FIND_SCORE: f64 = 1.5;
/// Two facts are similar if they share this part of their words. Measured with real facts, see DESIGN.md.
const SIMILAR: f64 = 0.4;
const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%SZ','now')";

const SCHEMA: &str = "
create table facts(
  id integer primary key, project text not null, name text not null, rev integer not null,
  text text not null, terms text not null, retired integer not null, checked_at text not null,
  unique(project, name));
create table revisions(
  fact_id integer not null references facts(id), rev integer not null, text text not null, terms text not null,
  retired integer not null, at text not null, key text not null, primary key(fact_id, rev)) without rowid;
create virtual table facts_fts using fts5(
  name, text, terms, content='facts', content_rowid='id', tokenize='porter unicode61');
create trigger facts_insert after insert on facts begin
  insert into facts_fts(rowid, name, text, terms) values(new.id, new.name, new.text, new.terms); end;
create trigger facts_update after update of text, terms on facts begin
  insert into facts_fts(facts_fts, rowid, name, text, terms) values('delete', old.id, old.name, old.text, old.terms);
  insert into facts_fts(rowid, name, text, terms) values(new.id, new.name, new.text, new.terms); end;
create table messages(
  id integer primary key, hash blob not null unique, project text not null, machine text not null,
  harness text not null, session text not null, role text not null, at text not null, text text not null);
create index messages_session on messages(session, id);
create index messages_project on messages(project);
create virtual table messages_fts using fts5(
  text, content='messages', content_rowid='id', tokenize='porter unicode61');
create table usage(day text not null, key text not null, op text not null, count integer not null,
  primary key(day, key, op)) without rowid;
pragma user_version = 1;";

/// A request that the server understood and refused. The agent sees the text.
#[derive(Debug)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Refused {}

macro_rules! refuse { ($($t:tt)*) => { return Err(Refused(format!($($t)*)).into()) } }

struct Fact {
    id: i64,
    project: String,
    name: String,
    rev: i64,
    text: String,
    terms: String,
    retired: bool,
    checked: String,
}

/// How well a fact agrees with a text.
struct Related {
    id: i64,
    score: f64,
    /// The part of the text that the fact also contains, from 0 to 1.
    share: f64,
}

/// Agents also send messages with the role "user" to other agents.
pub const ROLE: &str = "case when m.role = 'user' and (m.text like '[T3 Code: the agent%' or m.text like 'Delegated task%'
    or m.text like 'You are a subagent%' or m.text like 'Act as the % sub-agent%' or m.text like '[Workflow harness%'
    or m.text like 'This session is being continued%') then 'agent' else m.role end";

const FACT: &str = "f.id, f.project, f.name, f.rev, f.text, f.terms, f.retired, substr(f.checked_at, 1, 10)";

impl Fact {
    fn from_row(r: &Row) -> rusqlite::Result<Self> {
        Ok(Self {
            id: r.get(0)?,
            project: r.get(1)?,
            name: r.get(2)?,
            rev: r.get(3)?,
            text: r.get(4)?,
            terms: r.get(5)?,
            retired: r.get(6)?,
            checked: r.get(7)?,
        })
    }

    fn head(&self) -> String {
        let global = if self.project == GLOBAL { " global" } else { "" };
        let retired = if self.retired { " RETIRED" } else { "" };
        format!("{} [rev {}{global}{retired}, checked {}]", self.name, self.rev, self.checked)
    }
}

/// Writes complete facts until the limit. A fact that does not fit gives only its name.
fn show(facts: &[Fact], limit: usize) -> String {
    let mut out = String::new();
    for fact in facts {
        let head = fact.head();
        if out.len() + head.len() + fact.text.len() + 3 <= limit {
            let _ = writeln!(out, "{head}: {}", fact.text);
        } else {
            let _ = writeln!(out, "{head}: too long for this result, use get");
        }
    }
    out
}

const COMMON: &str = " a about after again all also am an and any are as at be been before but by can could did do does \
    done for from get go good had has have here how i if in into is it its just let like make me more my need new no not now \
    of ok on one only or other our out please see should so some still sure than that the them then there these they this to \
    too up us use very want was we were what when where which who why will with work would yes you your ";

/// Unique words in lower case, without common words. A joined word such as `agent-mem` stays one phrase.
pub fn words(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    text.split(|c: char| !c.is_alphanumeric() && !"-_.".contains(c))
        .map(|w| w.trim_matches(['-', '_', '.']).to_lowercase())
        .filter(|w| w.len() > 1 && !COMMON.contains(&format!(" {w} ")))
        .filter(|w| seen.insert(w.clone()))
        .take(40)
        .collect()
}

/// The words contain only letters, digits and `-_.`, so quotes are sufficient for FTS5.
pub fn matcher(words: &[String], join: &str) -> String {
    words.iter().map(|w| format!("\"{w}\"")).collect::<Vec<_>>().join(join)
}

fn cut(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let end = (0..=limit).rev().find(|&i| text.is_char_boundary(i)).unwrap_or(0);
    format!("{}… ({} more bytes)", &text[..end], text.len() - end)
}

fn project_name(name: &str) -> Result<String> {
    let name = name.trim().to_lowercase();
    let valid = name.len() <= 200 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b));
    if name == GLOBAL || valid && name.contains('/') {
        return Ok(name);
    }
    refuse!("project must be `owner/repo` from `git remote get-url origin`, or `global`")
}

/// The project that this key can use, if it can use the given one.
fn permitted(caller: &Caller, project: &str) -> Result<String> {
    let project = project_name(project)?;
    match &caller.project {
        Some(only) if *only != project => refuse!("this key opens only the project {only}"),
        _ => Ok(project),
    }
}

/// Facts from `global` belong to each search, except for a key with one project.
fn shared(caller: &Caller) -> &'static str {
    if caller.project.is_some() { "" } else { GLOBAL }
}

pub struct Store {
    write: Mutex<Connection>,
    read: Mutex<Connection>,
    /// Facts that a hook already gave to a session, so that it does not repeat them.
    given: Mutex<HashMap<String, HashSet<(i64, i64)>>>,
    /// How rare a word is in all old messages.
    rarity: Mutex<HashMap<String, f64>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn connect(path: &Path) -> Result<Connection> {
    let db = Connection::open(path)?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    db.execute_batch("pragma journal_mode = wal; pragma synchronous = normal; pragma foreign_keys = on;")?;
    db.set_prepared_statement_cache_capacity(64);
    Ok(db)
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let write = connect(path)?;
        match write.query_row("pragma user_version", [], |r| r.get(0))? {
            0 => write.execute_batch(&format!("begin; {SCHEMA} commit;"))?,
            1 => {}
            other => anyhow::bail!("this program does not know database version {other}"),
        }
        Ok(Self { write: Mutex::new(write), read: Mutex::new(connect(path)?), given: Mutex::default(), rarity: Mutex::default() })
    }

    pub fn call(&self, caller: &Caller, op: &str, body: &[u8]) -> Result<String> {
        fn parse<T: DeserializeOwned>(body: &[u8]) -> Result<T> {
            serde_json::from_slice(body).map_err(|e| Refused(format!("bad request: {e}")).into())
        }
        let (out, hit) = match op {
            "find" => self.find(caller, parse(body)?)?,
            "list" => self.list(caller, parse(body)?)?,
            "get" => (self.get(caller, parse(body)?)?, true),
            "put" => (self.put(caller, parse(body)?)?, true),
            "retire" => (self.retire(caller, parse(body)?)?, true),
            "history" => self.history(caller, parse(body)?)?,
            "hook" => self.hook(caller, parse(body)?)?,
            "import" => (self.import(caller, parse(body)?)?, true),
            "status" => return self.status(caller),
            _ => refuse!("unknown operation {op}"),
        };
        let op = if hit { op.to_owned() } else { format!("{op} (empty)") };
        lock(&self.write)
            .prepare_cached("insert into usage values(date('now'), ?1, ?2, 1) on conflict do update set count = count + 1")?
            .execute([&caller.name, &op])?;
        Ok(out)
    }

    fn known(db: &Connection, project: &str) -> Result<bool> {
        Ok(project == GLOBAL
            || db
                .prepare_cached(
                    "select exists(select 1 from facts where project = ?1) or exists(select 1 from messages where project = ?1)",
                )?
                .query_row([project], |r| r.get(0))?)
    }

    fn check_known(db: &Connection, caller: &Caller, project: &str) -> Result<()> {
        if caller.project.is_some() || Self::known(db, project)? {
            return Ok(());
        }
        let known: Vec<String> = db
            .prepare("select project from facts union select project from messages where project not like 'local/%' limit 60")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        refuse!("unknown project {project}. Known: {}. For a new project, use put with new_project", known.join(", "))
    }

    fn find(&self, caller: &Caller, q: Find) -> Result<(String, bool)> {
        let project = permitted(caller, &q.project)?;
        let db = lock(&self.read);
        Self::check_known(&db, caller, &project)?;
        let mut words = words(&q.query);
        if words.is_empty() {
            words = q.query.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect();
        }
        if words.is_empty() {
            refuse!("query must contain a word");
        }
        let limit = q.limit.unwrap_or(3).clamp(1, 20);
        let facts: Vec<Fact> = db
            .prepare_cached(&format!(
                "select {FACT} from facts_fts join facts f on f.id = facts_fts.rowid
                 where facts_fts match ?1 and not f.retired and f.project in (?2, ?3)
                 order by bm25(facts_fts, 4.0, 1.0, 3.0), f.id limit ?4"
            ))?
            .query_map(params![matcher(&words, " "), project, shared(caller), limit], Fact::from_row)?
            .collect::<Result<_, _>>()?;
        if !facts.is_empty() {
            return Ok((show(&facts, FIND_BYTES), true));
        }
        let near = self.related(&db, &project, shared(caller), &words, |r| r.score >= FIND_SCORE, limit as usize)?;
        if !near.is_empty() {
            return Ok((format!("No fact has all words. The nearest facts:\n{}", show(&near, FIND_BYTES)), true));
        }
        Ok(("No fact matches. Try list, or history for old sessions.".into(), false))
    }

    fn list(&self, caller: &Caller, q: List) -> Result<(String, bool)> {
        let project = permitted(caller, &q.project)?;
        let db = lock(&self.read);
        Self::check_known(&db, caller, &project)?;
        let order = if q.oldest == Some(true) { "f.checked_at, f.id" } else { "f.project = 'global', f.name" };
        let facts: Vec<Fact> = db
            .prepare_cached(&format!(
                "select {FACT} from facts f where not f.retired and f.project in (?1, ?2) order by {order} limit 500"
            ))?
            .query_map([&project, shared(caller)], Fact::from_row)?
            .collect::<Result<_, _>>()?;
        let out: String = facts.iter().map(|f| f.head() + "\n").collect();
        Ok(if out.is_empty() { ("No facts yet.".into(), false) } else { (out, true) })
    }

    fn one(db: &Connection, project: &str, name: &str) -> Result<Option<Fact>> {
        Ok(db
            .prepare_cached(&format!("select {FACT} from facts f where project = ?1 and name = ?2"))?
            .query_row([project, name], Fact::from_row)
            .optional()?)
    }

    fn get(&self, caller: &Caller, q: Get) -> Result<String> {
        let project = permitted(caller, &q.project)?;
        let db = lock(&self.read);
        let name = q.name.trim().to_lowercase();
        let mut found = Self::one(&db, &project, &name)?;
        if found.is_none() && !shared(caller).is_empty() {
            found = Self::one(&db, GLOBAL, &name)?;
        }
        let Some(fact) = found else {
            Self::check_known(&db, caller, &project)?;
            refuse!("there is no fact {name} in {project}. Use list to see the names")
        };
        let Some(rev) = q.rev.filter(|&rev| rev != fact.rev) else {
            let terms = if fact.terms.is_empty() { String::new() } else { format!("\nterms: {}", fact.terms) };
            return Ok(format!("{}: {}{terms}", fact.head(), fact.text));
        };
        let old = db
            .prepare_cached("select text, substr(at, 1, 10), key, retired from revisions where fact_id = ?1 and rev = ?2")?
            .query_row(params![fact.id, rev], |r| {
                let retired = if r.get(3)? { " RETIRED" } else { "" };
                Ok(format!(
                    "{name} [OLD rev {rev}{retired}, {} by {}, current is rev {}]: {}",
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    fact.rev,
                    r.get::<_, String>(0)?
                ))
            })
            .optional()?;
        old.ok_or_else(|| Refused(format!("{name} has no revision {rev}. The current one is {}", fact.rev)).into())
    }

    fn put(&self, caller: &Caller, q: Put) -> Result<String> {
        let project = permitted(caller, &q.project)?;
        let (name, text) = (q.name.trim().to_lowercase(), q.text.trim());
        if name.is_empty() || name.len() > 80 || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b)) {
            refuse!("name must be 1 to 80 letters, digits or . _ - /");
        }
        if text.is_empty() || text.len() > MAX_FACT_BYTES {
            refuse!("text must have 1 to {MAX_FACT_BYTES} bytes, and it has {}. Save one short fact", text.len());
        }
        let line = text.lines().next().unwrap_or_default().chars().count();
        if line > MAX_LINE {
            refuse!(
                "the first line must be the fact in one sentence of {MAX_LINE} characters or less, and it has {line}. Put the reason and the details on the next lines"
            );
        }
        if q.terms.as_ref().is_some_and(|t| t.len() > 500) {
            refuse!("terms must have 500 bytes or less");
        }
        if redact::has_secret(text) || q.terms.as_deref().is_some_and(redact::has_secret) {
            refuse!("this text contains a key or a password. Save where it is kept, not its value");
        }
        let mut db = lock(&self.write);
        let tx = db.transaction()?;
        if q.new_project != Some(true) {
            Self::check_known(&tx, caller, &project)?;
        }
        let old = Self::one(&tx, &project, &name)?;
        Self::check_rev(old.as_ref(), &name, q.rev)?;
        let terms = q.terms.map(|t| t.trim().to_owned());
        if let Some(old) = &old
            && !old.retired
            && old.text == text
            && terms.as_ref().is_none_or(|t| *t == old.terms)
        {
            tx.execute(&format!("update facts set checked_at = {NOW} where id = ?1"), [old.id])?;
            tx.commit()?;
            return Ok(format!("Checked {name}. It stays at rev {}.", old.rev));
        }
        let terms = terms.or(old.as_ref().map(|o| o.terms.clone())).unwrap_or_default();
        let id = Self::save(&tx, caller, old.as_ref(), &project, &name, text, &terms, false)?;
        let similar = if old.is_none() {
            let words = words(&format!("{} {text}", name.replace('/', " ")));
            self.related(&tx, &project, shared(caller), &words, |r| r.share >= SIMILAR && r.id != id, 3)?
        } else {
            vec![]
        };
        tx.commit()?;
        let mut out = format!("Saved {name} rev {}.", q.rev + 1);
        if !similar.is_empty() {
            out += "\nSimilar facts. If one is the same fact, update it and retire the duplicate:\n";
            out += &show(&similar, HOOK_BYTES);
        }
        Ok(out)
    }

    fn retire(&self, caller: &Caller, q: Retire) -> Result<String> {
        let project = permitted(caller, &q.project)?;
        let name = q.name.trim().to_lowercase();
        let mut db = lock(&self.write);
        let tx = db.transaction()?;
        let old = Self::one(&tx, &project, &name)?;
        let Some(fact) = &old else { refuse!("there is no fact {name} in {project}") };
        Self::check_rev(old.as_ref(), &name, q.rev)?;
        if fact.retired {
            refuse!("{name} is already retired");
        }
        Self::save(&tx, caller, old.as_ref(), &project, &name, &fact.text, &fact.terms, true)?;
        tx.commit()?;
        Ok(format!("Retired {name}. To restore it, put its text with rev {}.", q.rev + 1))
    }

    fn check_rev(old: Option<&Fact>, name: &str, rev: i64) -> Result<()> {
        match old {
            None if rev != 0 => refuse!("there is no fact {name}. Use rev 0 to create it"),
            Some(old) if old.rev != rev => refuse!(
                "conflict: {name} is now at rev {}. Combine both texts, then put with rev {}.\n{}: {}",
                old.rev,
                old.rev,
                old.head(),
                old.text
            ),
            _ => Ok(()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn save(
        db: &Connection,
        caller: &Caller,
        old: Option<&Fact>,
        project: &str,
        name: &str,
        text: &str,
        terms: &str,
        retired: bool,
    ) -> Result<i64> {
        let rev = old.map_or(1, |o| o.rev + 1);
        let id = match old {
            Some(old) => {
                db.execute(
                    &format!("update facts set rev = ?2, text = ?3, terms = ?4, retired = ?5, checked_at = {NOW} where id = ?1"),
                    params![old.id, rev, text, terms, retired],
                )?;
                old.id
            }
            None => {
                db.execute(
                    &format!("insert into facts(project, name, rev, text, terms, retired, checked_at) values(?1, ?2, ?3, ?4, ?5, ?6, {NOW})"),
                    params![project, name, rev, text, terms, retired],
                )?;
                db.last_insert_rowid()
            }
        };
        db.execute(
            &format!("insert into revisions values(?1, ?2, ?3, ?4, ?5, {NOW}, ?6)"),
            params![id, rev, text, terms, retired, caller.name],
        )?;
        Ok(id)
    }

    fn history(&self, caller: &Caller, q: History) -> Result<(String, bool)> {
        let project = match (&caller.project, &q.project) {
            (Some(only), None) => Some(only.clone()),
            (_, Some(project)) => Some(permitted(caller, project)?),
            (None, None) => None,
        };
        let db = lock(&self.read);
        if let Some(id) = q.id {
            return Ok((Self::message(&db, id, q.from.unwrap_or(0), project.as_deref())?, true));
        }
        let words = words(q.query.as_deref().unwrap_or_default());
        if words.is_empty() {
            refuse!("give a query with key words, or an id from a search result");
        }
        for join in [" ", " OR "] {
            let (mut out, mut seen) = (String::new(), HashSet::new());
            let mut statement = db.prepare_cached(&format!(
                "select m.id, substr(m.at, 1, 10), m.project, m.harness, {ROLE}, snippet(messages_fts, 0, '', '', '…', 48)
                 from messages_fts join messages m on m.id = messages_fts.rowid
                 where messages_fts match ?1 and (?2 is null or m.project = ?2)
                 order by bm25(messages_fts), m.id desc limit 50"
            ))?;
            let mut rows = statement.query(params![matcher(&words, join), project])?;
            while let Some(r) = rows.next()? {
                let text = r.get::<_, String>(5)?.replace('\n', " ");
                // Agents repeat summaries. Show each one only one time.
                if !seen.insert(text.chars().filter(|c| c.is_alphanumeric()).take(80).collect::<String>()) {
                    continue;
                }
                let _ = writeln!(
                    out,
                    "id {} [{} {} {} {}]: {}",
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    cut(&text, 600)
                );
                if seen.len() == 5 {
                    break;
                }
            }
            if !out.is_empty() {
                return Ok((format!("Old messages can be out of date. Use history with an id to read more.\n{out}"), true));
            }
        }
        Ok(("No old message contains these words.".into(), false))
    }

    fn message(db: &Connection, id: i64, from: usize, project: Option<&str>) -> Result<String> {
        let session: Option<String> = db
            .query_row("select session from messages where id = ?1 and (?2 is null or project = ?2)", params![id, project], |r| {
                r.get(0)
            })
            .optional()?;
        let Some(session) = session else { refuse!("there is no message {id}") };
        let mut out = String::new();
        let mut statement = db.prepare_cached(&format!(
            "select id, substr(at, 1, 16), {ROLE}, text from messages m where id in (
               select id from (select id from messages where session = ?1 and id < ?2 order by id desc limit 2)
               union select id from (select id from messages where session = ?1 and id >= ?2 order by id limit 3)) order by id"
        ))?;
        let mut rows = statement.query(params![session, id])?;
        while let Some(r) = rows.next()? {
            let this: i64 = r.get(0)?;
            let text: String = r.get(3)?;
            let head = format!("id {this} [{} {}]", r.get::<_, String>(1)?, r.get::<_, String>(2)?);
            if this != id {
                if from == 0 {
                    let _ = writeln!(out, "{head}: {}\n", cut(&text, 700));
                }
                continue;
            }
            // Rounds down, as `cut` does, so that no character is lost between two parts.
            let start = (0..=from.min(text.len())).rev().find(|&i| text.is_char_boundary(i)).unwrap_or(0);
            let _ = writeln!(out, "{head}: {}", cut(&text[start..], MESSAGE_BYTES));
            if text.len() - start > MESSAGE_BYTES {
                let _ = writeln!(out, "To read more, use the same id with from {}.", start + MESSAGE_BYTES);
            }
            out.push('\n');
        }
        Ok(out)
    }

    fn hook(&self, caller: &Caller, q: Hook) -> Result<(String, bool)> {
        let project = permitted(caller, &q.project)?;
        let db = lock(&self.read);
        let Some(prompt) = q.prompt else {
            lock(&self.given).remove(&q.session);
            return Ok((Self::introduce(&db, &project, shared(caller))?, true));
        };
        let mut facts = self.related(&db, &project, shared(caller), &words(&prompt), |r| r.score >= HOOK_SCORE, 3)?;
        let mut sessions = lock(&self.given);
        if sessions.len() > 1000 {
            sessions.clear();
        }
        let given = sessions.entry(q.session).or_default();
        facts.retain(|f| given.insert((f.id, f.rev)));
        if facts.is_empty() {
            return Ok((String::new(), false));
        }
        let head = "Facts from factkeep that match this prompt. Correct a fact if it is wrong:\n";
        Ok((format!("{head}{}", show(&facts, HOOK_BYTES)), true))
    }

    fn introduce(db: &Connection, project: &str, shared: &str) -> Result<String> {
        let mut out = format!("factkeep is the shared memory of all agents of this user. Project: `{project}`.\n");
        for scope in [project, shared] {
            let names: Vec<String> = db
                .prepare_cached("select name from facts where project = ?1 and not retired order by name")?
                .query_map([scope], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            if !names.is_empty() {
                let _ = writeln!(out, "Facts in {scope} (read them with get or find): {}", cut(&names.join(", "), 1200));
            }
        }
        let old: i64 =
            db.prepare_cached("select count(*) from messages where project = ?1")?.query_row([project], |r| r.get(0))?;
        if old > 0 {
            let _ = writeln!(out, "Old sessions of this project: {old} messages. Search them with history.");
        }
        out += "Save decisions, reasons, preferences and problems that are difficult to find again with put. \
                Do not save secrets, or what the code or Git shows. Correct or retire a fact that is wrong.";
        Ok(out)
    }

    fn import(&self, caller: &Caller, q: Import) -> Result<String> {
        if caller.project.is_some() {
            refuse!("a key for one project cannot import");
        }
        let mut db = lock(&self.write);
        let tx = db.transaction()?;
        let (total, mut new) = (q.messages.len(), 0);
        for m in q.messages {
            // Forked sessions copy messages. A short text such as "yes" is a copy only at the same time.
            let at = if m.text.len() < 200 { m.at.as_str() } else { "" };
            let mut hash = Sha256::new();
            for part in [&m.role, at, &m.text] {
                hash.update(part.as_bytes());
                hash.update([0]);
            }
            let added = tx
                .prepare_cached(
                    "insert or ignore into messages(hash, project, machine, harness, session, role, at, text)
                     values(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                )?
                .execute(params![
                    &hash.finalize()[..16],
                    project_name(&m.project)?,
                    caller.name,
                    m.harness,
                    m.session,
                    m.role,
                    m.at,
                    m.text
                ])?;
            if added == 1 {
                tx.prepare_cached("insert into messages_fts(rowid, text) values(?1, ?2)")?
                    .execute(params![tx.last_insert_rowid(), m.text])?;
                new += 1;
            }
        }
        tx.commit()?;
        Ok(format!("{new} of {total}"))
    }

    /// The natural logarithm of how rare a word is, from 0 (in each message) to 7.
    fn rarity(&self, db: &Connection, word: &str) -> Result<f64> {
        let mut known = lock(&self.rarity);
        if let Some(rarity) = known.get(word) {
            return Ok(*rarity);
        }
        let total: f64 = db.prepare_cached("select ifnull(max(id), 0) from messages")?.query_row([], |r| r.get(0))?;
        if total < 1000.0 {
            return Ok(4.0); // Not sufficient text to know.
        }
        let count: f64 = db
            .prepare_cached("select count(*) from (select 1 from messages_fts where messages_fts match ?1 limit 20000)")?
            .query_row([format!("\"{word}\"")], |r| r.get(0))?;
        let rarity = (total / count.max(1.0)).ln().clamp(0.0, 7.0);
        if known.len() > 20_000 {
            known.clear();
        }
        known.insert(word.to_owned(), rarity);
        Ok(rarity)
    }

    /// Facts that share words with a text, best first. Rare words count more, and words in the name or the
    /// search terms count double. A long text needs more shared words.
    fn related(
        &self,
        db: &Connection,
        project: &str,
        shared: &str,
        words: &[String],
        keep: impl Fn(&Related) -> bool,
        limit: usize,
    ) -> Result<Vec<Fact>> {
        let mut found: HashMap<i64, Related> = HashMap::new();
        let mut all = 0.0;
        let mut statement = db.prepare_cached(
            "select f.id, f.id in (select rowid from facts_fts where facts_fts match '{name terms} : ' || ?1)
             from facts_fts join facts f on f.id = facts_fts.rowid
             where facts_fts match ?1 and not f.retired and f.project in (?2, ?3)",
        )?;
        for word in words {
            let rarity = self.rarity(db, word)?;
            all += rarity;
            let mut rows = statement.query([&format!("\"{word}\""), project, shared])?;
            while let Some(r) = rows.next()? {
                let id = r.get(0)?;
                let fact = found.entry(id).or_insert(Related { id, score: 0.0, share: 0.0 });
                fact.score += if r.get(1)? { rarity } else { rarity / 2.0 };
                fact.share += rarity;
            }
        }
        let mut best: Vec<Related> = found
            .into_values()
            .map(|r| Related { score: r.score / (words.len() as f64).sqrt(), share: r.share / all.max(1.0), ..r })
            .filter(keep)
            .collect();
        best.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.id.cmp(&b.id)));
        let mut one = db.prepare_cached(&format!("select {FACT} from facts f where id = ?1"))?;
        best.iter().take(limit).map(|r| Ok(one.query_row([r.id], Fact::from_row)?)).collect()
    }

    fn status(&self, caller: &Caller) -> Result<String> {
        let db = lock(&self.read);
        let mut out = format!("factkeep {} with key {}\n", env!("CARGO_PKG_VERSION"), caller.name);
        if caller.project.is_some() {
            return Ok(out);
        }
        let (facts, retired, messages): (i64, i64, i64) = db.query_row(
            "select (select count(*) from facts where not retired), (select count(*) from facts where retired),
             (select count(*) from messages)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let _ = writeln!(out, "{facts} facts, {retired} retired, {messages} old messages\nUse in the last 14 days:");
        let mut statement =
            db.prepare("select day, key, op, count from usage where day > date('now', '-14 days') order by day, key, op")?;
        let mut rows = statement.query([])?;
        while let Some(r) = rows.next()? {
            let _ = writeln!(
                out,
                "{} {} {} {}",
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?
            );
        }
        Ok(out)
    }

    /// Writes one complete file while the server runs.
    pub fn backup(from: &Path, to: &Path) -> Result<()> {
        if to.exists() {
            anyhow::bail!("{} exists", to.display());
        }
        let to = to.to_str().ok_or_else(|| anyhow::anyhow!("the path must be UTF-8"))?;
        let db = Connection::open_with_flags(from, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        db.busy_timeout(std::time::Duration::from_secs(30))?;
        db.execute("vacuum into ?1", [to])?;
        let check: String = Connection::open(to)?.query_row("pragma integrity_check", [], |r| r.get(0))?;
        anyhow::ensure!(check == "ok", "the backup is damaged: {check}");
        Ok(())
    }
}
