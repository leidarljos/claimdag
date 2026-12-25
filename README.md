<p align="center">
  <img src="docs/logo/icon.svg" width="120" height="120" alt="claimdag">
</p>

# claimdag

**What is this session handing out?** claimdag keeps the work of one session as
a graph. A node is claimable once nothing blocks it. A claim is an atomic
compare-and-swap, so two workers cannot both take one node.

Docs: https://leidarljos.github.io/claimdag/

| Page | What it answers |
|---|---|
| [Install](https://leidarljos.github.io/claimdag/install.html) | Linux and macOS archives, and a source build |
| [Getting started](https://leidarljos.github.io/claimdag/getting-started.html) | Add, claim and complete a task on a scratch graph |
| [How-to](https://leidarljos.github.io/claimdag/howto.html) | Leases, release, ready |
| [Concepts](https://leidarljos.github.io/claimdag/concepts.html) | Nodes, the parent edge, the dependency, the generation |
| [Reference](https://leidarljos.github.io/claimdag/reference.html) | Verbs, generation, snapshot |
| [API](https://leidarljos.github.io/claimdag/api.html) | Library items generated from the crate |
| [Explanation](https://leidarljos.github.io/claimdag/explanation.html) | Why completing leaves the tracker ticket unchanged |
| [Changelog](https://leidarljos.github.io/claimdag/changelog.html) | What each version changed |

`ljos`, the command that claims a ticket's work in this graph: https://leidarljos.github.io.

## Install

```console
$ cargo binstall claimdag-cli claimdag-mcp claimdag-tui   # the prebuilt binaries
$ cargo add claimdag                                      # the library
```

`cargo install --locked` takes the same names and builds from source. In a
checkout, `cargo install --locked --path crates/claimdag-cli` installs that
tree, and the other two are beside it.

## First minute

```console
$ export CLAIMDAG_DIR=/tmp/demo-claims
$ a=$(claimdag upsert --summary "parse the manifest header")
$ b=$(claimdag upsert --summary "reject a manifest with no header" --parent $a)
$ claimdag link $a $b
092dca29...  71368334...
$ claimdag list
71368334...  todo  task  gen=1  reject a manifest with no header
092dca29...  ready  task  gen=1  parse the manifest header
$ claimdag claim $a --assignee $(printf '%032x' 7)
gen=2
```

`ready` lists what may be taken, and `claim` takes it. The
[tutorial](https://leidarljos.github.io/claimdag/getting-started.html) goes on
through claim, release and complete.

## What holds

- One process writes the graph. The snapshot is one Cap'n Proto file, `work.bin`, and readers map it. The library runs in the caller's process; `claimdag-mcp` serves a graph to a client.
- `claim` compares the node's generation when `--gen` names one. A terminal status is final.
- `link` records an edge. Hard, needs, pin and history block; advisory does not. A blocking cycle exits 3.
- `ready` lists what nothing blocks and nobody holds, the longest chain of unfinished work first, and each row carries the length of that chain (`below=`, in JSON `waiting_below`). Take the first one. With many workers, `ready --balanced` and `claim-next` spread them over the top nodes. [Take the next node](https://leidarljos.github.io/claimdag/howto-take.html) has the rule and its sources.
- `archive` flags a terminal node and leaves its status. `list` shows live work; `--terminal`, `--archived` and `--all` widen it.
- Ids are 128 bits. Kind, status and role are closed enums, and the summary is the only free text.

`claimdag-tui` draws the parent forest and works on the graph through the same
calls. The [pane guide](https://leidarljos.github.io/claimdag/howto-pane.html)
has its keys. The file format is
[schema/claimdag.capnp](schema/claimdag.capnp).

## License

MIT OR Apache-2.0.
