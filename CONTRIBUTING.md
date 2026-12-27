# Contributing to Team Harness

Start with [the local walkthrough](docs/getting-started.md). For full development checks install Git, GNU Make and Python 3 in addition to the [pinned Rust toolchain](rust-toolchain.toml). Use Cell CLI v0.13.0 for local service runs and packaging.

## Workspace

One [Cargo workspace](Cargo.toml) and one [lockfile](Cargo.lock) cover two independently built applications.

| Package | Entry | Build from the root | Output |
| --- | --- | --- | --- |
| `th` | [Native CLI](apps/th/src/main.rs) | `make build-cli` | `target/release/th` |
| `th-server` | [Cell service](apps/th-server/README.md) | `make build-server` | `target/wasm32-wasip2/release/th_server.wasm` |

Keep application entry points independent. The service composes the [history](modules/history/) and [publish](modules/publish/) modules. Keep business rules and adapters in the owning module. Declare dependencies in Cargo. The server build runs from the application directory so it shares [release settings](apps/th-server/.cargo/config.toml) with Cell.

## Prepare a release candidate

Use a clean checkout of the same commit on both platforms. The Make targets use [the release build wrapper](scripts/release_build.py) to remap local directories in native and Wasm binaries. Run `make verify integration package-cli`, `python3 scripts/command_reference.py --check`, the [service checks](docs/getting-started.md#check-the-local-service) and `make pack`.

Combine the two native archives in a fresh staging directory. Check that both builds produced identical `VERSION`, `install.sh` and standalone `skills/th/` files. Confirm the archived executables, modes and Skill guidance against their builds. Generate one `SHA256SUMS` for the two archives, `VERSION` and `install.sh`. These five files are the release assets. The standalone Skill comes from the matching source revision. Keep the Cell service deployment separate.

Test both installation routes in empty home directories. After publication, check the unauthenticated download, stable version lookup and checksums against the approved candidate before announcing it.

### Verify the Linux login prerequisite

Use the [offline check](scripts/check_linux_release.py) when the release operator needs a result from Linux. From the checkout root, set `ARCHIVE` to the trusted Linux x86-64 tarball, `VERSION` to the version without its `v` prefix and `SHA256` to the independently verified digest. Generate a fresh request on the reviewing machine with `python3 -IB -c 'import secrets; print(secrets.token_hex(16))'`. Use that value for `REQUEST` on both sides.

On a disposable, unprivileged Linux x86-64 target with only loopback, no shared mounts or credentials, and an executable temporary directory, run the following once. Use a new private directory for the receipt.

```sh
python3 -IB scripts/check_linux_release.py --archive "$ARCHIVE" --sha256 "$SHA256" \
  --version "$VERSION" --request "$REQUEST" > receipt.json
```

The check runs the approved binary in fresh homes with empty test stores. It expects the private store to reach `LOGIN_REQUIRED` and the directory readable by others to return `CREDENTIAL_STORE_UNAVAILABLE`. It performs no login or repair. Keep an inconclusive result separate from a successful check.

Return only a successful receipt through the approved channel. On the reviewing machine, use the same request and a locally verified copy of the archive. This step does not execute the binary.

```sh
python3 -IB scripts/check_linux_release.py --archive "$ARCHIVE" --sha256 "$SHA256" \
  --version "$VERSION" --request "$REQUEST" --receipt receipt.json
```

The review checks the release, request and profile results. The caller must separately verify the sender, authorization and original observation, and reject duplicate or withdrawn requests. A JSON file alone cannot prove where it came from.

## Design commands for coding agents

People and agents use the same executable and permissions. After changing a command, run `make build-cli` and `python3 scripts/command_reference.py`. Check the [rendered reference](docs/commands.md) and run `python3 scripts/command_reference.py --check` against that binary.

- Keep task guidance in the official `th` Skill. Generate help and the machine-readable command schema from the same definitions. Describe required inputs, effects, prerequisites and recovery options.
- Provide explicit arguments for interactive choices. With `--non-interactive` or `--json`, return promptly when a decision or personal sign-in is needed. Avoid opening a browser or prompting through a subprocess.
- Keep JSON output parseable on its own, including failures. Put progress on stderr. Give callers stable exit codes, blockers and the evidence needed to verify an operation or resume it safely. A readiness check grants no permission to write.
- Exercise a real task in a fresh agent session. Check both success and interruption. For a write with an uncertain outcome, verify the original request before repeating it.

For client distribution changes, test standalone Skill installation and the copy packaged with the CLI. Check first use, offline reuse, concurrent updates and failed downloads. Verify that an upgrade preserves independent Skills, personal edits and outstanding requests.

## Verify a change

Run `make verify` at the repository root. It checks the dependency graph, formatting and Clippy, runs tests and builds both applications. The following targets isolate common problems.

| Command | Scope |
| --- | --- |
| `make architecture` | Check workspace boundaries and write `target/architecture/module-graph.json` |
| `make fmt-check` | Check formatting without rewriting files |
| `make check` | Run native and Wasm Clippy checks |
| `make test` | Run the workspace tests, including real Git, loopback servers and private terminals |
| `make build` | Build both release targets |
| `make integration` | Run CLI to service tests with local Git, isolated accounts, terminal and Secrets fixtures |
| `python3 -B scripts/secrets_cell.py` | With the Cargo cache populated and Cell CLI available, check Secrets permissions, concurrent writes and backup recovery in two disposable local environments with synthetic keys |
| `make package-cli` | Write a platform archive, checksums and standalone Skill under `target/distribution/` |
| `TH_TEST_LARGE_HISTORY=1 cargo test -p th --locked --test git_flow -- --nocapture` | Exercise 100 and 256 MiB synthetic Git histories locally. Allow several GiB of free space. |

After a service change, keep the HTTP behavior, OpenAPI operation and health guidance consistent. Run [the local smoke checks](docs/getting-started.md#check-the-local-service) and `make pack`. Include the platform, observed result and any remaining limitations in the change description. Use synthetic examples and omit credentials and private project details. See [security reporting](SECURITY.md) for sensitive issues.

## User service and message tests

Run these checks at the source root. The debug fixtures isolate HOME, use a private user manager double and simulate Codex over stdio. The ignored daemon checks wait for a real minute boundary and measure actual HTTP read intervals against a scripted loopback route. The Cell exercise starts a temporary local development service with synthetic identities and a disposable Workspace. It requires the pinned Cell CLI and a populated Cargo cache.

```sh
cargo test --locked -p th --test daemon_flow --test agent_flow --test schedule -- --include-ignored
make integration
python3 -B apps/th-server/tests/mailbox_cell.py
```

Qualify login, crash restart and upgrades in disposable login sessions with the native user manager. Test Codex approvals and team delivery with dedicated conversations and accounts on two machines. Keep these checks separate from local simulation.
