# T186: Cross-host tuning keys become constants

Status: ready-for-agent

Priority: P3 / Scope: `config.rs`, `xfer*.rs`, `xhost.rs`, docs / Depends on: T185

## Change

Turn `max_transfer_bytes`, `staging_cap_bytes`, `staging_dir`, `staging_ttl_hours`, `xfer_retry_attempts`, `rate_limit_per_min` and `max_hops` into constants (current defaults). Keep `scratch_max_sessions`, `scratch_max_mb`, `scratch_ttl_hours` configurable. Update `docs/CONFIG*` and CHANGELOG. Tests that shrink these values use test-only overrides, not config.
