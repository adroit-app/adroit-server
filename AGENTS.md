# Adroit Server

Runs where the agents run — the work host, the agents' drivers, the terminal
host for shells and the agents' MCP — and serves Adroit's clients over Adroit Link.

## How it is built

- **Test first.** Red → green → refactor. Write the failing test before the
  code that makes it pass.
- **Each layer holds one thing.** Put a fact in the one layer that owns it,
  and nowhere else.

  | Layer | Holds |
  | --- | --- |
  | `docs/concept.md` | what this is and for whom |
  | `docs/adr/` | one decision and why it was made |
  | `docs/spec/` | the behaviour users and other components can rely on |
  | Tests | the details that pin the behaviour down: rules, boundaries, tables |
  | Code | how it is done |
  | Commits | why a change was made |
  | Comments | why it is not done another way |

  Before writing, fixing or reviewing a record, read `docs/adr/README.md`;
  before writing, fixing or reviewing a spec, read `docs/spec/README.md`.
  Follow their writing order.
- **Dependencies are current.** Before adding or bumping one, look up its
  latest release in the registry. Do not copy a version from memory or from
  another repository.

## Quality gate

Run `just ci` before reporting a change as done. CI runs the same recipe.

## Layout

| Path | What lives there |
| --- | --- |
| `crates/server/` | the `adroit-server` binary: which host, which command to run |
| `crates/host/` | the work host: the work, the sessions it drives and the shells it starts in the terminal host, delegation, its socket, the link endpoint that relays clients to it, and the commands sessions run |
| `crates/host/themes/` | the console themes Adroit comes with |
| `crates/host/terminfo/` | the terminfo entry the console's programs are given |
| `crates/host/nvim/` | the colorscheme the Neovims a session runs can choose to draw in the theme in force |
| `crates/host/tests/` | tests that start the terminal host and shells |
| `crates/agents/` | each agent's adapter: how Claude Code, Codex, Pi and OpenCode are started in their profiles' logins, resumed in their TUIs, and asked things beside their sessions |
| `crates/agents/pi/` | the extension, and its login helper, the Pi sessions the server drives load |
| `crates/agents/plugin/skills/` | the skill the Pi sessions the server drives load |
| `crates/term/` | the terminal host's client and server: felis terminals, their screens and keys |
| `crates/drivers/` | each agent's driver: its own protocol turned into session events, and session requests into what it takes |
| `crates/keeper/` | the keeper that holds the drivers apart from the server, and its client |
| `crates/vcs/` | what the server reads of and makes in git and jj repositories, and the repositories ghq keeps |
| `crates/sys/` | the Unix calls on files, processes and sockets the server makes, and what stands in for them on Windows |
| `assets/fonts/` | JetBrainsMono Nerd Font Mono, which the terminal host draws pictures of screens in, with its licences |
| `docs/` | concept, ADRs, specs |

## Language

- README, docs and commit messages: English
- Code comments, log and error messages: English

## Commits

Scoped Commits:

```
<scope>: <description>

<why this change is needed>
```

- The scope names where the change is, from the table below. Several scopes
  are joined with `, `; a change across the whole tree uses `treewide`.
- The description starts in lower case, has no trailing period, and stays
  within 72 characters.
- The body explains why. The code shows how; the tests show what.
- A release commit is `release: vX.Y.Z`.
- A breaking change says so in the body and carries a `BREAKING CHANGE:`
  trailer.

| Scope | Covers |
| --- | --- |
| `server` | `crates/server/` |
| `host` | `crates/host/` |
| `agents` | `crates/agents/` |
| `drivers` | `crates/drivers/` |
| `keeper` | `crates/keeper/` |
| `term` | `crates/term/` |
| `vcs` | `crates/vcs/` |
| `sys` | `crates/sys/` |
| `assets` | `assets/` |
| `docs` | `docs/concept.md`, `README.md`, `AGENTS.md` |
| `adr` | `docs/adr/` |
| `spec` | `docs/spec/` |
| `ci` | `.github/` |
| `nix` | `flake.nix`, `flake.lock` |
| `tooling` | `justfile`, `rust-toolchain.toml`, `Cargo.toml`, `.envrc.sample`, `.gitattributes` |
| `deps` | dependency updates |

Add a row when a new area appears.
