One process writes the graph. The file on disk is unpacked Cap'n Proto, and
every reader maps it into memory. The
:doc:`concepts <concepts>` page is the model this layout stores. The
:doc:`explanation <explanation>` is why the snapshot belongs to one
session.

Law
===

- Only the host process writes the graph.
- The schema is part of this crate. Nothing here is a remote call.
- Ids are 128-bit ``WorkId``. Kind, status, and role are closed enums.
- Summary is the only open text field.
- Terminal status is sticky. ``archive`` is a flag on a terminal node. The status field stays the terminal status it already had.

Session snapshot
================

claimdag holds the work one host process is handing out now. The snapshot
lives in the runtime directory, is capped at 4096 nodes, and prunes
finished work to stay under the cap. The bytes belong to the session that
wrote them. ``measurements/node-cap.org`` is the timing that picked 4096: a
writing call on that size stays inside a 10 ms budget on the measured
8-core Xeon.

A plain-text issue tracker has a parent, a hard dependency, a holder, a
derived workable set, and a sticky terminal state. A record is edited by
people and kept in version control. A scheduler is compare-and-swap over
a mapped file. The tempo picks the store. An answer that has to survive
the session belongs in the tracker.

Summary is the field a node uses to name what it schedules. A node opens
its summary with the tracker id. The
:doc:`explanation <explanation>` shows the command. The schema stays
as it is.

Split
=====

========================= ===========================================================================================================================
Piece                     Role
========================= ===========================================================================================================================
``schema/claimdag.capnp`` Snap, node, and id
``crates/claimdag``       DAG, compare-and-swap, mmap load. Public items are the :doc:`API reference <api>`
``crates/claimdag-cli``   ``claimdag`` over a directory. Verbs are the :doc:`reference <reference>`
``claimdag-tui``          A forest over the parents, drawn with ``ratatui``. Mutations go through the same ``WorkGraph`` calls the command line makes
========================= ===========================================================================================================================

Disk
====

- Write: atomic replace of ``$dir/work.bin`` (unpacked Cap'n Proto).
- Read: mmap ``work.bin``.
- Default ``list`` and the pane show live nodes: a terminal node and an archived node stay out until the flag asks for them.

The directory layout is the :doc:`directory how-to <howto-dir>`.

Neighbouring stores
===================

Memory and the ledger live in their own crates. This crate is the session
graph. The :doc:`seat <seat>` page names them.
