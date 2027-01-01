The :doc:`concepts <concepts>` page names the pieces. This page is why
they are shaped this way. The :doc:`lease how-to <howto-lease>` is the
sequence with its output.

A claim is a lease
==================

|image1|

A holder that exits without ``release`` leaves the node claimed. One
assignee has at most one live node, so that identity takes nothing else
while the claim is active. ``release`` hands the claim back and moves the
generation. ``renew`` writes a new timestamp and leaves the generation where
it is. ``reclaim`` returns every claimed or running node whose timestamp is
at least the lease seconds old, and moves the generation. Chubby's leases
and ZooKeeper's ephemeral nodes answer a dead holder with an expiry. This
graph has one mutator and no channel back from the worker, so the
timestamp is the evidence that the holder is still there. The default
lease is 900 seconds.

A generation is a fence
=======================

The generation moves on claim, reclaim, release, reopen, archive, and
unarchive. A holder that was reclaimed still carries the old number. A
reclaim clears the assignee, and a cleared assignee is what lets a later
caller finish an unheld node. Passing the generation back refuses that
caller when the stored number has moved. ``renew`` leaves the generation
alone, because a renewal keeps the same holder and moving the number would
invalidate the token that holder is about to complete with.

``claim`` moves the generation and prints the new value. ``complete --gen``
refuses with ``complete: gen mismatch`` when the node is no longer at that
value. Omitting ``--gen`` skips the check, so a reclaimed node can still be
finished. ``complete`` itself leaves the generation where it is.
Kleppmann's fencing token is that optional check
(`Kleppmann <https://martin.kleppmann.com/2016/02/08/how-to-do-distributed-locking.html>`__).
The graph, under its advisory lock, mints the number.

Readiness is derived
====================

A caller may ask ``upsert`` for ``ready``. The dependencies still decide. A
``todo`` or ``blocked`` node whose every dependency is ``done`` becomes
``ready``. ``failed`` and ``cancelled`` do not count: the child stays ``todo``.
A ``ready`` node that gains a dependency other than ``done`` returns to
``todo``. The parent chain is checked for a cycle the same way a dependency
edge is, so a walk up the parents ends.

Which ready node
================

When several nodes are ready, the one with the longest chain of unfinished
work below it frees the most when it finishes. That is the critical-path
rule for a partial order on identical machines (Hu,
doi:10.1287/opre.9.6.841; Graham, doi:10.1137/0117039). HEFT extends the
same ranking to workers of different speeds (doi:10.1109/71.993206). One
pass over the graph computes the depth. At four thousand nodes that pass
is under a millisecond. ``ready`` prints the depth as ``below``, and the
:doc:`take-the-next-node <howto-take>` guide is the command.

One mutator across processes
============================

Every command line and every server call that changes the graph takes an
advisory lock on the graph directory, held from load to save. Two workers
claiming at once take the lock one after the other, so each save includes
the other's claim. Readers take no lock and read the last snapshot whole,
because the file is replaced by rename. The wait is one second.
``measurements/lock-wait.md`` is why.

The session and the tracker
===========================

claimdag tracks the work one host process is handing out: who is on what,
what is unblocked, what finished. The snapshot lives in the runtime
directory, is capped at 4096 nodes, and prunes finished work to stay under
the cap. The bytes belong to the session that wrote them.

A plain-text issue tracker has a parent edge, a hard dependency, a holder,
a derived workable set, and a sticky terminal state. A record is edited by
people, carries prose, and stays in version control. A scheduler is
compare-and-swap over a mapped file. The tempo picks the store. An answer
that has to survive the session belongs in the tracker.

What a node can name
====================

Summary is the open text field. A node representing a tracked issue
opens its summary with that issue's id:

.. code:: console

   $ claimdag upsert --summary "vissue-4asb land the adapter"
   $ claimdag list --json | grep vissue-4asb

The tracker stores the citation. The node carries the tracker id in its
summary. The accession stays in the tracker, the memory pack, and the deed
store, which keep their bytes after this graph has pruned the finished
node. The :doc:`seat <seat>` page names those stores.

The seat
========

The tracker knows what the work is and who agrees. The deed store knows
what the work produced. The pack knows what was learned. claimdag knows
which session node is held and by whom. The seat maps tracker ids onto
nodes, and the mapping lives in the seat. Completing a node leaves the
tracker ticket unchanged.

.. |image1| image:: _static/lease.svg
   :width: 100.0%
