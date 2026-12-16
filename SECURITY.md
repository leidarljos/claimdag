# Security Policy

claimdag keeps a local claim graph and mutates it in one host process.
The snapshot is unpacked Cap'n Proto (`work.bin`). The command line, the
MCP stdio server, and the pane all call that same graph. There is no
network RPC surface in the library.

## Supported versions

| Version | Supported |
| --- | --- |
| 0.10.x | Yes |
| main | Yes |
| older | No |

## Trust boundaries

- Local claim graph files (`work.bin` and the directory that holds it) are trusted by the process that opens them. Bytes from an untrusted writer can change nodes, edges, generations, and lease state.
- Multi-agent claim leases and generations are the concurrency boundary. `claim` is compare-and-swap on `gen`. Omitting `--gen`, or acting as someone other than the holder, can still finish or release a node; the graph records a warning instead of refusing.
- The MCP stdio server reads tool calls from the parent process on standard input. That parent is inside the trust boundary. The server does not authenticate a remote caller.
- Cap'n Proto wire framing in the on-disk snapshot and in CLI output is a parser boundary. Unexpected framing is handled as input to that parser, not as a network service.

## Reporting a vulnerability

Report privately to [rgoswami@ieee.org](mailto:rgoswami@ieee.org).
Include the affected version or git SHA, a reproducer, and the impact.
Do not open a public GitHub issue.
