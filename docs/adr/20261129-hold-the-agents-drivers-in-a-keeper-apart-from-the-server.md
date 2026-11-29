# Hold the agents' drivers in a keeper apart from the server

Status: Accepted

## Context

The server is replaced on every update. Codex and Pi end with the stdio of
whoever started them, and Claude Code loses the turn in flight, so a driver
that is the server's own child ends its session whenever the server is
replaced.

## Decision

Each session's driver runs as a child of the keeper, a small long-lived
process that holds its stdin and its output, numbered by offset, and knows
nothing of agents. The server attaches from the offset it last read, and the
driver numbers the session's events itself, so a server that starts again
rebuilds every log with the numbers it had.

## Alternatives considered

- Drivers as the server's own children. Every update would end every session.
- Each agent reached again on its own: Codex's app server on a socket,
  OpenCode's server. Claude Code and Pi have nothing to reach again, so they
  would still need a holder.

## Consequences

- The keeper's protocol changes rarely, so it outlives many servers.
- A session's events keep their numbers across servers, and clients resume
  their logs from where they left off.
- What the keeper holds is bounded; older output is let go of, and a client
  is told where the log starts.
