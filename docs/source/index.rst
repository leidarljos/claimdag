.. raw:: html

   <div class="vi-hero">
     <div class="vi-hero-brand">
       <img class="vi-hero-mark" src="_static/mark.svg" width="64" height="64" alt="" />
       <div>
         <p class="vi-hero-name">claimdag</p>
         <p class="vi-hero-tag">What is this session handing out?</p>
       </div>
     </div>
     <p class="vi-hero-tagline">claimdag keeps the tasks of one session in a graph and gives each to one worker, once nothing blocks it.</p>
     <div class="vi-hero-actions">
       <a class="vi-btn vi-btn-gold" href="getting-started.html">Tutorial</a>
       <a class="vi-btn vi-btn-ghost" href="install.html">Install</a>
     </div>
   </div>

Install
=======

.. code:: console

   $ cargo install --locked claimdag-cli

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

A node is one task. ``upsert`` adds it and prints its id, 32 digits that these
pages shorten to eight and three dots. The second node waits for the first, so
``list`` shows the first one ready. The claim takes that one for worker 7. The
:doc:`tutorial <getting-started>` goes on from there: a second worker
that is refused, the lease, and the node that opens when this one is done.

What it does
============

A node is ready once every node it depends on is done. ``claim`` checks that the
node is still free and takes it in one step (compare-and-swap), so of two
workers that ask at the same time one is refused. The holder finishes the node
or releases it.

A worker that stops without a word would keep its node. Each claim is therefore
a lease: ``renew`` says that the worker is still there, and ``reclaim`` takes back
every claim that has been quiet for longer than the lease. The number after
``gen=`` is the node's generation. It moves when a claim is taken or taken back,
so ``complete --gen`` from the old holder is refused.

The graph is one file, ``work.bin``, in the directory that ``CLAIMDAG_DIR`` names.
One process at a time writes it. It says which task is held and by whom, and the
ticket stays in the tracker.

``cargo binstall claimdag-cli`` downloads the same program already built. The
:doc:`installation <install>` page also has the server and the pane.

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
