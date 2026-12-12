# Daily Compose failure correction

Request: fix the diagnosed daily main Compose failures in open PR #290.

## Use cases and acceptance

- Compatibility admin operators can change sessions while asynchronous MCP and
  session refreshes finish. Older responses must not replace the new selection,
  bridge health, error, or busy state; background health refreshes cannot race an
  in-flight delegation mutation.
- Direct Docker runtime release waits for automatic removal, then explicitly
  removes the same owned container if it remains. Inspection/removal errors and
  persistent containers still fail cleanup; no broad resource deletion.
- Compose image builds retry only recognized transient apt/npm download failures,
  with three total attempts and bounded delays. Application tests, runtime
  startup, authorization errors, and unknown build failures are not retried.

## Evidence and validation

Main runs 48599095911, 48069574379, and 47258046704 fail compatibility MCP
selection; 47812861764 leaves a runtime after successful stop; 48330954259
fails apt mirror integrity and 47005024888 fails npm download timeout. These
runs use the same main revision. Local delayed-response reproduction confirms
both stale selection and bridge-health overwrites; it does not prove every
historical UI failure shares identical timing.

Add deterministic request-order regressions, fake-Docker removal regressions,
and build-retry classification/cap regressions. Run admin tests/check/build,
focused Linux gateway tests, Compose workflow/evidence/wrapper contracts,
repository document/security checks, and dispatch the full Compose workflow on
PR #290's exact new head. Preserve stage evidence and cleanup checks.

Existing large Svelte orchestration surfaces remain in place for this focused
correction; new request arbitration is isolated in a small tested class. This
work does not implement or close the immutable image-bundle roadmap issue #285.

## Local results

- Compatibility admin: 209 tests pass, including mounted Svelte response-ordering
  regressions; typecheck and production build pass.
- Linux Rust 1.93.1: 29 selected runtime unit tests and five matching integration
  tests pass, including six new removal/error regressions.
- Build retry/CLI/wrapper tests and Compose harness/evidence/workflow policy
  contracts pass. New retry tests are registered in the fast validation catalog.
- Rust formatting, repository document/link policy, and production security
  baseline pass. Hosted full Compose evidence will be attached to the PR head.
- Hosted validation exposed three `clippy::never_loop` errors in imported CDP
  test peers. Replace their single-message loops with equivalent assertions;
  all 63 selected CDP tests and full-workspace Clippy pass on Rust 1.93.1.
- Build retries also require the terminal BuildKit failure to name the package
  download step. Earlier network diagnostics cannot retry a later compile error.
- Hosted Compose run 48853559551 passed all five lanes on commit `8c93a470`.
- Subsequent dependency remediation in the same PR clears the locked-dependency
  advisories and removes the expired RSA exception without changing policy; see
  [Dependency safety refresh](DEPENDENCY_SAFETY_REFRESH_PLAN.md). Hosted Compose
  must also qualify the updated dependency commit.
