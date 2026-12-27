//! Runs the real program: a server, and clients on the same machine.

use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_factkeep");

struct Server {
    process: Child,
    url: String,
    page: String,
}

impl Server {
    fn start(data: &Path) -> Self {
        let mut process = Command::new(BIN)
            .args(["serve", "--listen", "127.0.0.1:0", "--page", "127.0.0.1:0", "--data"])
            .arg(data)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(process.stdout.take().unwrap()).lines();
        let mut address = |start: &str| {
            let line = lines.next().expect("the server did not start").unwrap();
            format!("http://{}", line.strip_prefix(start).unwrap_or_else(|| panic!("{line}")))
        };
        Self { url: address("listening on "), page: address("page on "), process }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

fn run(args: &[&str], home: &Path, input: &str) -> Output {
    let mut child = Command::new(BIN)
        .args(args)
        .env("FACTKEEP_CONFIG", home.join("config.json"))
        .env("HOME", home)
        .env("USERPROFILE", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}

fn ok(output: Output) -> String {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap()
}

/// A server with one key, and the home folder of a client that has this key.
struct Setup {
    data: TempDir,
    home: TempDir,
    server: Server,
    key: String,
}

impl Setup {
    fn new() -> Self {
        let (data, home) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let server = Server::start(data.path());
        let key = connect(data.path(), home.path(), &server.url, "test", &[]);
        Self { data, home, server, key }
    }
    fn call(&self, op: &str, body: Value) -> (u16, String) {
        post(&format!("{}/v1/{op}", self.server.url), &self.key, &body)
    }
    fn ok(&self, op: &str, body: Value) -> String {
        let (status, text) = self.call(op, body);
        assert_eq!(status, 200, "{text}");
        text
    }
    fn refused(&self, op: &str, body: Value) -> String {
        let (status, text) = self.call(op, body);
        assert_eq!(status, 422, "{text}");
        text
    }
}

fn connect(data: &Path, home: &Path, url: &str, name: &str, more: &[&str]) -> String {
    let hash = ok(run(&["init", url], home, ""));
    let data = data.to_str().unwrap();
    ok(run(&[&["key", "--data", data, "add", name, hash.trim()], more].concat(), home, ""));
    let config: Value = serde_json::from_slice(&fs::read(home.join("config.json")).unwrap()).unwrap();
    config["key"].as_str().unwrap().into()
}

fn post(url: &str, key: &str, body: &Value) -> (u16, String) {
    let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).build().into();
    let mut response = agent
        .post(url)
        .header("Authorization", format!("Bearer {key}"))
        .header("Accept", "application/json, text/event-stream")
        .send_json(body)
        .unwrap();
    (response.status().as_u16(), response.body_mut().read_to_string().unwrap())
}

fn fact(name: &str, text: &str, rev: i64) -> Value {
    json!({"project": "Me/App", "name": name, "text": text, "rev": rev, "new_project": true})
}

#[test]
fn a_request_needs_a_valid_key() {
    let s = Setup::new();
    for path in ["/v1/status", "/mcp", "/unknown"] {
        for key in ["", "fk_wrong", &s.key[..40]] {
            assert_eq!(post(&format!("{}{path}", s.server.url), key, &json!({})).0, 401, "{path}");
        }
    }
    assert!(!fs::read_to_string(s.data.path().join("keys")).unwrap().contains(&s.key), "the server must not store the key");
    ok(run(&["key", "--data", s.data.path().to_str().unwrap(), "revoke", "test"], s.home.path(), ""));
    assert_eq!(s.call("status", json!({})).0, 401);
}

#[test]
fn the_page_shows_the_memory_and_cannot_change_it() {
    let s = Setup::new();
    s.ok("put", fact("ui/look", "The page is blue", 0));
    s.ok("put", fact("ui/look", "The page is <b>yellow</b>", 1));
    let message = |role: &str, at: &str, text: &str| json!({"project": "me/app", "harness": "codex", "session": "s1", "role": role, "at": at, "text": text});
    let long = "word ".repeat(2000);
    s.ok(
        "import",
        json!({"messages": [
            message("assistant", "2026-03-01T22:59:00Z", "Hello"),
            message("user", "2026-03-01T23:30:00Z", "Select a yellow telephone"),
            message("assistant", "2026-03-01T23:31:00Z", &long),
        ]}),
    );
    let used = s.ok("status", json!({}));

    let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).build().into();
    let get = |path: &str| {
        let mut answer = agent.get(format!("{}/{path}", s.server.page)).call().unwrap();
        let policy = answer.headers()["content-security-policy"].to_str().unwrap().to_owned();
        assert!(policy.starts_with("default-src 'self'"), "{policy}");
        (answer.status().as_u16(), answer.body_mut().read_to_string().unwrap())
    };
    let data = |path: &str| {
        let (status, text) = get(&format!("data/{path}"));
        assert_eq!(status, 200, "{text}");
        serde_json::from_str::<Value>(&text).unwrap()
    };
    let page = get("").1;
    assert!(page.contains("page.js"));
    // All files that the page and the app on a phone need are there.
    let manifest: Value = serde_json::from_str(&get("manifest.webmanifest").1).unwrap();
    let icons = manifest["icons"].as_array().unwrap().iter().map(|icon| icon["src"].as_str().unwrap());
    let links = page.split("href=\"").skip(1).map(|rest| rest.split('"').next().unwrap());
    for file in icons.chain(links) {
        assert_eq!(agent.get(format!("{}/{file}", s.server.page)).call().unwrap().status().as_u16(), 200, "{file}");
    }

    let facts = data("facts");
    assert_eq!((&facts[0]["name"], &facts[0]["rev"]), (&json!("ui/look"), &json!(2)));
    let revisions = data("revisions?project=me/app&name=ui/look");
    assert_eq!((&revisions[1]["text"], &revisions[1]["key"]), (&json!("The page is blue"), &json!("test")));

    // One hour east of UTC, two of the messages are from the next day.
    assert_eq!(
        data("days?minutes=60"),
        json!([
            {"day": "2026-03-01", "project": "me/app", "messages": 1},
            {"day": "2026-03-02", "project": "me/app", "messages": 2},
        ])
    );
    let day = data("day?day=2026-03-02&minutes=60");
    assert_eq!((&day[0]["messages"], &day[0]["text"]), (&json!(2), &json!("Select a yellow telephone")));

    let part = data(&format!("session?id={}", day[0]["id"]));
    assert_eq!((&part["session"]["messages"], part["messages"].as_array().unwrap().len()), (&json!(3), 2));
    assert_eq!((&part["messages"][1]["cut"], &part["messages"][0]["cut"]), (&json!(1), &json!(0)));
    assert_eq!(data(&format!("message?id={}", part["messages"][1]["id"]))[0]["text"], long);
    let before = data(&format!("session?id={}&before=1", day[0]["id"]));
    assert_eq!((before["messages"].as_array().unwrap().len(), &before["messages"][0]["text"]), (1, &json!("Hello")));

    let found = data("search?q=telephone&project=me/app");
    assert_eq!(found["hits"][0]["text"], "Select a yellow \u{1}telephone\u{2}");
    assert_eq!(data("search?q=telephone+zebra")["all"], false);
    assert_eq!(data("search?q=telephone&project=me/other")["hits"], json!([]));

    assert_eq!(get("data/unknown").0, 422);
    assert_eq!(get("data/session?id=999").0, 422);
    assert_eq!(agent.post(format!("{}/data/facts", s.server.page)).send_empty().unwrap().status().as_u16(), 405);
    let agent_call = agent.post(format!("{}/v1/put", s.server.page)).header("Authorization", format!("Bearer {}", s.key));
    assert_eq!(agent_call.send_empty().unwrap().status().as_u16(), 404);
    assert_eq!(agent.get(&s.server.url).call().unwrap().status().as_u16(), 401, "the agents' address has no page");
    assert_eq!(s.ok("status", json!({})), used, "the page must not count as use");
}

#[test]
fn a_refused_client_can_send_its_body_late() {
    let s = Setup::new();
    let address = s.server.url.strip_prefix("http://").unwrap();
    for _ in 0..5 {
        let mut socket = std::net::TcpStream::connect(address).unwrap();
        let body = [b'x'; 5000];
        write!(socket, "POST /v1/status HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n", body.len() * 2).unwrap();
        for _ in 0..2 {
            std::thread::sleep(Duration::from_millis(20));
            socket.write_all(&body).expect("the server closed the connection too early");
        }
        let mut answer = String::new();
        BufReader::new(socket).read_line(&mut answer).expect("the client must get the answer");
        assert!(answer.contains("401"), "{answer}");
    }
}

#[test]
fn a_key_for_one_project_opens_only_that_project() {
    let s = Setup::new();
    s.ok("put", fact("a", "Alpha rule", 0));
    s.ok("put", json!({"project": "global", "name": "g", "text": "Alpha preference", "rev": 0}));
    let home = TempDir::new().unwrap();
    let key = connect(s.data.path(), home.path(), &s.server.url, "cloud", &["--project", "me/other"]);
    let call = |op: &str, body: Value| post(&format!("{}/v1/{op}", s.server.url), &key, &body);
    for project in ["me/app", "global"] {
        assert_eq!(call("find", json!({"project": project, "query": "alpha"})).0, 422);
        assert_eq!(call("history", json!({"project": project, "query": "alpha"})).0, 422);
        assert_eq!(call("hook", json!({"project": project, "session": "s"})).0, 422);
    }
    assert_eq!(call("get", json!({"project": "me/other", "name": "g"})).0, 422);
    assert_eq!(call("import", json!({"messages": []})).0, 422);
    let (status, text) = call("find", json!({"project": "me/other", "query": "alpha"}));
    assert!(status == 200 && !text.contains("Alpha"), "{text}");
    assert!(!call("list", json!({"project": "me/other"})).1.contains("g ["));
}

#[test]
fn facts_change_only_from_the_current_revision() {
    let s = Setup::new();
    assert!(s.refused("put", json!({"project": "me/typo", "name": "a", "text": "x", "rev": 0})).contains("unknown project"));
    s.ok("put", fact("release/signing", "Releases need signed tags.", 0));
    assert!(s.ok("find", json!({"project": "me/app", "query": "signing a tag"})).contains("signed tags"));

    // 16 clients change the same revision, and only one can succeed.
    let results: Vec<u16> = std::thread::scope(|scope| {
        let all: Vec<_> = (0..16)
            .map(|i| {
                let s = &s;
                scope.spawn(move || s.call("put", fact("release/signing", &format!("Version {i}"), 1)).0)
            })
            .collect();
        all.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert_eq!(results.iter().filter(|r| **r == 200).count(), 1, "{results:?}");
    let conflict = s.refused("put", fact("release/signing", "Late", 1));
    assert!(conflict.contains("now at rev 2") && conflict.contains("Version"), "{conflict}");
    assert!(s.ok("get", json!({"project": "me/app", "name": "release/signing", "rev": 1})).contains("signed tags"));

    // The same text only confirms the fact.
    let text = s.ok("get", json!({"project": "me/app", "name": "release/signing"}));
    let text = text.split_once("]: ").unwrap().1;
    assert!(s.ok("put", fact("release/signing", text, 2)).contains("stays at rev 2"));

    assert!(s.ok("retire", json!({"project": "me/app", "name": "release/signing", "rev": 2})).contains("rev 3"));
    assert!(s.ok("find", json!({"project": "me/app", "query": "version"})).contains("No fact"));
    s.ok("put", fact("release/signing", "Version again", 3));
    assert!(s.ok("find", json!({"project": "me/app", "query": "version"})).contains("rev 4"));
}

#[test]
fn put_checks_the_text_and_shows_similar_facts() {
    let s = Setup::new();
    s.ok("put", fact("deploy/window", "Deploy production only on Tuesday morning.", 0));
    let similar = s.ok("put", fact("production-days", "Production deploys happen each Tuesday.", 0));
    assert!(similar.contains("deploy/window [rev 1"), "{similar}");
    assert!(!s.ok("put", fact("colors", "The user prefers dark themes.", 0)).contains("Similar"));
    let secret = format!("The key is ghp_{}", "a1B2".repeat(9));
    assert!(s.refused("put", fact("key", &secret, 0)).contains("password"));
    assert!(s.refused("put", fact("long", &"x".repeat(2001), 0)).contains("2000"));
    assert!(s.refused("put", fact("bad name", "x", 0)).contains("name"));
    // The first line is the fact. The details come after it.
    assert!(s.refused("put", fact("report", &"word ".repeat(30), 0)).contains("first line"));
    // A fact that does not fit is never cut.
    for i in 0..3 {
        s.ok("put", fact(&format!("big/{i}"), &format!("zebra\n{}", "word ".repeat(300)), 0));
    }
    let found = s.ok("find", json!({"project": "me/app", "query": "zebra"}));
    assert!(found.contains("use get") && found.len() < 3200, "{found}");
}

#[test]
fn data_survives_a_restart_and_a_restore() {
    let mut s = Setup::new();
    s.ok("put", fact("a", "Persistent fact", 0));
    let copy = TempDir::new().unwrap();
    let file = copy.path().join("factkeep.db");
    let data = s.data.path().to_str().unwrap().to_owned();
    ok(run(&["backup", "--data", &data, file.to_str().unwrap()], s.home.path(), ""));
    assert!(!run(&["backup", "--data", &data, file.to_str().unwrap()], s.home.path(), "").status.success(), "no overwrite");
    s.ok("put", fact("b", "After the backup", 0));

    drop(std::mem::replace(&mut s.server, Server::start(TempDir::new().unwrap().path())));
    s.server = Server::start(s.data.path());
    assert!(s.ok("list", json!({"project": "me/app"})).contains("b ["));

    let restored = Server::start(copy.path());
    assert_eq!(post(&format!("{}/v1/status", restored.url), &s.key, &json!({})).0, 401, "keys are not in the backup");
    let home = TempDir::new().unwrap();
    let key = connect(copy.path(), home.path(), &restored.url, "new", &[]);
    let (_, list) = post(&format!("{}/v1/list", restored.url), &key, &json!({"project": "me/app"}));
    assert!(list.contains("a [rev 1") && !list.contains("b ["), "{list}");
}

#[test]
fn mcp_works_over_http_and_standard_input() {
    let s = Setup::new();
    let start = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params":
        {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}});
    let call = |id: i64, name: &str, args: Value| json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": name, "arguments": args}});
    let url = format!("{}/mcp", s.server.url);
    let about = post(&url, &s.key, &start).1;
    assert!(about.contains("Search with find") && about.contains("save new decisions"), "{about}");
    let (_, tools) = post(&url, &s.key, &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
    let tools: Value = serde_json::from_str(&tools).unwrap();
    let mut names: Vec<_> = tools["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    names.sort();
    assert_eq!(names, ["find", "get", "history", "list", "put", "retire"]);
    assert!(post(&url, &s.key, &call(3, "put", fact("a", "Over HTTP", 0))).1.contains("Saved a rev 1"));

    let input = [
        start,
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        call(4, "get", json!({"project": "me/app", "name": "a"})),
        call(5, "put", fact("a", "Late", 0)),
    ];
    let mut child = Command::new(BIN)
        .arg("mcp")
        .env("FACTKEEP_CONFIG", s.home.path().join("config.json"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let (mut stdin, mut stdout) = (child.stdin.take().unwrap(), BufReader::new(child.stdout.take().unwrap()));
    let mut answers = vec![];
    for message in &input {
        writeln!(stdin, "{message}").unwrap();
        if message.get("id").is_some() {
            let mut line = String::new();
            stdout.read_line(&mut line).unwrap();
            answers.push(serde_json::from_str::<Value>(&line).unwrap());
        }
    }
    drop(stdin);
    assert!(child.wait().unwrap().success());
    assert!(answers[1]["result"]["content"][0]["text"].as_str().unwrap().contains("Over HTTP"));
    assert_eq!(answers[2]["result"]["isError"], true, "{}", answers[2]);
}

#[test]
fn hooks_add_matching_facts_once_and_never_block() {
    let mut s = Setup::new();
    let repo = TempDir::new().unwrap();
    for args in [vec!["init", "-q"], vec!["remote", "add", "origin", "git@github.com:Me/App.git"]] {
        assert!(Command::new("git").arg("-C").arg(repo.path()).args(args).status().unwrap().success());
    }
    s.ok("put", fact("release/signing", "Releases need signed tags.", 0));
    let event = |name: &str, prompt: &str| {
        json!({"hook_event_name": name, "session_id": "s1", "cwd": repo.path(), "prompt": prompt}).to_string()
    };
    let hook = |s: &Setup, name: &str, prompt: &str| {
        let out = ok(run(&["hook"], s.home.path(), &event(name, prompt)));
        if out.is_empty() {
            return out;
        }
        let out: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(out["hookSpecificOutput"]["hookEventName"], name);
        out["hookSpecificOutput"]["additionalContext"].as_str().unwrap().to_owned()
    };
    let first = hook(&s, "SessionStart", "");
    assert!(first.contains("`me/app`") && first.contains("release/signing"), "{first}");
    assert_eq!(hook(&s, "UserPromptSubmit", "Please change the login page"), "");
    assert_eq!(hook(&s, "UserPromptSubmit", "yes"), "");
    assert!(hook(&s, "UserPromptSubmit", "How do I sign a release?").contains("signed tags"));
    assert_eq!(hook(&s, "UserPromptSubmit", "Sign the release now"), "", "no repetition in one session");
    hook(&s, "SessionStart", "");
    assert!(hook(&s, "UserPromptSubmit", "Sign the release now").contains("signed tags"));

    let _ = s.server.process.kill();
    let start = Instant::now();
    assert_eq!(hook(&s, "UserPromptSubmit", "Sign the release now"), "");
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[test]
fn an_import_can_run_again_and_history_finds_it() {
    let s = Setup::new();
    let folder = s.home.path().join(".claude/projects/p");
    fs::create_dir_all(&folder).unwrap();
    let line = |role: &str, at: &str, text: &str| {
        json!({"type": role, "timestamp": at, "cwd": "/gone/app", "message": {"role": role, "content": text}}).to_string() + "\n"
    };
    let long = "We removed the old memory because it needed embeddings. ".repeat(5);
    let text = line("user", "2026-01-01T00:00:00Z", "Why no vectors?") + &line("assistant", "2026-01-01T00:00:01Z", &long);
    fs::write(folder.join("one.jsonl"), &text).unwrap();
    fs::write(folder.join("fork.jsonl"), text + &line("user", "2026-01-02T00:00:00Z", "token=abcd1234efgh5678")).unwrap();
    assert!(ok(run(&["import", "--dry-run"], s.home.path(), "")).contains("5 messages"));
    let first = ok(run(&["import"], s.home.path(), ""));
    assert!(first.contains("3 new") && first.contains("1 with secrets"), "{first}");
    assert!(ok(run(&["import"], s.home.path(), "")).contains(" 0 new"));

    // A joined word is a phrase, and not two separate words.
    s.ok("import", json!({"messages": [{"project": "me/app", "harness": "codex", "session": "x", "role": "user", "at": "",
        "text": "The oai-mem tag of an agent"}, {"project": "me/app", "harness": "codex", "session": "x", "role": "user", "at": "",
        "text": "Stop agent-mem"}]}));
    let phrase = s.ok("history", json!({"query": "agent-mem"}));
    assert!(phrase.contains("Stop agent-mem") && !phrase.contains("oai-mem"), "{phrase}");

    let found = s.ok("history", json!({"query": "remove embedding"}));
    assert!(found.contains("local/app") && found.contains("old memory"), "{found}");
    let id: i64 = found.lines().nth(1).unwrap().split(' ').nth(1).unwrap().parse().unwrap();
    assert!(s.ok("history", json!({"id": id})).contains("Why no vectors?"));
    assert!(!s.ok("history", json!({"query": "token"})).contains("abcd1234"));

    // Repeated summaries take one place, a long message has parts, and an agent is not the user.
    let summary = |i: i32| {
        json!({"project": "me/app", "harness": "codex", "session": "y", "role": "user", "at": "",
        "text": format!("Delegated task: the walrus summary is always the same text, and only its end is different. {}{i}", "é ".repeat(4000))})
    };
    s.ok("import", json!({"messages": (0..8).map(summary).collect::<Vec<_>>()}));
    let found = s.ok("history", json!({"query": "walrus"}));
    assert!(found.matches("walrus").count() == 1 && found.contains(" agent]"), "{found}");
    let id: i64 = found.lines().nth(1).unwrap().split(' ').nth(1).unwrap().parse().unwrap();
    assert!(s.ok("history", json!({"id": id})).contains("with from 6000"));
    let end = s.ok("history", json!({"id": id, "from": 12001}));
    assert!(end.trim_end().ends_with(char::is_numeric) && !end.contains("with from"), "{end}");
    assert!(s.ok("status", json!({})).contains("13 old messages"));
}
