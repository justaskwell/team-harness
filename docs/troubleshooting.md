# Troubleshooting the development build

Start at the repository root. These checks apply to the [current development build](../README.md).

| Symptom | Check | Next step |
| --- | --- | --- |
| The agent finds a different `th` | Compare the executable it used with `./target/release/th --version` from the checkout | Give it the path to the local build. Leave other installations intact. |
| The agent finds only a health skill | Inspect the [service skill](../apps/th-server/_cell/SKILL.md) | This skill checks the service. The official client Skill is still in development. Use the [source walkthrough](getting-started.md#try-the-checkout-with-a-coding-agent). |
| Only help and version appear | Run `./target/release/th --help` | These are the available CLI operations. Team commands are still in development. |
| Cargo cannot resolve the SDK on a fresh checkout | Check access to the public repository in [Cargo.toml](../Cargo.toml) and to crates.io | Restore dependency access and retry the locked build. A sibling SDK checkout is unnecessary. |
| Rust reports a missing Wasm target | Run `rustup show active-toolchain` and `rustup target list --installed` from the checkout | Use the [configured toolchain](../rust-toolchain.toml) and install `wasm32-wasip2` for that toolchain. |
| `make cell-check` reports a missing or different CLI | Inspect the executable path printed by Make | Use `make cell-check CELL=/absolute/path/to/cell` with the matching release. Supply the same override to dev, smoke and pack. |
| Smoke checks cannot reach a session | Check the first terminal for a build error or a stopped session | Run `make dev` from this checkout and leave it running while invoking `make smoke` from the same checkout. |
| Direct HTTP access returns 401 | The local service uses private transport | Use the authenticated local Cell invocation through `make smoke`. Keep session credentials private. |
| A package uses a different name than the Cargo crate | Check [cell.json](../apps/th-server/cell.json) | Look for `team-harness.tar.gz` in the service artifact directory. |

For an unresolved failure, include the operating system, tool versions, command and a sanitized error. Remove local secrets and sensitive paths from any report.
