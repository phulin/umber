# Tools Guidance

`tools/fixturegen/src/reference.rs` owns live reference execution. The
`fixturegen --reference-run INPUT --dvi-output OUTPUT` command stages an
explicit diagnostic run; `--reference-dvi` validates and publishes a corpus
fixture. By default the reference kernel locates `pdftex` or `tex` on `PATH`; set
`UMBER_REF_TEX=/absolute/path/to/pdftex` to select another reference binary.
Exact DVI normalization/comparison is owned by `test-support`, with
`parity-harness --compare-existing-dvi` as the operator command.

`tools/fixturegen` is the sole host-side fixture publication owner used by `scripts/regen-fixtures.sh` and primary-checkout provisioning. Its `reference` library module owns deterministic TeX and TFtoPL executable lookup, environment, staging, flags, output capture, and manifest-hash verification; `--reference-dvi` runs that module directly before atomic publication. The minimal `reference-kernel` crate exposes that same source to the opt-in parity runner without making the excluded fixturegen program or its dependency tree part of routine workspace builds. Its `CasePlan`, `ArtifactSpec`, and `AtomicCaseTransaction` cover ordinary text/native updates, layout and PDF migration, externally staged cohorts, end-to-end reference DVI publication, and corpus acquisition. It is intentionally not a root workspace member; build it via `cargo build --manifest-path tools/fixturegen/Cargo.toml`. It may invoke `umber`, `pdftex`, `pdftoppm`, and `tftopl`, but cargo tests must not run it.
Candidate closed-directory validation and non-authoritative staging are shared from `test-support::closed_case`; only fixturegen may turn a validated candidate into repository authority.
Single-case and whole-area PDF regeneration both stage typed cases and use the
same fixturegen cohort transaction; no PDF generator writes committed fixture
authority directly.

The `exec`, `typeset`, and `etex_exec` log generators run the reference in
INITEX mode (extended for `etex_exec`) and stage the seven printable catcode
assignments that `umber run` installs without loading a format. This matches
parameters and lexical conventions without inheriting Plain's assignments.
Their staged sources resolve repository-owned Computer Modern requests to the
owning worktree's absolute TFM paths, so regeneration never substitutes an
ambient TeX installation's font metrics.

The completed `fixturegen --migrate-layout` and `--migrate-pdf-layout`
compatibility commands retired under `umber2-vgjr.18.3`. Their source-tree
caller audit, final current-tree report identities, and explicit compatibility
decision are preserved in that Beads issue.
The closed fixture directories are now the only layout authority; do not add a
second one-time registry for an already completed migration.

`fixture_transaction.rs` owns the shared atomic publication transaction used
by ordinary single-case regeneration, PDF cohorts, corpus sync, reference-DVI
publication, and externally staged cohorts. It preserves the established
transaction-root schema and plan digest so an interrupted publication remains
recoverable across the refactor. Commit renames old authorities into named
backups, installs and byte-revalidates every case, rolls back all completed
renames on a pre-commit failure, and treats post-commit removal as resumable
garbage collection. Unknown or mismatched retained roots are refused.

`fixturegen --cohort-transaction --plan PLAN.json` and `--apply PLAN.json`
reuse that transaction engine for generators that already hold a complete
multi-case cohort. The versioned JSON plan names the Git checkout, each
repository-relative staged closed case, its unique repository-relative
destination, and every tracked authority to consume. Each staged directory is inventoried as closed local data; when it carries
`closed-case-v1` `case.inventory`, the declaration is checked exactly. Staged
output need not be tracked, while old authorities
are independently required to belong to the selected Git checkout. The command
canonically owns the schema, normalized destination, staged-case inventory, and
normalized authority paths for every case; case and authority ordering do not
change that ownership digest. Preflight rejects every ancestor or descendant overlap among staged cases,
destinations, authorities, and the transaction-root namespace before authority
inspection or mutation. A destination may name itself as its one consumed
authority for closed replacement. Commit
revalidates the exact inventory of the full cohort, including cases that were
already complete when the transaction began. Initial and retry-time
post-commit cleanup failures both report `committed=true` and the exact owned
retained transaction root, whether cleanup made zero or partial progress. The command
prints one `umber-fixture-cohort-result-v1` JSON object on success and exits
nonzero without a success object on validation, transaction, rollback, or
garbage-collection failure. The classic BibTeX regeneration path stages and
seals all nine complete closed candidate directories, then invokes this
interface once for the cohort.

Its `--classic-bibtex-differential` mode is called only by the `bibtex` branch
of `scripts/regen-fixtures.sh`. It generates a fixed, bounded seed corpus of
legal `.bst` programs, stages each case without host lookup, and compares
reference/Umber status, BBL, and BLG bytes. Failures are preserved under
`target/bst-differential/failures/` with their exact seed and inputs.

Fixturegen also wraps `tftopl` for its font metric check. The lookup uses `PATH`; set
`UMBER_REF_TFTOPL=/absolute/path/to/tftopl` to select a specific TeX
installation.

`fixturegen --sync-corpus` is the external document acquisition mode run by `python3 scripts/provision.py worktree .` in the primary checkout. It reads the line-oriented `tests/corpus-manifest.txt`, preserves entry and locator ordering, fetches exact support inputs and runnable documents into gitignored `third_party/corpus/`, verifies SHA-256, and treats a complete cached hash match as a no-op. A changed corpus is installed as one closed atomic tree. Once setup is complete, conformance tests consume only local inputs and require no network access. Do not normalize line endings or commit fetched corpus files; licensing determinations live in the manifest notes.

`tools/texlive-wasm-publish` is a standalone release tool for browser TeX Live assets. It verifies every configured TEXMF root against a pinned tree digest, flattens lookup precedence deterministically, and writes an immutable manifest plus content-addressed objects. Build and test it explicitly with `cargo test --manifest-path tools/texlive-wasm-publish/Cargo.toml`; it must not join the root workspace or make ordinary tests scan a TeX Live installation.
Its manifest model and canonical serialization come from the workspace
`umber-distribution` crate; schema changes must keep the shared Rust/JavaScript
fixtures green.
Production snapshots use `python3 scripts/provision.py snapshot`, which scans the
full runtime-requestable TeX Live tree, derives bounded package hints from the
pinned `texlive.tlpdb`, and enforces inventory floors. The smaller
`build-wasm-latex-bundle.sh` remains a focused LaTeX seed/fixture builder and
must not be used for production publication.
The publisher's explicit `html` profile instead builds a new schema-4
distribution from selected format closures, runtime TeX/TFM objects, and an
exact curated WOFF2/mapping/license catalog. It does not mutate or filter the
schema-3 production snapshot in place.

`tools/parity-harness` is the shared Rust library and opt-in CLI for end-to-end DVI conformance. Oracle-presence-conditional Story, Gentle, TRIP, and e-TRIP tests use its default library for final artifact comparison against gitignored, locally generated `tests/corpus/e2e` DVI files, without compiling live reference execution. Its fixture path stages manifest inputs and calls an in-process Umber runner supplied by the Cargo test; it never launches the Umber binary. The `reference-tools` feature composes fixturegen-owned reference execution with Umber execution; it owns no second reference runner or publication path. Canonical publication belongs to `fixturegen --reference-dvi`. Comparison uses `test-support` to normalize only DVI preamble comments, requires byte-identical final DVI, and writes automatic bundles under `target/conformance-triage/` or the CLI-selected triage directory.

`tools/profile-analyzer` is the read-only Samply/Firefox processed-profile CLI.
It reconstructs columnar sample stacks, consumes Samply presymbolication
sidecars including inline frames, and reports self/inclusive, subtree, and
runtime-caller attribution for persistent engine profiles.

`python3 scripts/provision.py worktree .` acquires the external hyphenation and
Computer Modern font inputs from the pinned TeX Live 2026 runtime and fetches
and verifies the pinned official Knuth TeX82 TRIP and e-TeX V2 e-TRIP
materials. Cargo integration tests execute the
two-phase format workflow directly in Rust and reuse the pinned `trip.tfm` for
e-TRIP. Fixture regeneration independently runs the two-phase reference
workload with pdfTeX.
