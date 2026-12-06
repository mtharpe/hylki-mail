# AI agent access (MCP)

From upstream 1.48 on, this fork uses upstream Hylki's MCP support (#577)
instead of its own earlier copy. Setup, permissions and limits are described
in [AI agents](DOCUMENTATION.md#ai-agents).

**Coming from the fork's own version.** The old single switch under
**Settings → Privacy → AI Assistants** is gone, and its setting does not
carry over. After updating, open **Settings → MCP**, turn access on, and
choose what each account shares: nothing is shared until you do. Copy the
**Command for the agent** from that page again if your agent's configuration
pointed at the old command.

The fork keeps one change on top of upstream: requests an agent had already
queued when access is switched off are dropped instead of carried out.
