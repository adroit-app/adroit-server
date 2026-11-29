# Serve every client through one link endpoint

Status: Accepted

## Context

Adroit's window reached the work host and the terminal host through their
sockets, and a remote window through a gateway that relayed each over TLS.
The clients now include a CLI, a browser and a phone.

## Decision

The server's link endpoint is the one way in. A client of the server's own
user links on its local socket with no pairing, any other over TCP or a
WebSocket once it has paired, and every stream it opens is served by the
endpoint or relayed to the host it names.

## Alternatives considered

- Keep the gateway beside the hosts' sockets. Local and remote clients would
  take different paths, and the browser could not use the TLS the gateway
  pinned keys with.

## Consequences

- The endpoint is what a service manager runs; it keeps the hosts up.
- The hosts' own sockets stay private to the machine.
