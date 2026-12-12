# Dependency safety refresh

Request: resolve PR #290's dependency-safety failures, including necessary code
adaptations, following the Hermes import and Compose corrections.

## Acceptance and approach

- Refresh vulnerable Rust and npm dependencies against current advisory data.
  Prefer compatible patched releases; make explicit upgrades where the supported
  dependency range cannot resolve a fix.
- Preserve the owner-scoped API, archive limits/path validation, PostgreSQL
  migrations, OIDC checks, and browser protocol behavior.
- Remove obsolete exceptions only when the corresponding vulnerable dependency
  leaves the lockfile. Do not waive findings or extend expired exceptions to
  obtain a passing scan.
- Keep runtime defaults and the CI audit policy intact. Document any necessary
  toolchain or package API adaptations.

## Validation

Baseline: 105 policy findings across Cargo.lock and six npm lockfiles (31 Rust
advisories; npm high/critical advisories repeat across packages), plus the
expired RSA exception. Preserve machine-readable local baseline reports.

Run the complete dependency scan; changed Node package tests, typechecks/builds
and coverage gates; OpenAPI check/compatibility; pinned Linux Rust formatting,
Clippy, workspace tests and coverage. Exercise ZIP/archive safety regressions
and the PostgreSQL migration/session-store contract. Push to PR #290 using the
repository-scoped thebackplane session and dispatch exact-head Compose.

## Implemented adaptations

- Compatible Rust security updates cover QUIC/TLS, JSON/URL parsing, constant-time
  utilities and zstd. ZIP moves to 9.0.5; invalid entry-name decoding fails import.
- SQLx moves to exactly aligned core/PostgreSQL 0.9.1 crates. The umbrella/macro
  graph retained unused vulnerable SQLite metadata even with default features
  disabled. The small build adapter delegates migration resolution to SQLx and
  embeds the same SQL, order and transaction flags; the runtime migrator still
  owns checksums, locking and execution. This removes unused MySQL/SQLite/RSA
  dependencies instead of approving or renewing exceptions.
- Rust 1.94.1 satisfies SQLx's 1.94 minimum; CI cache keys and builder inspection
  follow the pin. Node remains 22.23.2.
- Admin apps use SvelteKit 3/static adapter 4. CSP, base paths and preprocessing
  move into Vite configuration; TypeScript extends `$app/tsconfig`. An explicit
  `$lib` alias preserves existing imports (supported but deprecated by Kit 3).
  Compatibility navigation derives its base via `resolve('/')`. The workflow
  inspector notifies version selection in the same effect pass, without relying
  on an effect rerunning after writing its own dependency.
- The client uses Vitest/coverage 4.1.12 with constructible browser API mocks.
  Additional audio, transport-error and file-drop tests preserve the existing
  branch coverage gate under the newer instrumentation. No threshold is lowered.
- MCP bridge, admin authentication and OpenAPI transitive dependencies are
  refreshed within supported ranges. All eight npm lockfiles and Cargo.lock
  pass the dependency policy; the exception list is empty.

## Local verification

- Rust 1.94.1 Linux: full-workspace Clippy and 1,398 tests pass; line coverage is
  62.61% against the unchanged 54.8% gate. Includes migration byte/checksum parity
  and malformed ZIP name regression tests.
- Client: 995 tests, typecheck, build, coverage (87.58% branches), and real-Chrome
  pixel/fallback checks pass.
- Compatibility admin: 209 tests, typecheck and prefixed build pass.
- Unified admin: 638 tests, typecheck, coverage and prefixed build pass.
- Shared auth tests/coverage/build, MCP bridge tests/build, and OpenAPI tests,
  schema/example checks and compatibility with origin/main pass.
- Builder, CSP/security, dependency-policy, document and formatting checks pass.
- The ignored PostgreSQL session-store contract passes against an isolated
  PostgreSQL 16 instance, exercising real migrations and repeated store access.
  The temporary database/network were removed after validation.
- Exact-head hosted Compose qualification is tracked in PR #290.

## Hosted Node follow-up

Validation run 48933360908 passes dependency safety, Rust and the other Node
packages, but the client batch-order test assumes a zero-delay timer also drains
MessageChannel tasks. CI observed the timer first. Wait for the expected decode
and ACK events explicitly, preserving the exact event-order assertions, and
exercise both MessageChannel and the timer fallback. Validate the complete client
CI stage sequence, then confirm the hosted Node job on the new PR head.

The full client CI sequence passes locally on Node 22.23.2: clean install,
typecheck, 996 tests, coverage (87.61% branches) and production build.

Compose run 48933369717 also exposed a native browser fetch receiver error in
the standalone preview. Shared auth and admin API adapters captured bare fetch
and invoked it as a class member. Bind the default browser fetch at those
boundaries, preserving explicitly injected implementations; add receiver-sensitive
auth/config/API regressions and run admin/auth checks, tests, coverage and builds.

The hosted Browser client job passes on `fbf4a70b` (Validation run 48934825126).
A real Chrome check reproduces the unbound native fetch exception and confirms
that the fixed default auth-config and authenticated API requests succeed.

All 11 auth/admin validation stages pass locally after binding fetch, including
209 compatibility-admin tests, 639 unified-admin tests, coverage and builds.
