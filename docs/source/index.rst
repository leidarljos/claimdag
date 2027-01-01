.. raw:: html

   <div class="vi-hero">
     <div class="vi-hero-brand">
       <img class="vi-hero-mark" src="_static/mark.svg" width="64" height="64" alt="" />
       <div>
         <p class="vi-hero-name">claimdag</p>
         <p class="vi-hero-tag">What is this session handing out?</p>
       </div>
     </div>
     <div class="vi-hero-actions">
       <a class="vi-btn vi-btn-gold" href="getting-started.html">Tutorial</a>
       <a class="vi-btn vi-btn-ghost" href="install.html">Install</a>
     </div>
   </div>

claimdag hands work to callers from a directed acyclic graph of nodes. A
claim is compare-and-swap on the node's generation, so a second caller
finds the node held. The holder finishes the node, or the lease returns
it, and a node whose dependencies are all done becomes ready. One
process mutates the graph. The snapshot is unpacked Cap'n Proto in
``work.bin``, and readers map that file.

First minute
============

.. code:: console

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

The second node waits on the first, so ``list`` shows the first one ready.
The claim takes it and moves its generation. The
:doc:`tutorial <getting-started>` goes on from there: a second worker
that is refused, the lease, and the node that opens when this one is done.

Why
===

A holder that exits without ``release`` leaves the node claimed. One
assignee has at most one live node, so that identity takes nothing else
while the claim is active. The lease is the bound on that quiet time:
``renew`` records that the holder is still there, and ``reclaim`` returns
every claim that has been quiet longer than the lease, moving the
generation. A later ``complete --gen`` from the old holder is refused. The
graph answers which session node is held, and by whom. The tracker keeps
the ticket.

.. raw:: html

   <div class="vi-cards">
     <a class="vi-card" href="install.html">
       <span class="vi-card-title">Installation</span>
       <span class="vi-card-text">Prebuilt archives for Linux and macOS, and a build from source.</span>
     </a>
     <a class="vi-card" href="getting-started.html">
       <span class="vi-card-title">Tutorial</span>
       <span class="vi-card-text">Two nodes, one claim, a lease, and the child becoming ready.</span>
     </a>
     <a class="vi-card" href="howto.html">
       <span class="vi-card-title">How-to guides</span>
       <span class="vi-card-text">Directory, claim-next, leases, archive, the pane, and the server.</span>
     </a>
     <a class="vi-card" href="topics.html">
       <span class="vi-card-title">Topics</span>
       <span class="vi-card-text">The model, why a generation fences a stale holder, and the on-disk snapshot.</span>
     </a>
     <a class="vi-card" href="reference.html">
       <span class="vi-card-title">Reference</span>
       <span class="vi-card-text">Command line, statuses, and the generated library API.</span>
     </a>
     <a class="vi-card" href="changelog.html">
       <span class="vi-card-title">Changelog</span>
       <span class="vi-card-text">What each published version changed.</span>
     </a>
   </div>

.. toctree::
   :maxdepth: 1
   :caption: Install
   :hidden:

   install

.. toctree::
   :maxdepth: 1
   :caption: Tutorials
   :hidden:

   tutorials
   getting-started

.. toctree::
   :maxdepth: 1
   :caption: How-to guides
   :hidden:

   howto
   howto-dir
   howto-take
   howto-lease
   howto-archive
   howto-pane
   howto-mcp

.. toctree::
   :maxdepth: 1
   :caption: Topics
   :hidden:

   topics
   concepts
   explanation
   architecture
   seat

.. toctree::
   :maxdepth: 1
   :caption: Reference
   :hidden:

   reference
   api
   changelog
