# Design

This document records the design before the first code. Each item is **decided**, **proposed** or **open**.

## Decided

| Topic | Decision |
|---|---|
| Language | Rust |
| Intelligence | No LLM and no embeddings in the server. The connected agent interprets the facts. |
| Storage | One SQLite database that can be backed up as one file and restored on a different system |

## Proposed

### Structure

```text
Agents on any machine
        │
  MCP over HTTPS
        │
 factkeep server ── SQLite file ── backup file ── cloud drive
```

One server owns one database. Clients do not hold copies, so there is no synchronization and no merge between machines. A client needs only a URL and a key. If the server is not available, agents continue without shared memory.

Proposed components are the official Rust MCP SDK (`rmcp`), Tokio, Axum and `rusqlite`.

### Facts

- One key identifies one fact that can change independently, for example `release/signing` and `release/checks`.
- Each change creates a new revision. Old revisions stay available.
- An update must give the revision that the agent read. If the fact changed after that, the server rejects the update and returns the current revision. The agent then reads both texts and writes a combined fact.
- The server never decides which statement is true.

### Tools

| Tool | Function |
|---|---|
| `find` | Search the current facts |
| `list` | Return only fact names, so that the agent can select by meaning |
| `get` | Read one fact, or one old revision of it |
| `put` | Create or update one fact |
| `retire` | Remove a fact from search and keep its history |

### Scope and keys

- Each machine has one key. You can revoke each key separately.
- Each fact belongs to one project or to the `global` scope. A search returns facts from the project and from `global`.
- This design is for one user. Each key can read all projects.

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

## Open

1. **Host:** Which machine runs the server permanently?
2. **Network:** Do only private machines connect, or also cloud agents? A private network is sufficient for private machines. Cloud agents need a public HTTPS address.
3. **Encryption:** Is the backup encrypted before upload? If it is, the user must keep the password in a safe place, because a restore is not possible without it.

## Main risk

Agents can ignore the memory. Speed and storage do not correct that. The proposal is to build a small version, use it for two weeks, and count how often agents read, write and find a useful fact.

## Evidence

These are small tests with synthetic data. An unpublished Go prototype supplied the storage results. None of them measures the Rust server, which does not exist yet.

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

### Rust and Go MCP SDKs

Both servers returned fixed content without a database or TLS, on the same host.

| Clients | Go median | Rust median |
|---:|---:|---:|
| 1 | 297.6 µs | 227.1 µs |
| 3 | 270.5 µs | 128.0 µs |

The difference is less than 0.2 ms for each call. This test compares two implementations. It does not show which language is fastest in general.
