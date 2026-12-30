# tex-incr Guidance

Read the repository-level `AGENTS.md` before editing here. This crate owns the
long-lived editor-session strategy over executor-named checkpoints.

## Boundaries

- Treat `EngineCheckpoint` and `CheckpointRetention` as opaque aggregate roots.
- Restart only through the checkpoint's tex-command-owned summary and explicit
  executor/runtime roots; do not recreate lexer or expander state.
- Never traverse `tex-state` substores or manufacture checkpoint boundaries.
- Correctness is byte-identical accepted artifacts/DVI versus a cold run; reuse
  is optional when schedule, anchor, or state-hash validation fails.
- Accepted history must name one revision directly and must not retain revision-map chains.

## File Map

- `Cargo.toml`: incremental driver dependencies and workspace lint policy.
- `src/candidate_lease.rs` and `src/candidate_lease/tests.rs`: move-only,
  zero-allocation current-candidate lease over the session-owned exclusive
  slot and its repeated claim/release high-water control.
- `src/history.rs`: handle-free named-boundary observations, convergence
  comparison, and prune-first durable-root selection policy.
- `src/engine_slot.rs`: two-slot `ReachabilityStore` over
  `SessionInternerEpoch` and direct `EngineSlot` owning `(Universe,
  OutputLedger, MainControl, entries, prior_suffix, job_start_anchor)` with
  forking, suffix rehoming, and whole-slot retirement on `Drop`.
- `src/lib.rs`: reachability-store constructor (`new_reachability_store`) and
  owned session/revision APIs, revision/edit model, atomic admitted-input batch
  registration, host-supplied resolver execution, rendered-source queries,
  candidate acceptance, and detached accepted output views. Publication-time
  history-budget release propagates synchronously to checkpoint owners, and
  the frozen JobStart image is charged independently. Drop-based unwinding of
  the active candidate `EngineSlot` rejects the candidate wholesale without
  affecting the accepted prior slot.
- `src/tests.rs`: synthetic edit, convergence, retention, and cold-parity tests.
  It includes a caught-panic production regression at the exact detached-owner
  interval and proves prior-boundary sibling reuse after aggregate rejection.
- `src/tests/long_session.rs`: routine accepted/rejected revision, resource
  retry, checkpoint, effect, artifact, and cold-DVI equivalence coverage plus
  the explicit 2,048-cycle semantic stress tier.

## Validation

Run `cargo test --tests -p tex-incr`. When changing edit mapping or convergence,
run the explicit 1,000-edit tier with
`cargo test --tests -p tex-incr tests::thousand_edit_scripted_fuzz_matches_cold_every_revision -- --ignored --exact`
as well. Long-session semantic changes also run
`cargo test -q -j 1 --tests -p tex-incr tests::long_session::long_session_thousands_match_clean_at_equal_work_milestones -- --ignored --exact --test-threads=1`.
