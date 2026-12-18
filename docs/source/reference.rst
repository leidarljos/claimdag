Verbs, statuses, and the snapshot file. The :doc:`API reference <api>`
is the library. The :doc:`concepts <concepts>` page is the model these
verbs change. Worked sequences are the :doc:`how-to guides <howto>`.

Command line
============

``claimdag [--dir DIR] VERB``

The verbs and flags below are what ``claimdag --help`` and each verb's
``--help`` print.

::

   $ claimdag --help
   CAS claim and complete on a DAG

   Usage: claimdag [OPTIONS] <COMMAND>

   Commands:
     list        List nodes, newest first. Default is live work only
     get         Print one node by 32-hex id
     upsert      Create or update a node. Omit --id to mint [alias: add]
     claim       Compare-and-swap claim. Omit --gen to ignore generation
     ready       View ready nodes that can be taken now: unblocked and unfinished
     claim-next  Atomically claim the best available ready node with load-balanced selection
     complete    Mark a node terminal (done, failed, or cancelled). Pass the --gen returned by claim to be refused if the lease was reclaimed while the work was in flight. Omitting it finishes the node whatever happened to the claim, which is the only way to speak for a node nobody holds. --actor names who is finishing it. With none, the call still finishes the node. It records a warning on stderr and in warn.log. The warning is allow, warn, and no-actor, separated by tabs. An actor who is not the holder is recorded the same way, with not-assignee. The call still finishes the node. --force finishes it for nobody and appends a line to forced.log instead of that warning
     renew       Say the holder is still working, moving the lease without changing hands
     heartbeat   Strict Kleppmann-fenced lease heartbeat (requires matching --actor and --gen)
     schedule    CPM schedule analysis: ES/EF/LS/LF, total/free float, waves, Brent W/D, critical path, redundant edges, and optional K-worker wave sharding
     leases      Live lease diagnostics for all claimed/running nodes with TTL remaining and stale status
     release     Hand one claim back on purpose: ready again, assignee cleared, generation moved. The way off a claim before the work is terminal. A holder that stops without this stays busy until the lease runs out and cannot claim anything else meanwhile. --actor names the holder. With none, the call still hands the claim back. It records a warning on stderr and in warn.log. The warning is allow, warn, and no-actor, separated by tabs. An actor who is not the holder is recorded the same way, with not-assignee. The call still hands the claim back. --force hands the claim back whoever holds it and appends a line to forced.log instead of that warning
     reopen      Bring a finished node back to ready, generation moved, so the same work can be taken again
     reclaim     Hand back every claim quiet for longer than the lease, in seconds
     link        Record an edge (parent before child). hard, needs, pin and history block; advisory is recorded and does not
     unlink      Drop an edge. Missing edge is ok
     archive     Soft-hide a terminal node. Not a delete
     unarchive   Clear the archive flag. Status stays terminal
     where       Print every location the graph can be in, in the order they are tried: the directory, whether it is in use, holds work or has no graph, and the rule that names it
     help        Print this message or the help of the given subcommand(s)

   Options:
         --dir <DIR>  Directory with work.bin (else CLAIMDAG_DIR, else $XDG_RUNTIME_DIR/claimdag, $XDG_STATE_HOME/claimdag, ~/.local/state/claimdag, /tmp/claimdag-UID, then /tmp/claimdag)
     -h, --help       Print help
     -V, --version    Print version

   Exit status is 0 when the verb ran, 1 when it was refused, 2 when the arguments could not be read, and 3 when a link would close a cycle. A refusal names the node, who holds it and the unix second that holder was last written when those apply, and the command that resolves it.

   $ claimdag list --help
   List nodes, newest first. Default is live work only

   Usage: claimdag list [OPTIONS]

   Options:
         --terminal         Include non-archived terminal nodes
         --archived         Include archived nodes
         --all              Every node, including archived terminals
         --status <STATUS>  Keep nodes with this status. Repeat to match any. A filter only narrows the view. Done nodes appear only in a view that shows them (--terminal, --all, or --archived for archived ones)
         --assignee <ID>    Keep nodes assigned to this 32-hex actor. Repeat to match any
         --kind <KIND>      Keep nodes of this kind. Repeat to match any of them
     -n, --limit <N>        Keep the first N nodes after the other filters, 1 or more
         --json             Machine JSON (TUI and hosts). Default is text lines
         --capnp            Binary Cap'n Proto Snap wire output on stdout
     -h, --help             Print help

   $ claimdag get --help
   Print one node by 32-hex id

   Usage: claimdag get [OPTIONS] <ID>

   Arguments:
     <ID>  32-hex node id

   Options:
         --capnp  Binary Cap'n Proto Node wire output on stdout
     -h, --help   Print help

   $ claimdag upsert --help
   Create or update a node. Omit --id to mint

   Usage: claimdag upsert [OPTIONS]

   Options:
         --id <ID>            32-hex node id. Omit to mint a new node
         --kind <KIND>        Node kind ('unset', 'goal', 'step', 'task', 'molecule'). Omit to keep an existing node's kind; a new node defaults to task
         --status <STATUS>    Node status ('todo', 'ready', 'blocked'). Omit to keep the status an existing node already has; a new node starts at todo
         --role <ROLE>        Worker role ('unset', 'explore', 'architect', 'implementor', 'verifier', 'orchestrator', 'general') [default: unset]
         --parent <PARENT>    Parent work id (32 hex). Zero means unset [default: 00000000000000000000000000000000]
         --summary <SUMMARY>  Short text summary for the node [default: ""]
         --actor <ACTOR>      Caller actor id (32 hex) [default: 00000000000000000000000000000000]
         --weight <WEIGHT>    Estimated work weight / duration for CPM and wave scheduling (default 1)
         --resource <SCOPE>   Resource scope touched by this node (repeatable, e.g. crates/foo, target:gpu)
     -h, --help               Print help

   $ claimdag claim --help
   Compare-and-swap claim. Omit --gen to ignore generation

   Usage: claimdag claim [OPTIONS] --assignee <ASSIGNEE> <ID>

   Arguments:
     <ID>  32-hex node id

   Options:
         --assignee <ASSIGNEE>  Claiming worker id (32 hex)
         --gen <GEN>            Expected generation from the node. Omit to ignore generation
     -h, --help                 Print help

   $ claimdag ready --help
   View ready nodes that can be taken now: unblocked and unfinished

   Usage: claimdag ready [OPTIONS]

   Options:
         --role <ROLE>          Filter or prioritize by role ('unset', 'explore', 'architect', 'implementor', 'verifier', 'orchestrator', 'general') [default: unset]
         --assignee <ASSIGNEE>  Requesting worker id (32 hex) for dispersed load balancing [default: 00000000000000000000000000000000]
         --slack <SLACK>        Critical depth slack for candidate dispersion [default: 1]
         --balanced             Order by balanced suitability and worker dispersion rather than static depth
         --aging <AGING>        Anti-starvation HRRN aging horizon in seconds (overrides static depth ordering)
         --json                 Machine JSON (default is text lines)
         --capnp                Binary Cap'n Proto Snap wire output on stdout
     -h, --help                 Print help

   $ claimdag claim-next --help
   Atomically claim the best available ready node with load-balanced selection

   Usage: claimdag claim-next [OPTIONS] --assignee <ASSIGNEE>

   Options:
         --assignee <ASSIGNEE>  Who is taking it, 32 hex characters
         --role <ROLE>          Desired role affinity ('unset', 'explore', 'architect', 'implementor', 'verifier', 'orchestrator', 'general') [default: unset]
         --slack <SLACK>        Allowed critical depth slack for candidate dispersion (default 1) [default: 1]
     -h, --help                 Print help

   $ claimdag complete --help
   Mark a node terminal (done, failed, or cancelled). Pass the --gen returned by claim to be refused if the lease was reclaimed while the work was in flight. Omitting it finishes the node whatever happened to the claim, which is the only way to speak for a node nobody holds. --actor names who is finishing it. With none, the call still finishes the node. It records a warning on stderr and in warn.log. The warning is allow, warn, and no-actor, separated by tabs. An actor who is not the holder is recorded the same way, with not-assignee. The call still finishes the node. --force finishes it for nobody and appends a line to forced.log instead of that warning

   Usage: claimdag complete [OPTIONS] <ID>

   Arguments:
     <ID>  32-hex node id

   Options:
         --status <STATUS>    Terminal status ('done', 'failed', 'cancelled') [default: done]
         --summary <SUMMARY>  Updated summary text. Omit or pass empty to keep the existing summary [default: ""]
         --actor <ACTOR>      Caller actor id (32 hex)
         --force              Finish it with no actor, whoever holds it. Logged to forced.log
         --gen <GEN>          Expected generation from claim. Omit to skip the check
     -h, --help               Print help

   $ claimdag renew --help
   Say the holder is still working, moving the lease without changing hands

   Usage: claimdag renew [OPTIONS] <ID>

   Arguments:
     <ID>  32-hex node id

   Options:
         --actor <ACTOR>  Caller actor id (32 hex) [default: 00000000000000000000000000000000]
     -h, --help           Print help

   $ claimdag heartbeat --help
   Strict Kleppmann-fenced lease heartbeat (requires matching --actor and --gen)

   Usage: claimdag heartbeat --actor <ACTOR> --gen <GEN> <ID>

   Arguments:
     <ID>  32-hex node id

   Options:
         --actor <ACTOR>  Current holder actor id (32 hex)
         --gen <GEN>      Fencing generation returned by claim
     -h, --help           Print help

   $ claimdag schedule --help
   CPM schedule analysis: ES/EF/LS/LF, total/free float, waves, Brent W/D, critical path, redundant edges, and optional K-worker wave sharding

   Usage: claimdag schedule [OPTIONS]

   Options:
         --workers <WORKERS>  Plan K-worker conflict-clustered waves with LPT sharding
         --no-fence-active    Disable live-claim resource fencing when planning worker waves
         --json               Machine JSON output
     -h, --help               Print help

   $ claimdag leases --help
   Live lease diagnostics for all claimed/running nodes with TTL remaining and stale status

   Usage: claimdag leases [OPTIONS]

   Options:
         --lease <LEASE>  Lease window in seconds [default: 900]
         --json           Machine JSON output
     -h, --help           Print help

   $ claimdag release --help
   Hand one claim back on purpose: ready again, assignee cleared, generation moved. The way off a claim before the work is terminal. A holder that stops without this stays busy until the lease runs out and cannot claim anything else meanwhile. --actor names the holder. With none, the call still hands the claim back. It records a warning on stderr and in warn.log. The warning is allow, warn, and no-actor, separated by tabs. An actor who is not the holder is recorded the same way, with not-assignee. The call still hands the claim back. --force hands the claim back whoever holds it and appends a line to forced.log instead of that warning

   Usage: claimdag release [OPTIONS] <ID>

   Arguments:
     <ID>  32-hex node id

   Options:
         --actor <ACTOR>  Caller actor id (32 hex)
         --force          Hand it back with no actor, whoever holds it. Logged to forced.log
     -h, --help           Print help

   $ claimdag reopen --help
   Bring a finished node back to ready, generation moved, so the same work can be taken again

   Usage: claimdag reopen [OPTIONS] <ID>

   Arguments:
     <ID>  32-hex node id

   Options:
         --actor <ACTOR>  Caller actor id (32 hex) [default: 00000000000000000000000000000000]
     -h, --help           Print help

   $ claimdag reclaim --help
   Hand back every claim quiet for longer than the lease, in seconds.

   A claim with no expiry is a claim a crashed worker keeps, and the holder's identity stays busy with it. This is what returns both.

   Usage: claimdag reclaim [OPTIONS]

   Options:
         --lease <LEASE>
             Quiet threshold in seconds before a claim is returned

             [default: 900]

     -h, --help
             Print help (see a summary with '-h')

   $ claimdag link --help
   Record an edge (parent before child). hard, needs, pin and history block; advisory is recorded and does not

   Usage: claimdag link [OPTIONS] <PARENT> <CHILD>

   Arguments:
     <PARENT>  32-hex id of the dependency. A blocking kind waits until it is done
     <CHILD>   32-hex id of the dependent node

   Options:
         --kind <KIND>    hard, needs, pin, history, or advisory [default: hard]
         --actor <ACTOR>  Caller actor id (32 hex) [default: 00000000000000000000000000000000]
     -h, --help           Print help

   $ claimdag unlink --help
   Drop an edge. Missing edge is ok

   Usage: claimdag unlink [OPTIONS] <PARENT> <CHILD>

   Arguments:
     <PARENT>  32-hex id of the dependency
     <CHILD>   32-hex id of the dependent node

   Options:
         --actor <ACTOR>  Caller actor id (32 hex) [default: 00000000000000000000000000000000]
     -h, --help           Print help

   $ claimdag archive --help
   Soft-hide a terminal node. Not a delete

   Usage: claimdag archive [OPTIONS] <ID>

   Arguments:
     <ID>  32-hex node id

   Options:
         --actor <ACTOR>  Caller actor id (32 hex) [default: 00000000000000000000000000000000]
     -h, --help           Print help

   $ claimdag unarchive --help
   Clear the archive flag. Status stays terminal

   Usage: claimdag unarchive [OPTIONS] <ID>

   Arguments:
     <ID>  32-hex node id

   Options:
         --actor <ACTOR>  Caller actor id (32 hex) [default: 00000000000000000000000000000000]
     -h, --help           Print help

   $ claimdag where --help
   Print every location the graph can be in, in the order they are tried: the directory, whether it is in use, holds work or has no graph, and the rule that names it

   Usage: claimdag where [OPTIONS]

   Options:
         --move  Move the graph in use into the first default location, when the defaults picked a later one because only it held a graph
     -h, --help  Print help

Ids are 32 lowercase hex characters (xxHash3-128). The zero id means unset.

A ``release`` or ``complete`` with no actor still runs.
So does a ``release``, ``complete`` or ``renew`` for a different actor.
The line on stderr and in ``warn.log`` is ``allow``, then ``warn``, then the rule.
The rule is ``no-actor`` or ``not-assignee``.
The fields are separated by tabs.
The server puts that line in the tool result.
It is a text block after the row.
``--force`` appends to ``forced.log`` instead.
A default directory another user owns is opened the same way.
The rule for that is ``not-owner``.

``claim`` prints the new generation. Omit ``--gen`` on ``claim`` or ``complete``
to ignore generation; ``--gen 0`` is refused as a mismatch because initial
generation is 1. ``renew`` moves the lease and keeps that
generation. ``get`` prints the node and its dependencies. ``complete --status
done`` is refused while a dependency is unfinished. ``reopen`` brings a
terminal node back to ready and moves the generation; no record of the
earlier completion is kept on disk.

Statuses
========

``todo``, ``ready``, ``claimed``, ``running``, ``blocked``, ``done``, ``failed``,
``cancelled``. ``ready`` is derived: a ``todo`` or ``blocked`` node whose every
dependency is ``done``. ``failed`` and ``cancelled`` leave a dependent at
``todo``. A claim requires ``ready``. One live claim per
assignee. ``running`` is written by ``WorkGraph::set_running``. The command
line has no verb for it. ``done``, ``failed``, and ``cancelled`` are terminal.
The :doc:`concepts <concepts>` page is the full table.

Kinds and roles
===============

Kinds: ``unset``, ``goal``, ``step``, ``task``, ``molecule``. The default is ``task``.
Roles: ``unset``, ``explore``, ``architect``, ``implementor``, ``verifier``,
``orchestrator``, ``general``. The default is ``unset``. Summary is the one open
text field.

The snapshot
============

``work.bin`` in the graph directory: an unpacked Cap'n Proto message, mapped
read-only by readers and rewritten whole by the one mutating process. A
directory with no file is an empty graph to a writer and "no graph here" to
a reader.

Environment
===========

==================== ======================================================================================================================================================================
Variable             Meaning
==================== ======================================================================================================================================================================
``CLAIMDAG_DIR``     the graph directory; else ``$XDG_RUNTIME_DIR/claimdag``, then ``$XDG_STATE_HOME/claimdag``, ``~/.local/state/claimdag``, ``/tmp/claimdag-UID``, then ``/tmp/claimdag``
``CLAIMDAG_ACTOR``   32-hex id the pane claims as. With it unset, the pane derives an id from the user and the host
``CLAIMDAG_HANDLES`` path to a JSON map of actor ids to names. Else ``handles.json`` in the graph directory
==================== ======================================================================================================================================================================

Crates
======

================ ===================================================
Crate            Carries
================ ===================================================
``claimdag``     the graph, ids, leases, critical path, the snapshot
``claimdag-cli`` ``claimdag``
``claimdag-tui`` the pane, on icedtea
``claimdag-mcp`` the Model Context Protocol (MCP) surface
================ ===================================================
