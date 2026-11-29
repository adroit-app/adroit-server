# Drive each agent through its own protocol

Status: Accepted

## Context

Adroit read each agent's terminal and typed into it, which ties every client
to a terminal and to screen rules that break as the agents' TUIs change. Each
agent offers a protocol of its own: Codex's app server, Pi's RPC mode,
OpenCode's HTTP server, Claude Code's headless mode.

## Decision

A driver per agent speaks the agent's own protocol and turns what the agent
says into one set of session events every client draws. Claude Code is driven
as the user installed and signed it in — `claude -p` with stream-json in and
out — with approvals through its documented permission prompt tool, not
through the Agent SDK. The agent's own TUI stays one step away for what the
events do not show.

## Alternatives considered

- Keep reading terminals. Every client would need a terminal and screen rules.
- The Agent SDK for Claude Code. Anthropic asks developers building on the SDK
  to use API key authentication, while a user's own unmodified Claude Code,
  signed in with their own subscription, is ordinary use; and the SDK's
  control protocol has no public specification.

## Consequences

- What a session did is told the same way whichever agent ran it.
- The agent's own records stay the truth; the server's log is a cache.
- A protocol change in an agent changes one driver.
