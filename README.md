# factkeep

A shared memory for AI coding agents. When one agent learns why something was decided, all your agents can find it: on each machine, and in each harness that supports MCP.

- **Small:** one Rust server and one SQLite file. There is no LLM and no vector database to run.
- **Shared:** agents connect over HTTPS, and all of them see the same facts immediately.
- **Safe to change:** an agent cannot silently replace a fact that changed after it read that fact. Old revisions stay available.
- **Visible:** a web page shows you what the agents saved and how often they use it.
- **Easy to move:** one command writes a complete backup file.

This is an early version, so its commands and tools can still change.

## Install

Download the file for your system from the [releases](https://github.com/RandomCodeSpace/factkeep/releases): Linux, macOS or Windows. Extract it, and put the program `factkeep` in a folder of your `PATH`.

On a Mac, a file from a browser does not start, because it has no Apple signature. Run `xattr -d com.apple.quarantine factkeep` one time to permit it.

To build the program yourself, use `cargo build --release`.

## Set up the server

You need a Linux server with systemd and an HTTPS reverse proxy. Run these commands in the extracted folder:

```sh
sudo install -m 755 factkeep /usr/local/bin/
sudo useradd --system --home-dir /var/lib/factkeep --shell /usr/sbin/nologin factkeep
sudo cp deploy/factkeep.service /etc/systemd/system/
sudo systemctl enable --now factkeep
```

The server uses two local ports: `8377` for the agents and `8378` for the web page. For example, with Caddy as the proxy:

```caddy
factkeep.example.com {
	@agents path /v1/* /mcp /healthz
	handle @agents {
		reverse_proxy 127.0.0.1:8377
	}
	handle {
		encode zstd gzip
		basic_auth {
			NAME PASSWORD_HASH
		}
		reverse_proxy 127.0.0.1:8378
	}
}
```

Agents need a key, and factkeep checks it. **The web page has no login of its own**, so keep the `basic_auth` part or use a different login. The command `caddy hash-password` makes the hash. If you do not want the page, remove `--page` from the service file.

## Connect a machine

[Install](#install) the program on the machine, then:

1. Run `factkeep init https://factkeep.example.com`. This makes a key and prints its hash. The key stays on the machine.
2. On the server, run `sudo -u factkeep factkeep key --data /var/lib/factkeep add NAME HASH`. To permit only one project, add `--project owner/repo`.
3. On the machine, run `factkeep status` to test the connection.

## Connect an agent

Add the command `factkeep mcp` as an MCP server. For example, in Claude Code:

```sh
claude mcp add --scope user factkeep -- factkeep mcp
```

An agent that cannot run a local command can use the address `https://factkeep.example.com/mcp` with the header `Authorization: Bearer KEY`.

Agents can now find, save, correct and retire facts. A fact belongs to one project, or to all projects if it is one of your general preferences. You can also ask directly, for example "save this decision in factkeep".

### Give facts to the agent automatically

This is optional. A hook adds the facts that match your prompt, so the agent does not have to search. For Claude Code, add this to `~/.claude/settings.json`. For Codex, add it to `~/.codex/hooks.json`, then use `/hooks` to trust it.

```json
{
  "hooks": {
    "SessionStart": [{ "hooks": [{ "type": "command", "command": "factkeep hook", "timeout": 5 }] }],
    "UserPromptSubmit": [{ "hooks": [{ "type": "command", "command": "factkeep hook", "timeout": 5 }] }]
  }
}
```

## Look at the memory

Open `https://factkeep.example.com` in a browser. The page shows the facts of each project, their changes, and how often your agents search, read and save. It is read-only.

## Back up and restore

This command writes one complete file while the server runs:

```sh
sudo -u factkeep factkeep backup --data /var/lib/factkeep FILE
```

The files `deploy/factkeep-backup.*` do this each day and upload the file with an encrypted `rclone` remote.

To restore, put the file in an empty folder as `factkeep.db` and run `factkeep serve --data FOLDER`. Then connect each machine again, because the keys are not in the backup.

## More

[DESIGN.md](DESIGN.md) contains the decisions, the measurements and the limits.

[MIT](LICENSE) license
