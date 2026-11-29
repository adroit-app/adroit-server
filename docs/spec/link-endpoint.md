# The link endpoint

`adroit-server remote gateway` is the one way into the server. Clients of the
server's own user link on its local socket with no pairing; every other client
links over TCP, on 7413 unless `--listen` names another address, once it has
paired (`adroit-server remote pair`). The link itself is specified in
adroit-link's `docs/spec/wire.md`.

## One port for links and for Adroit Web

The TCP port carries a link as a raw byte stream or as a WebSocket. A browser
that opens the same address over plain HTTP is given Adroit Web, the browser
client, which then links back to that address with no address typed.

- Adroit Web is given from the folder `--web` names, or else from the one
  installed with the server: `web/` beside the program, as a release tarball
  unpacks, or `share/adroit-server/web/` under its prefix. A server without one
  says so.
- The files are public and only read; only the link admits anyone, so having
  the page lets nobody in.
- Nothing outside that folder is ever given, whatever the path asks for.
- `remote enable --web <dir>` starts the service with that folder.
