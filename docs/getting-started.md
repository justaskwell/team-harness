# Run the development build

You can check the native executable and the local Wasm service independently. Run these commands from the repository root. Use synthetic data only. No team, deployment or GitHub credential for resource storage is needed.

## Check the CLI

Install Git and [rustup](https://rustup.rs/). Let rustup select the [pinned Rust toolchain](../rust-toolchain.toml). The first build requires access to the public dependency sources.

```sh
cargo build --locked --release -p th
./target/release/th --version
./target/release/th --help
```

Expect `th 0.1.0` and help listing the version and help options. This is the package version of the development build. You can stop here if you only need the native executable.

## Try the checkout with a coding agent

Open the repository in your coding agent and ask it to inspect the local build.

> Build the native CLI from this checkout. Report the version and commands it advertises. Leave my installed tools and agent settings unchanged.

The agent should run the executable under `target/release/` and report the same results as the terminal check above. This lets you distinguish the checkout from another program named `th` on your path. The official `th` Skill and installer are part of the [planned first release](../README.md#how-the-first-release-will-work). This check uses neither.

## Check the local service

Install GNU Make and put the [Cell CLI v0.9.0](https://github.com/opncool/cell-sdk/releases/tag/v0.9.0) executable on your path. The [workspace manifest](../Cargo.toml) uses the public [Cell SDK v0.9.0](https://github.com/opncool/cell-sdk/tree/v0.9.0). Check the selected CLI and start a local session.

```sh
make cell-check
make dev
```

Keep the first terminal open. In a second terminal at the same repository root, run

```sh
make smoke
```

Expect a successful health response, a method rejection, an unknown-path response and a successful MCP health invocation. [Service details](../apps/th-server/README.md) explain each check. Stop the first terminal with Ctrl-C.

## Create a local archive

```sh
make pack
```

The archive is written to `apps/th-server/.cell/artifacts/team-harness.tar.gz`. Packaging does not deploy the service. Use [troubleshooting](troubleshooting.md) if a step fails.
