# T179: One pairing enables both directions

Status: done

Priority: P2 / Scope: `xhost_pake.rs`, `xhost.rs`, `xhost_peers.rs`, protocol, TUI remotes, README / CONFIG / DESIGN / Depends on: T161, T162, T163

## Problem

After pairing, only the initiator (A) has a `[remotes]` entry and only the receiver (B) a `[cross_host.peers]` entry. B cannot reach A without a second pairing, and replying needs a manual `[remotes]` and `project_map` on B.

## Decisions

1. The key schedule adds a second token (`token-b`) for B to A. The existing token stays A to B.
2. B advertises `symmetric` in the challenge. A then sends its reachable listen address and whether it allows full control in `PairConfirm`; both are covered by the confirmation tag, and B's tag also covers the grant it reports.
3. On success each side stores both a `[remotes]` entry and a `[cross_host.peers]` entry. A grants B full control only if B granted it to A and A's own `pair_full_control` is on.
4. Old peers, or an initiator that is not listening, keep the one-way behaviour and the result message says so.
5. Messages from a full-control paired host resolve the target project by name among allowlisted and known projects, without `project_map`. Other hosts stay limited to `allow_projects`.
6. Forgetting a host removes both entries; revoking disables the outbound entry and unrevoking restores it. This is local to the host where it is done.
7. A paired host is its Noise static key. Table keys are local aliases; authenticated relays take their origin from the connection, and the announced name is only displayed. Aliases are sanitized and suffixed on collision, and can be renamed.
8. The receiver never assumes a project from a similar name; it asks. A missing project can be cloned from the sender's `origin` URL (userinfo stripped) into `[cross_host].clone_dir`, only after the receiving user agrees.
