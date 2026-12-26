# Design

This document records the design before the first code. Each item is **decided**, **proposed** or **open**.

## Decided

| Topic | Decision |
|---|---|
| Language | Rust |
| Intelligence | No LLM and no embeddings in the server. The connected agent interprets the facts. |
| Storage | One SQLite database that can be backed up as one file and restored on a different system |
| Host | One Linux server that is always on. factkeep runs as its own system user, so agents on the same server cannot edit the database file. |
| Network | Public HTTPS through a reverse proxy such as Caddy. factkeep listens only on localhost and checks the key before it does anything else. |
| Keys | One key for each machine. Each key can read and write all projects. The server stores only key hashes. |
| Project | Each call gives a `project` value from the Git remote, for example `owner/repo`. If the project is unknown, the server says so and returns the known names. |
| Agent interface | Agents use MCP only. Hooks and the import use a small HTTP interface. Key management and backup are local commands on the server. |
| Local program | The factkeep program is installed on each machine. It runs the hooks and the import. |
| Facts | Agents update, combine and retire facts. The server helps them find facts that need attention. |
| History | Old sessions are imported one time as read-only text. Claude Code and Codex are first. |
| Backup | Encrypted before upload, for example with `rclone crypt`. The user keeps the passwords in a password manager. |

### Facts

- One key identifies one fact that can change independently, for example `release/signing` and `release/checks`.
- Each change creates a new revision. Old revisions stay available.
- An update must give the revision that the agent read. If the fact changed after that, the server rejects the update and returns the current revision. The agent then reads both texts and writes a combined fact.
- The server never decides which statement is true.

### Stale and duplicate facts

- When an agent saves a new fact, the server also returns existing facts with similar words. The agent can then update the old fact and retire the duplicate. This check matches words, so it can miss duplicates.
- Each result shows the date of the last check. If an agent saves the same text again, only this date changes. There is no new revision.
- If a fact does not agree with the code or the user, the agent corrects or retires it.
- An agent can review one project when the user asks. It starts with the oldest check dates, compares the facts with the code, combines duplicates and retires wrong facts.
- Agents must not save what the code or Git already shows. They save decisions, reasons, preferences and problems that are difficult to find again.
- A stale fact stays active until an agent or the user notices it.

### History

Old agent sessions are imported one time. They go into the same SQLite file, but in a separate table from the facts.

- `factkeep import` runs on each machine. It reads the session files one line at a time, so memory use stays low.
- It keeps only the text that the user and the agent wrote. It ignores tool output, reasoning and internal records.
- It replaces text that looks like a key or a password before it sends anything. A pattern check does not find every secret.
- It skips messages that the server already has. You can stop it and start it again.
- History is read-only. The MCP tool `history` searches it.
- The server does not change history into facts, because that needs an LLM. An agent reads the history of one project and saves the facts that are still true. This is tested with one active project before the other projects.

### Hooks

A hook reads the memory without a decision by the agent.

- At the start of a session, the hook adds the fact names of the project, within a byte limit, and one line about `history`.
- Before each prompt, the hook searches the facts and adds a maximum of three. It adds nothing if no fact matches. It does not search history.
- If the server does not answer in one second, the hook adds nothing and the agent continues.
- A hook cannot decide what is a fact. The agent still saves facts with `put`. The text from the session hook tells it to do that.

A hook receives a folder path, not the Git remote. A small local command, `factkeep hook`, finds the project and calls the server.

| Harness | At session start | Before each prompt |
|---|---|---|
| Claude Code | Yes | Yes |
| Codex | Yes | Yes |
| Gemini CLI | Yes | Yes |
| Antigravity | Yes | Yes, before each model call |
| OpenCode | With a plugin | With a plugin |
| Copilot CLI | Yes | No. It ignores the output. |

This table comes from the documentation and, for OpenCode, from its plugin types. No hook has been tested.

## Proposed

### Structure

```text
Agents on any machine
        │
  MCP over HTTPS
        │
 factkeep server ── SQLite file ── backup file ── cloud drive
```

One server owns one database. Clients do not hold copies, so there is no synchronization and no merge between machines. An MCP client needs only a URL and a key. If the server is not available, agents continue without shared memory.

Proposed components are the official Rust MCP SDK (`rmcp`), Tokio, Axum and `rusqlite`.

### Tools

| Tool | Function |
|---|---|
| `find` | Search the current facts |
| `list` | Return only fact names, so that the agent can select by meaning |
| `get` | Read one fact, or one old revision of it |
| `put` | Create or update one fact |
| `retire` | Remove a fact from search and keep its revisions |
| `history` | Search the imported sessions of one project |

### Scope and keys

- You can revoke each key separately.
- Each fact belongs to one project or to the `global` scope. A search returns facts from the project and from `global`.
- This design is for one user. A cloud agent must get a key for one project only.
- Agents must not save secrets as facts.

### Search

- Use exact words and word stems, so that "signing" finds "signed".
- Let the agent save more search terms with a fact, for example "publish" and "go live" for a release fact.
- Use a fixed order. The same query on the same data gives the same result. Time and read counts do not change the order.
- Return three facts by default, within a byte limit. Never cut a fact. If a fact does not fit, return its key and revision.

### Backup and restore

- SQLite can keep temporary files next to the database while the server runs. Do not copy or synchronize the live file.
- A `backup` command writes one complete, consistent file while the server runs. A separate tool such as `rclone` uploads it.
- To restore, put the backup file on the new system and start the server.
- Access keys are not in the backup. A new server needs new keys.

### First version

Each step must work before the next step starts.

1. **Server:** the database, keys, six MCP tools, `backup` and restore. Tests cover conflicts, wrong keys, a restart and a restore.
2. **Connection:** the server runs behind HTTPS. Claude Code and Codex connect from each machine with a key. Then the other harnesses are tested.
3. **Hooks:** `factkeep hook` for Claude Code and Codex. The time for each prompt is measured on each machine.
4. **Import:** `factkeep import` for Claude Code and Codex, with secret replacement.
5. **Backup:** a daily encrypted upload, and one test restore on a different machine.
6. **Trial:** facts for one active project, then two weeks of use. The server counts reads, writes and hook results for each day.

Later: hooks and imports for the other harnesses.

## Open

There are no open design questions. These items are not tested:

- A remote MCP connection with a key in each harness
- Hooks in each harness
- The quality of facts that an agent makes from history

## Main risk

Agents can ignore the memory. Speed and storage do not correct that. Hooks decrease this risk for reading, but not for writing. The proposal is to build a small version, use it for two weeks, and count how often agents read, write and find a useful fact.

## Evidence

These are small tests. All of them use synthetic data, except the history import. An unpublished Go prototype supplied the storage results. None of them measures the Rust server, which does not exist yet.

### Conflicts

| Test | Result |
|---|---|
| 16 clients change the same revision at the same time | 1 succeeded, 15 received a conflict |
| 64 independent writes at the same time | All 64 were saved |

In a separate test, two copies of an [Engram 3.9.0](https://github.com/Gentleman-Programming/engram/tree/v3.9.0) database changed the same observation. After synchronization, each copy showed a different value and reported no conflict. This is the reason for one database and explicit revisions.

### Keyword recall

Engram 3.9.0 and agent-memory 0.1.0 each found 8 of 8 facts with the original words, and 1 of 8 with different words. When we added other search terms to one release fact, both tools returned it first. This is the reason for `list` and for saved search terms.

### Network

The test used the Go prototype with SQLite, TLS 1.3 and an MCP adapter. A local relay simulated a 20 ms round trip. Three clients made 600 calls, and all calls succeeded.

| Operation | Median |
|---|---:|
| Search on an open connection | 22.2 ms |
| Write on an open connection | 24.6 ms |
| First search on a new connection, one client | 108.8 ms |

An open connection saves much more time than the choice of language.

### History import

A temporary Python script imported all Claude Code and Codex sessions from one machine, with a memory limit of 1 GB.

| Measurement | Result |
|---|---:|
| Session data after decompression | 15.9 GB |
| Text that was kept | 60 MB |
| Unique messages | 68,973 |
| Time | 67 s |
| Maximum memory | 119 MB |
| Database with search index | 108 MB |
| Search for three words, median | 0.8 ms |
| Search for any of 12 words, median | 34 ms |

A simple pattern found text that looks like a secret in 82 messages. The search times do not include the network.

### Rust and Go MCP SDKs

Both servers returned fixed content without a database or TLS, on the same host.

| Clients | Go median | Rust median |
|---:|---:|---:|
| 1 | 297.6 µs | 227.1 µs |
| 3 | 270.5 µs | 128.0 µs |

The difference is less than 0.2 ms for each call. This test compares two implementations. It does not show which language is fastest in general.
