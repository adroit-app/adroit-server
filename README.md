# Adroit Server

Runs where the agents run — the work host, the agents' drivers, the terminal
host for shells and the agents' MCP — and serves Adroit's clients over [Adroit Link](https://github.com/adroit-app/adroit-link).

```sh
# Serve this machine's work to clients, here and paired ones elsewhere.
adroit-server remote gateway            # listens on the local socket and on TCP 7413

# Let another machine in: it shows a code, you type it here.
adroit-server remote pair
adroit-server remote devices
adroit-server remote revoke <fingerprint>
```

A client of the same user on this machine links through the local socket with
no pairing. Desktop starts the server on its own machine and links to it so.

## Development

Enter the development shell with `nix develop` (or copy `.envrc.sample` to
`.envrc` and `direnv allow`), then:

```sh
just fmt   # format every source
just ci    # everything CI runs: format check, lint, tests
```

The design lives in [docs/concept.md](docs/concept.md), the decisions behind it
in [docs/adr/](docs/adr/), and the behaviour it promises in
[docs/spec/](docs/spec/).

## License

MIT. See [LICENSE](LICENSE). The fonts in `assets/fonts/` are under the SIL
Open Font License; see `assets/fonts/OFL.txt`.
