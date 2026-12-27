# Design

This document records the design, the measurements and the items that are not proven yet.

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
| Agent interface | Agents use MCP only, over HTTPS or through the local command `factkeep mcp`. The local command keeps the key out of harness settings. Hooks and the import use a small HTTP interface. Key management and backup are local commands on the server. |
| Web page | One read-only page for the user, on its own local port. It has no login, so the reverse proxy must ask for one. |
| Local program | The factkeep program is installed on each machine. It runs the hooks and the import. |
| Releases | GitHub releases only, not crates.io. The workflow `release` starts by hand and asks for the kind: alpha, beta, patch, minor or major. The last tag gives the next version, so no file in the repository contains it. |
| Facts | Agents update, combine and retire facts. The server helps them find facts that need attention. |
| History | Old sessions are imported one time as read-only text. Claude Code, Codex, OpenCode and T3 Code are included. |
| Backup | Encrypted before upload, for example with `rclone crypt`. The user keeps the passwords in a password manager. |

### Facts

- One key identifies one fact that can change independently, for example `release/signing` and `release/checks`. The first part is a topic that several facts share.
- The first line is the fact in one sentence of 120 characters or less. The server refuses a longer one. The next lines give the exact rule, the reason and the source with its date. So a person can read many facts quickly, and an agent does not save a report of a conversation.
- Each change creates a new revision. Old revisions stay available.
- An update must give the revision that the agent read. If the fact changed after that, the server rejects the update and returns the current revision. The agent then reads both texts and writes a combined fact.
- The server never decides which statement is true.

### Stale and duplicate facts

- When an agent saves a new fact, the server also returns existing facts that share at least 40% of its words. The agent can then update the old fact and retire the duplicate. This check matches words, so it can miss duplicates.
- Each result shows the date of the last check. If an agent saves the same text again, only this date changes. There is no new revision.
- If a fact does not agree with the code or the user, the agent corrects or retires it.
- An agent can review one project when the user asks. It starts with the oldest check dates, compares the facts with the code, combines duplicates and retires wrong facts.
- Agents must not save what the code or Git already shows. They save decisions, reasons, preferences and problems that are difficult to find again.
- A stale fact stays active until an agent or the user notices it.

### History

Old agent sessions are imported one time. They go into the same SQLite file, but in a separate table from the facts.

- `factkeep import` runs on each machine. It reads the files of Claude Code and Codex one line at a time, so memory use stays low. It reads the databases of OpenCode and T3 Code without a change to them.
- T3 Code keeps a copy of most messages of the other programs, and also messages of files that do not exist now. The import leaves out a copy: a text with the same last 100 letters and digits, or a shorter text that is the same within 10 minutes. So the times can differ, and T3 Code can put its own words before a prompt.
- It keeps only the text that the user and the agent wrote. It ignores tool output, reasoning and internal records.
- It replaces text that looks like a key or a password before it sends anything. A pattern check does not find every secret.
- It skips messages that the server already has. You can stop it and start it again.
- History is read-only. The MCP tool `history` searches it. It shows a repeated summary only one time, and marks messages from one agent to another.
- The server does not change history into facts, because that needs an LLM. An agent reads the history of one project and saves the facts that are still true. This is tested with one active project before the other projects.

### Hooks

**The trial started with MCP only, and the hooks were off.** On the second day, agents in seven other sessions searched nine times and saved nothing. Thus the hooks are now on for Claude Code and Codex, and the MCP instructions tell each agent to save.

A hook reads the memory without a decision by the agent.

- At the start of a session, the hook adds the fact names of the project, within a byte limit, and one line about `history`.
- Before each prompt, the hook searches the facts and adds a maximum of three. A score decides if a fact matches: rare words count more than common words, words in the name or the search terms count double, and a long prompt needs more shared words. The old messages show how rare a word is. The hook does not repeat a fact in the same session, and it does not search history.
- If the server does not answer in one second, the hook adds nothing and the agent continues.
- A hook cannot decide what is a fact. The agent still saves facts with `put`. The MCP instructions and the text from the session hook tell it to do that.

A hook receives a folder path, not the Git remote. A small local command, `factkeep hook`, finds the project and calls the server.

| Harness | At session start | Before each prompt |
|---|---|---|
| Claude Code | Yes | Yes |
| Codex | Yes | Yes |
| Gemini CLI | Yes | Yes |
| Antigravity | Yes | Yes, before each model call |
| OpenCode | With a plugin | With a plugin |
| Copilot CLI | Yes | No. It ignores the output. |

This table comes from the documentation and, for OpenCode, from its plugin types. Only the Claude Code hooks have been tested in real sessions.

### Web page

The page shows the user what is in the memory: the facts and their changes, the old sessions by day, and how often agents use the memory.

- The facts are in panels: one for each project, or one for each topic when the user selects a project. Each fact is one line. The user opens a line to read the details, the date of the last check and the history.
- All views have the same frame: the switch and the selection on the left, and one header above the list. Nothing in the frame moves when the view changes.
- It is read-only. It opens the database with a separate read-only connection, so a slow request does not stop the agents. Its requests do not count as use.
- It is three small files and one font in the program. There is no build step and no JavaScript library.
- Old sessions can contain any text. The page never runs it, and the browser may load files only from the same address.
- It must work on a computer without a GPU and through a remote desktop. One clock moves everything at the rate of the screen, and it stops when nothing moves. The page does not use CSS transitions, because a script cannot measure or slow them.
- There are two fallbacks. If more than one third of the steps come more than 25 ms after the step before, the page changes to 30 steps each second. If a third of these are also late, it stops all movement and draws shadows without blur. A fallback stays on until the tab is closed.
- It has two color sets, one for light mode and one for dark mode.

## Structure

```text
Agents on any machine
        │
  MCP over HTTPS
        │
 factkeep server ── SQLite file ── backup file ── cloud drive
```

One server owns one database. Clients do not hold copies, so there is no synchronization and no merge between machines. An MCP client needs only a URL and a key. If the server is not available, agents continue without shared memory.

The components are the official Rust MCP SDK (`rmcp`), Tokio, Axum and `rusqlite`.

## Tools

| Tool | Function |
|---|---|
| `find` | Search the current facts |
| `list` | Return only fact names, so that the agent can select by meaning |
| `get` | Read one fact, or one old revision of it |
| `put` | Create or update one fact |
| `retire` | Remove a fact from search and keep its revisions |
| `history` | Search the imported sessions of one project |

## Scope and keys

- You can revoke each key separately.
- Each fact belongs to one project or to the `global` scope. A search returns facts from the project and from `global`.
- This design is for one user. A cloud agent must get a key for one project only.
- Agents must not save secrets as facts.

## Search

- Search needs all words first. If no fact has all of them, it uses the same score as the hook with a lower limit, and says that these facts are only near.
- A joined word such as `agent-mem` matches only as a phrase.
- Use exact words and word stems, so that "signing" finds "signed".
- Let the agent save more search terms with a fact, for example "publish" and "go live" for a release fact.
- Use a fixed order. The same query on the same data gives the same result. Time and read counts do not change the order.
- Return three facts by default, within a byte limit. Never cut a fact. If a fact does not fit, return its key and revision.

## Backup and restore

- SQLite can keep temporary files next to the database while the server runs. Do not copy or synchronize the live file.
- A `backup` command writes one complete, consistent file while the server runs. A separate tool such as `rclone` uploads it.
- To restore, put the backup file on the new system and start the server.
- Access keys are not in the backup. A new server needs new keys.

## Not proven yet

- Hooks in Codex, because the user must trust them first
- MCP and hooks in the other harnesses
- The value of facts that an agent makes from history. A trial of two weeks counts reads and writes with `factkeep status`.

Later: hooks for the other harnesses, and imports if they contain useful sessions.

## Main risk

Agents can ignore the memory. Speed and storage do not correct that. Hooks can decrease this risk for reading. For writing, only the instructions can help, and an agent can ignore them. The trial shows how often agents read, write and find a useful fact.

## Evidence

These are small tests. All of them use synthetic data, except the history import. An unpublished Go prototype supplied the storage results. Only the section "First version" measures the Rust program.

### First version

One server with 8 virtual CPUs and 69,000 old messages. The search and hook times are medians.

| Measurement | Result |
|---|---:|
| Import of 15.9 GB of sessions, with upload, two runs | 44 s and 16 s |
| Maximum memory of the import, without upload | 93 MB |
| Maximum memory of the server | 112 MB |
| History search on the server | 4.8 ms |
| Hook request on the server | 0.3 ms |
| Complete hook on a different machine, with 15 ms network delay | 79 ms |

### Web page

Chrome without a GPU, 1440 × 900, with a processor that is made slower.

The screen rate was 60 steps each second.

| Processor | Middle time between two steps | Fallback at the end |
|---|---:|---|
| Normal | 17 ms | None |
| 4 times slower | 17 ms | None |
| 8 times slower | 17 ms | None |
| 20 times slower | 127 ms at 30 steps | No movement |

The server answers each request of the page in 50 ms or less with 82,000 old messages.

### Selection of facts for a prompt

An agent made 25 facts for one active project from its old sessions. Then we used 300 real prompts from the same project, and 20 new prompts with a known correct fact.

| Rule | Real prompts that got facts | Correct facts found |
|---|---:|---:|
| Two shared words | 74% | not measured |
| Score, limit 2.75 | 9% | 14 of 20 |

With two shared words, many facts did not relate to the prompt. The limit was selected with 20 other prompts, where the score found 18 correct facts. Agents wrote all known prompts, so prompts from the user can give a different result.

Different facts shared 36% of their words or less. Five facts with the same meaning but different words shared 53% or more. This is the reason for the limit of 40%.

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

### Import trial before the first code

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
