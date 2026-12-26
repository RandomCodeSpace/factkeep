# factkeep

A shared memory for AI coding agents. Each agent can read and write the same facts, on any machine and in any harness that supports remote MCP servers.

**Status: design.** There is no code yet. Read [DESIGN.md](DESIGN.md) for the decisions, the test results and the open questions.

## Idea

- One small Rust server stores short facts in one SQLite file.
- Agents connect through MCP over HTTPS.
- The server uses no LLM and no embeddings. The agent decides what to save, what to search for and what a fact means.
- An agent cannot silently replace a fact that changed after it read that fact.
- One command writes a complete backup file. You can copy that file to a cloud drive and restore it on a different system.

## Not in the first version

- Vector search
- Automatic capture of conversations
- Background summaries
- Knowledge graphs
- Synchronization between databases

## License

[MIT](LICENSE)
