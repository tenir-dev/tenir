# Crates

Tenir is one Rust workspace. Each crate has one job, and the boundaries are deliberate: the charter's verdict is reached in one place, the generated tree is rendered in one place, and every outside system is reached through an adapter of its own.

The [building block view](../docs/architecture/05-building-block-view.md#level-2-the-crates) lists every crate, what it holds and what it depends on, with a diagram generated from the manifests. The end-to-end suite is a crate too, under [`suite/`](../suite/).
