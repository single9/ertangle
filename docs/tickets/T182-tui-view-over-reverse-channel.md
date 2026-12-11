# T182: View a listener-less host from the TUI over the reverse channel

Status: needs-triage

Priority: P2 / Scope: daemon client proxy, protocol, TUI remotes / Depends on: T181, T188 (deferred until the T183 consolidation and the async spike are done)

## Problem

After T181, B can send requests to A over A's outbound connection, but B's TUI still needs a full client connection (state stream, transcripts, input) to view A's sessions, and A has no listener to dial.

## Direction

Multiplex full client streams over the T181 connection: B's TUI connects to B's own daemon, which opens a stream to A over the reverse route and proxies the client protocol. A applies the same authorization as for a directly connected full-control client; relay-only peers get no stream. Design the stream framing (open / data / close, flow control) in `docs/DESIGN.md` before implementing.
