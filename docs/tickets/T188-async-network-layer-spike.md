# T188: Async network layer spike

Status: needs-triage

Priority: P2 / Scope: cross-host transport only / Depends on: T186

## Goal

Before T182, prototype the cross-host network layer (TCP, Noise, multiplexing, heartbeat, reconnect, reverse channel) on a tokio `current_thread` runtime inside the daemon, with the synchronous core reached only through channels. The daemon core stays synchronous.

## Measure and decide

- RSS of an idle daemon and of one with two connected hosts, before and after; release binary size delta.
- Write one multiplexed stream with flow control (the T182 building block) on the prototype and compare it to the current reader-thread design.
- Guard rails: `clippy::await_holding_lock`, one writer task per connection, timeouts on every cross-boundary wait.

Outcome: a go/no-go note here, and if go, an implementation ticket replacing the blocking transport.
