# Concept

This document describes what Adroit Server is for and the ideas every design
decision rests on. It is rewritten in place as the concept evolves; decisions
built on it are recorded as ADRs.

## What it is

The part of Adroit that runs where the agents run. It keeps the work: the
sessions, the places they run in, delegation between them, drafts, messages
and task trees, the drivers the sessions run through, and the terminal host
the shells live in. Adroit's clients — Desktop, the CLI, and later iOS and the
Web — reach it over Adroit Link, on this machine or from another.

## Who it is for

People who work with many coding agents at once, from one machine or several,
and who want their sessions to go on whatever happens to the window they
watch them in.

## Principles

- **Sessions are peers that answer to the user.** A session the server runs
  belongs to the user, whichever session or client started it.
- **Sessions outlive their clients.** Closing a window, or losing the network,
  ends nothing on the server.
- **Any agent, through its own protocol.** The server drives each agent
  through the SDK or protocol the agent offers and turns what it says into
  events every client draws the same way. The agent's own TUI stays one step
  away, for whatever the events do not show.
- **The agent's records are the truth.** What a conversation did is what the
  agent recorded. The server's event log is a cache, for replaying to clients
  and for what is still in flight, and can always be rebuilt from those
  records.
- **One way in.** Every client, local or remote, reaches the server through the
  same link, trusted by its key alone.

## What it does not do

- Draw anything. The clients draw the work and the sessions.
- Reach the network from outside. Tailscale and the like do that.
