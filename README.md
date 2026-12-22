# registry-open-vsx

The [Open VSX](https://open-vsx.org) registry interface for
[Pedagog](https://github.com/pedagog-org/pedagog): VS Code extensions for assignments and
workspaces. Pedagog calls it through contract 1 of `pedagog-registry` (`crates/registry`
in the Pedagog repo).

- `versions`: every version of an extension, with its Linux targets and `engines.vscode`
  range.
- `lock`: the files for the wanted versions, for the context's targets and `vscode`
  version, with their dependencies (`extensionDependencies`) and pack members
  (`extensionPack`). A missing dependency is an error; a missing pack member is left out,
  with a note on its pack (`extension pack ms-python.python`) in the answer. The note
  says why and what to do from the context's `missing` (the recipe's list of what Open
  VSX lacks, such as Pylance, which Microsoft licenses only for its own VS Code), or
  else that it may be licensed only for Microsoft's VS Code and to search open-vsx.org
  for an alternative.
- `verify`: checks a downloaded VSIX against its sha256 and its Ed25519 signature
  (`.sigzip`), offline, with the key recorded in the lock.
- `signals`: deprecated extensions and their replacements.

Two binaries:

- `open-vsx`: the interface.
- `open-vsx-replay`: a fake Open VSX that serves the recorded responses in `fixtures/`
  (redirects included), for tests and Pedagog's end-to-end tests.

## Running it

One call, the request on stdin and the answer on stdout:

```sh
echo '{"contract":1,"operation":"versions","id":"ms-python.debugpy"}' \
  | cargo run -q --bin open-vsx -- versions
```

Over HTTP, as Pedagog runs it on an instance:

```sh
cargo run --bin open-vsx -- listen
curl -s localhost:8080/ready
curl -s localhost:8080/v1/lock -d '{"contract":1,"operation":"lock",
  "wanted":[{"id":"ms-python.debugpy","version":"2026.6.0"}],
  "context":{"targets":["linux-arm64","linux-x64"],"requires":{"vscode":"1.127.0"}}}'
```

Against the recorded responses instead of open-vsx.org:

```sh
OPEN_VSX_REPLAY_LISTEN=127.0.0.1:8081 cargo run --bin open-vsx-replay &
OPEN_VSX_URL=http://127.0.0.1:8081 cargo run --bin open-vsx -- listen
```

The image runs `open-vsx listen` as a non-root user; an operation as its argument makes
one call instead, as Pedagog's container runner does:

```sh
podman build -t registry-open-vsx .
podman run --rm -p 8080:8080 registry-open-vsx
podman run --rm -p 8081:8080 --entrypoint open-vsx-replay registry-open-vsx
echo '{"contract":1,"operation":"signals","ids":["rust-lang.rust"]}' \
  | podman run --rm -i registry-open-vsx signals
```

## Environment

| Variable | Used by | Default | |
| --- | --- | --- | --- |
| `OPEN_VSX_URL` | `open-vsx` | `https://open-vsx.org` | The Open VSX to ask: the replay, or a self-hosted one. |
| `PEDAGOG_LISTEN` | `open-vsx listen` | `0.0.0.0:8080` | Where to listen. |
| `PEDAGOG_CALL_DEADLINE` | `open-vsx listen` | `15` | Seconds per call. |
| `OPEN_VSX_REPLAY_LISTEN` | `open-vsx-replay` | `0.0.0.0:8080` | Where to listen. |
| `OPEN_VSX_FIXTURES` | `open-vsx-replay` | `fixtures` | The recorded responses (`/fixtures` in the image). |

## Tests and recordings

```sh
cargo test
```

The tests run against `fixtures/` through the replay, with no network. To record them
again from open-vsx.org (the tests' expectations may then need updating, as newer
versions appear):

```sh
rm -rf fixtures && OPEN_VSX_RECORD=1 cargo test
```

`open-vsx-replay --record` does the same for whatever is asked of it, for recording
calls the tests don't make.

## Licence

AGPL-3.0, like Pedagog.
