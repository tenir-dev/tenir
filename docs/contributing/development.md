# Development

How to build Tenir, run it from a checkout, and find your way around the code. Start with [CONTRIBUTING.md](../../CONTRIBUTING.md) for the workflow and the rules of a pull request.

## Build

Rust is pinned in `rust-toolchain.toml`; `rustup` installs that version the first time you build.

```bash
cargo build --workspace          # every crate, debug
cargo build --release -p tenir   # the CLI, optimised
target/debug/tenir --help
```

The release workflow builds static Linux binaries with `cargo zigbuild` for `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl`, and a macOS binary for `aarch64-apple-darwin`. You do not need zig for development.

## The four checks

Every commit passes these. CI runs them on every pull request, each as its own step:

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check
```

`cargo deny check` checks the licences and advisories of every dependency against `deny.toml`. A new dependency with a licence that is not allowed there needs a reason in the pull request.

## Where things are

- **A command** lives in `crates/tenir/src/cmd/`, one file per command. What it does in a person's name usually lives in `crates/tenir-api`.
- **The keeper's loop** is `crates/tenir-keeper/src/loop.rs`; each tick is `Keeper::tick` in `crates/tenir-keeper/src/lib.rs`, and the rest of that crate is one module per concern: plans, steps, checks, repairs, runs, decisions, drafts.
- **What the charter allows** is decided only in `crates/tenir-charter`. The gate (`tenir verify`) and the keeper both call it.
- **The generated tree** is rendered only in `crates/tenir-packs/src/render/`.
- **The record's file formats** are Rust types in `crates/tenir-record`, from which the JSON schemas in `schemas/` and [`docs/reference/record.md`](../reference/record.md) are generated.

[`crates/README.md`](../../crates/README.md) lists every crate, and [the architecture](../architecture.md) says how they fit together.

## Running the keeper from a checkout

The keeper runs inside a cluster, as `tenir keeper`, with the image that `tenir install` names. To run your checkout's keeper against a real cluster, use the end-to-end suite: it builds an image from the checkout, pushes it to the kind registry, and runs the keeper's code in-process against the cluster. See [testing](testing.md).

## Style

- Lints are set once, in the workspace's `Cargo.toml`, and every crate inherits them.
- Errors that a person reads say what is wrong and, where they can, what to do.
- Comments say why, not what. A module opens with a comment that says what it is for.
- British spelling, as the code already uses.
