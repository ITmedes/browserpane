# Hermes Browser Improvements Import

## Metadata

- Request: explicit maintainer request to import browser and client improvements.
- Related program: [#175](https://github.com/ITmedes/browserpane/issues/175).
  This import does not close its remaining negotiation/qualification issues.
- State: Locally validated; local branch `integration/hermes-browser-protocol`.
- Source: [grattis-digital/browserpane-hermes](https://github.com/grattis-digital/browserpane-hermes/tree/d1e5166e9adc7112f3258b5fabf821659147f877).
- Base: `91e0e1b0c772f8ac333b9ccd6fa09ea35b2673e3`.
- Date: 2026-12-11.

## Business Outcome And Example Use Case

A person and an automation client share a BrowserPane browser. Scrolling,
dragging, resizing, video playback and reconnecting should retain correct
pixels and release held inputs even when a viewer disappears. Improve that
path while retaining the existing owner-scoped platform and deployment model.

## Scope And Provenance

Import all 52 ordered BrowserPane patches present at source revision
`d1e5166e9adc7112f3258b5fabf821659147f877`, including their regression tests.
[The manifest](HERMES_BROWSER_IMPORT.json) records every original patch SHA-256.
The fork's [backport map](https://github.com/grattis-digital/browserpane-hermes/blob/d1e5166e9adc7112f3258b5fabf821659147f877/docs/BACKPORTING.md)
records dependencies and original evidence. Credit remains with the fork's
contributors; the root AGPL license and existing notices are preserved.

The original patches apply without conflicts. Local integration adaptations:

- Keep test fixtures compatible with the project's browser TypeScript types;
  use byte comparisons and raw Zstd test blocks without Node-only compression.
- Port the real WebGL pixel and renderer-fallback checks to the existing
  `bpane-client` package and its `playwright-core` dependency.
- Share exact visibility, GPU lease and Rust-produced compressed-group fixtures
  between native and browser tests; keep the original v1 corpus unchanged.
- Normalize imported Rust formatting and document wire additions, security
  boundaries, options and qualification gaps.

No Hermes agent, compact MCP service, supervised workflows, standalone viewer
shell, Smart 2× neural upscaler, native GPU worker, custom Xorg driver, patched
Chromium, or Hermes deployment replaces the BrowserPane platform.

## Current Evidence And Implementation

Host: damage scheduling, exact scroll repair, dimension-aware caches, resize
restoration, bounded snapshot recovery, video backpressure and active-tab hints.
Gateway: concurrent bounded admission, shared frame buffers, bounded delivery
lanes, disconnect input release, optional urgent stream and hidden-viewer pause.
Client: QOI word decoding, bounded tile predecoding, WebGL tile atlas, display
controls, drawable Canvas2D fallback, video sequencing, pointer priority,
key-release and upload backpressure, main-stream failure recovery.

## Contract Changes And Compatibility

- HTTP: additive, loopback-only `GET /viewer-presence` returns aggregate
  `viewers` and `present`; it is outside the owner-scoped v1 OpenAPI contract.
- Protocol: visibility control `0x0D`; experimental tile GPU begin/ACK
  `0x0D`/`0x0E`, capability `0x000F`; tile groups `0x0F`.
- New groups require the complete host/gateway/client update. The gateway
  expands groups for viewers without the legacy `tile_group=zstd` offer,
  including negotiated-v1 viewers, before applying capability checks.
- An optional urgent unidirectional stream carries cursor/audio frames and
  falls back to the main stream on failure. Ordering is per stream; initial
  cursor replay can briefly precede or follow a newer cursor shape.
- New full-refresh requests use the reserved CacheMiss coordinate; upgrade
  host and gateway together. Roll back the complete image set together.
- Database, owner authentication, workflows, admin routes, and public REST v1
  schemas are unchanged. Existing admin apps consume the improved client.
- A persisted Default Chromium session suppresses the extra startup URL;
  fresh profiles and app mode retain their startup behavior.

## Optional Settings And Runtime Limits

Defaults keep the CPU/Xorg path and existing deployment manifests. These are
binary/start-script options, not automatically passed through every runtime
broker policy or deployment environment:

| Setting | Default / scope |
| --- | --- |
| `--api-bind` | HTTP API defaults to `--bind` |
| `BPANE_GATEWAY_QUIC_CONGESTION` | `cubic`; optional `bbr` or `new-reno` |
| `BPANE_GATEWAY_QUIC_INITIAL_WINDOW` | unset; 2400–4194304 bytes when set |
| `BPANE_GATEWAY_QUIC_URGENT_STREAM` | false; requires viewer offer |
| `BPANE_GATEWAY_PAUSE_HIDDEN_VIEWERS` | false; visibility is otherwise informational |
| `BPANE_TILE_GROUP` | off; `zstd` or `zstd-all` requires paired components |
| `BPANE_VIDEO_STATS` | off; exactly `1` enables count diagnostics |
| `BPANE_CDP_HINT_HOLD_MS` | 0; optional 0–3000 ms hint hold |
| `BPANE_CDP_PROXY_ENABLE` | 1; colocated clients may disable the proxy |
| `BPANE_X11_DISPLAY` | 99; validated 0–999 |

GPU lease messages and the host's default-off `BPANE_GPU_TAIL` adapter are
retained to preserve the patch dependencies, but **GPU mode is not a supported
deployment in this repository**. Do not enable it, `gpu-dummy`, or external
X11 without importing and qualifying the fork's matching native worker,
driver, shaders, launch policy and recovery components as a separate task.
Sparse readback and damage-directed classification remain experimental opt-ins.
No performance, production-readiness or investor maturity claim is promoted.

## Security And Data Impact

Authentication and session visibility still precede protocol negotiation and
runtime admission. Capabilities and restricted-viewer policy remain enforced.
Pending handshakes are bounded to 64 and 10 seconds each; per-viewer reliable
queues retain a byte bound. Tile-group expansion is capped at 16 MiB and 4096
commands. Held inputs are released per connection, within a bounded set.

Presence is aggregate, without identity or browsing content, and refuses
missing/non-loopback peer addresses. A colocated reverse proxy can make remote
requests appear loopback: operators must not proxy `/viewer-presence` publicly.
The optional pause affects only picture delivery/capture; it does not stop
Chromium, suspend workflows or change resource ownership. No new persistent
sensitive data, credentials, egress logging or retention classes are introduced.

## Validation And Post-Implementation Smoke Sequence

1. Run `npm run check`, `npm test`, `npm run build`, and
   `npm run test:rendering` in `code/web/bpane-client`. The last command starts
   disposable Chrome profiles and compares actual framebuffer pixels, cache
   reuse, atlas churn, resize and renderer failure behavior.
2. On Linux, run `cargo test --locked -p bpane-host -p bpane-gateway -p bpane-protocol`.
   This includes real loopback QUIC urgent-stream failure and hidden-viewer tests.
3. Run ignored X11 capture/readback/classifier regressions against a private
   Xvfb display, serially, never against an operator's display.
4. Check formatting, repository documents and production baseline contracts.
5. Before deployment, build a matched host/gateway/client bundle and run the
   existing gateway-protocol and multisession Compose smokes. Exercise scroll,
   resize, tab hiding/showing, viewer disconnect and reconnect, including a
   restricted viewer. Enable optional features individually only in a fixture.
6. Confirm the existing admin and recording flows on that same bundle; stop
   and remove only fixture-owned sessions and containers.

## Evidence Record And Remaining Gates

Evidence is recorded below after validation. Full platform Compose, production
rollout, Pi hardware/GPU qualification, and completion of protocol program #175
are separate gates; a passing import test suite does not establish them.

Validation completed locally:

- Client: 105 test files / 968 tests pass. Coverage baseline passes with
  94.61% statements/lines, 91.15% branches and 94.69% functions.
- Client typecheck and production build pass; both SvelteKit admin typechecks
  pass against the improved client.
- Real Chrome 159 pixel checks on Apple M4 Pro / ANGLE Metal: zero channel
  mismatches for ordinary, resized and atlas-churn draws; cache reuse and
  context-loss checks pass. Canvas2D fallback draws exact QOI/Zstd/scroll pixels
  under simulated renderer rejection/failure; missing Canvas2D fails cleanly.
- Linux aarch64 Rust 1.93.1: 1,261 host, gateway and protocol tests pass in an isolated
  container, including negative/recovery loopback QUIC tests. Compose and
  Postgres tests marked ignored remain unrun.
- Private Xvfb: nine capture/readback regressions and classifier lifecycle
  regression pass serially in an isolated container without host X11 access.
- `cargo fmt --all -- --check`, `git diff --check`, and the production security
  baseline contract and repository document/link checks pass.
- Protocol Clippy (`--all-targets -- -D warnings`) passes on pinned Rust 1.93.1.
  The system Rust 1.98 Clippy adds a `chunks_exact_to_as_chunks` lint to the
  existing fixture readers; its stricter run does not pass. No unrelated
  baseline fixture rewrites were included.

No existing live stack was rebuilt or restarted. Full platform Compose smokes
on the imported image set and Pi/GPU hardware tests have not run. Existing host
compiler warnings remain; passing unit tests are not a warning-free lint claim.
