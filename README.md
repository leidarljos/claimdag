<p align="center">
  <img src="docs/logo/icon.svg" width="120" height="120" alt="claimdag">
</p>

# claimdag

**What is claimable right now?** CAS claim and complete on a DAG. One writer. Unpacked Cap'n on disk.

The host process is the sole mutator. Snapshot is `work.bin` (mmap).
This crate has no RPC surface.

Docs: https://leidarljos.github.io/claimdag/

| Page | What it answers |
|---|---|
| [Install](https://leidarljos.github.io/claimdag/install.html) | Linux and macOS archives, and a source build |
| [Getting started](https://leidarljos.github.io/claimdag/getting-started.html) | Upsert, claim, complete on a scratch graph |
| [How-to](https://leidarljos.github.io/claimdag/howto.html) | Leases, release, ready |
| [Concepts](https://leidarljos.github.io/claimdag/concepts.html) | Nodes, the parent edge, the dependency, the generation |
| [Reference](https://leidarljos.github.io/claimdag/reference.html) | Verbs, generation, snapshot |
| [API](https://leidarljos.github.io/claimdag/api.html) | Library items generated from the crate |
| [Explanation](https://leidarljos.github.io/claimdag/explanation.html) | Why completing leaves the tracker ticket unchanged |
| [Changelog](https://leidarljos.github.io/claimdag/changelog.html) | What each version changed |

The seat that claims through this graph is documented at https://leidarljos.github.io.

```console
$ cargo add claimdag
$ cargo binstall claimdag-cli claimdag-mcp claimdag-tui
```

`cargo binstall` fetches the prebuilt binaries from the GitHub release.
`cargo install --locked` takes the same crate names and builds from source.
From a checkout of this repository, install onto `PATH` with:

```console
$ cargo install --locked --path crates/claimdag-cli
$ cargo install --locked --path crates/claimdag-mcp
$ cargo install --locked --path crates/claimdag-tui
```

## First minute

```console
$ export CLAIMDAG_DIR=/tmp/demo-claims
$ a=$(claimdag upsert --summary "parse the manifest header")
$ b=$(claimdag upsert --summary "reject a manifest with no header" --parent $a)
$ claimdag link $a $b
$ claimdag list
71368334...  todo  task  gen=1  reject a manifest with no header
092dca29...  ready  task  gen=1  parse the manifest header
```

```console
$ me=$(printf '%032x' 7)
$ a=$(claimdag --dir /tmp/demo-seat upsert --summary "land the adapter")
$ b=$(claimdag --dir /tmp/demo-seat upsert --summary "write the tree")
$ claimdag --dir /tmp/demo-seat link $a $b
$ claimdag --dir /tmp/demo-seat list
$ claimdag --dir /tmp/demo-seat list --json --all
$ claimdag --dir /tmp/demo-seat claim $a --assignee $me
$ claimdag --dir /tmp/demo-seat release $a --actor $me
$ claimdag --dir /tmp/demo-seat complete $a --actor $me
$ claimdag --dir /tmp/demo-seat archive $a
```

## Law

- One in-process graph. The host is the sole mutator.
- Snapshot is unpacked Cap'n `work.bin`. Hosts mmap it.
- Ids are 128-bit `WorkId`. Kind, status, and role are closed enums.
- Summary is the only open text field.
- `claim` is CAS on `gen` (omit `--gen` to ignore). Terminal is sticky.
- `archive` sets a flag on a terminal node. The status stays the terminal status it already had. The node stays in the snapshot.
- Default `list` is live work only (`--terminal`, `--archived`, `--all`). `--status`, `--assignee`, `--kind` and `-n` narrow that view.
- `link` records an edge. Hard, needs, pin and history block; advisory does not. A blocking cycle exits 3.
- `ready` is unblocked and unheld, deepest chain first. Take the first one.

## Which ready node

`ready` orders by the longest chain of unfinished work below a node, unit
cost, then recency, then id: the list-scheduling priority (Hu, DOI
10.1287/opre.9.6.841; Graham, DOI 10.1137/0117039; HEFT, DOI 10.1109/71.993206).
Every row carries `waiting_below`, so the order is on the row.

For multi-worker concurrency, `ready --balanced` and `claim-next` apply the Power
of Two Choices (P2C) bounded by critical slack (delta). Probes are seeded with
the requesting worker ID to prevent herding on the top node while strictly prioritizing
role affinity and preserving critical path progress.

## WorkGraph pane

`claimdag-tui` draws the parent forest.
It claims, completes and archives through the same `WorkGraph` calls the command line makes.
A call that records a warning on the command line records it in the pane too.
Bindings, the actor id and the handle names are in the [how-to](https://leidarljos.github.io/claimdag/howto.html).

```console
$ CLAIMDAG_DIR=/tmp/demo-seat claimdag-tui
```

Docs: [docs/orgmode/architecture.org](docs/orgmode/architecture.org).
Schema: [schema/claimdag.capnp](schema/claimdag.capnp).

License: MIT OR Apache-2.0.
