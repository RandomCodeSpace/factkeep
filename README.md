# factkeep

A shared memory for AI coding agents. Each agent can read and write the same facts, on any machine and in any harness that supports remote MCP servers.

**Status: first version, in trial.** Read [DESIGN.md](DESIGN.md) for the decisions, the test results and the limits.

## Idea

- One small Rust server stores short facts in one SQLite file.
- Agents connect through MCP over HTTPS, or through a local MCP command that forwards the calls.
- Optional hooks give matching facts to Claude Code and Codex automatically.
- Old sessions of Claude Code, Codex, OpenCode and T3 Code can be imported one time and searched.
- The server uses no LLM and no embeddings. The agent decides what to save, what to search for and what a fact means.
- An agent cannot silently replace a fact that changed after it read that fact.
- One command writes a complete backup file. You can copy that file to a cloud drive and restore it on a different system.

## Set up the server

Build the program with `cargo build --release`. On a Linux server with systemd:

```sh
sudo install -m 755 target/release/factkeep /usr/local/bin/
sudo useradd --system --home-dir /var/lib/factkeep --shell /usr/sbin/nologin factkeep
sudo cp deploy/factkeep.service /etc/systemd/system/
sudo systemctl enable --now factkeep
```

The server listens on `127.0.0.1:8377`. Put an HTTPS reverse proxy in front of it, for example Caddy:

```caddy
factkeep.example.com {
	reverse_proxy 127.0.0.1:8377
}
```

## Connect a machine

1. On the machine, run `factkeep init https://factkeep.example.com`. This makes a key and prints its hash. The key stays on the machine.
2. On the server, run `sudo -u factkeep factkeep key --data /var/lib/factkeep add NAME HASH`. Add `--project owner/repo` for a key that opens only one project.
3. On the machine, run `factkeep status` to test the connection.

**MCP:** add the command `factkeep mcp` as an MCP server. For example, in Claude Code: `claude mcp add --scope user factkeep -- factkeep mcp`. An agent that cannot run a local command can use `https://factkeep.example.com/mcp` with the header `Authorization: Bearer KEY`.

**Hooks (optional):** run `factkeep hook` for the events `SessionStart` and `UserPromptSubmit`. Use this in `~/.claude/settings.json` for Claude Code, or in `~/.codex/hooks.json` for Codex. In Codex, use `/hooks` to trust the hooks.

```json
{
  "hooks": {
    "SessionStart": [{ "hooks": [{ "type": "command", "command": "factkeep hook", "timeout": 5 }] }],
    "UserPromptSubmit": [{ "hooks": [{ "type": "command", "command": "factkeep hook", "timeout": 5 }] }]
  }
}
```

**Old sessions:** run `factkeep import --dry-run`, then `factkeep import`. The import replaces text that looks like a key or a password. This check does not find every secret.

## Read the memory on a web page

`factkeep serve --page 127.0.0.1:8378` also shows the memory as a web page: the facts with their changes, the old sessions by day, and how often agents use the memory. The page cannot change anything. `deploy/factkeep.service` turns it on.

**The page has no login.** It shows all facts and old sessions, so put a login in front of it. For example, with a user name and a password in Caddy:

```caddy
factkeep.example.com {
	@agents path /v1/* /mcp /healthz
	handle @agents {
		reverse_proxy 127.0.0.1:8377
	}
	handle {
		encode zstd gzip
		basic_auth {
			NAME HASH_FROM_CADDY_HASH_PASSWORD
		}
		reverse_proxy 127.0.0.1:8378
	}
}
```

## Back up and restore

`factkeep backup --data /var/lib/factkeep FILE` writes one complete file while the server runs. The files `deploy/factkeep-backup.*` do this each day and upload the file with an encrypted `rclone` remote.

To restore, put the file in an empty folder as `factkeep.db` and run `factkeep serve --data FOLDER`. Then connect each machine again, because the keys are not in the backup.

## Not in the first version

- Vector search
- Automatic capture of conversations
- Background summaries
- Knowledge graphs
- Synchronization between databases

## License

[MIT](LICENSE)
