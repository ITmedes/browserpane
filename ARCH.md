# BrowserPane Architecture Deep Dive

## What It Is

BrowserPane is a browser-native remote browser and workflow platform. It renders
a Linux desktop inside a browser `<div>` using WebTransport, WebCodecs, and
WebGL 2 while exposing owner-scoped control-plane APIs for sessions, egress
profiles, recordings, workflows, files, credentials, approved extensions, and
identity/access-review summaries. The container size drives the remote
resolution pixel-for-pixel.

The canonical frozen v1 session-control contract is
[openapi/bpane-control-v1.yaml](openapi/bpane-control-v1.yaml). Generated
operation, classification, and executable-example artifacts remain checked
against that contract. A separately validated compatibility manifest inventories
non-v1 web, identity-provider, MCP, legacy gateway, and local trust-helper
surfaces without promoting them into v1. The web image publishes these artifacts
under `/openapi/`; admin-new strictly parses them for `/api`, `/coverage`, and
`/docs` instead of maintaining a second API inventory.

The topology below tracks the current repo shape across browser, gateway,
runtime, automation, recording, and persistence boundaries.

The system has seven primary runtime roles plus persistent control-plane stores:

```
┌─────────────┐   Unix Socket   ┌─────────────┐   WebTransport   ┌─────────────┐
│  bpane-host │ <─────────────> │bpane-gateway│ <──────────────> │   Browser    │
│  (Rust)     │   binary frames │  (Rust)     │   QUIC streams   │  (TS)       │
└─────────────┘                 └─────────────┘                   └─────────────┘
       │                              │   │   │
       │ CDP (ws://9222)              │   │   └─ HTTP API (:8932)
       v                              │   │
┌─────────────┐                       │   ├──────────────┐
│  Chromium   │                       │   │              │
│  (desktop)  │                       │   v              v
└─────────────┘                ┌─────────────┐   ┌─────────────┐
                               │ mcp-bridge  │   │ workflow-   │
                               │  (Node.js)  │   │ worker      │
                               └─────────────┘   └─────────────┘
                                      │                 │
                                      │         ┌─────────────┐
                                      │         │ recording-  │
                                      │         │ worker      │
                                      │         └─────────────┘
                                      └─────────┬─────────────┘
                                             v
                                 ┌───────────────────────┐
                                 │ Postgres + Vault KV   │
                                 │ control-plane stores  │
                                 └───────────────────────┘
```

---

## Tech Stack

| Layer | Technology | Why |
|-------|-----------|-----|
| Host agent | Rust + Tokio | Low-latency async I/O, zero-copy frame handling, direct X11 access |
| Screen capture | X11 SHM + XDamage + XComposite | Incremental damage, shared-memory pixel access, no full-frame polling |
| Video encode | FFmpeg x11grab -> libx264 | H.264 Baseline for WebCodecs compat; process isolation from host |
| Gateway | Rust + wtransport | QUIC/WebTransport server with reliable streams + datagrams |
| Metrics and alerts | prometheus-client + OpenMetrics + Prometheus rules + Grafana | Explicit gateway-owned bounded registry plus a validated backend-neutral recording/alert/dashboard starter pack |
| Tracing | OpenTelemetry + W3C Trace Context + OTLP gRPC | Opt-in gateway-to-runtime-broker lifecycle correlation through a vendor-neutral collector boundary |
| Browser client | TypeScript + fzstd | WebGL 2 compositing (Canvas 2D fallback), WebCodecs H.264 decode, WebTransport API |
| Wire protocol | Custom binary, no serde | Manual `[u8]` encode/decode for minimal overhead and zero alloc on hot path |
| Tile compression | QOI or Zstd (configurable) | QOI: fast decode, good for UI; Zstd: better ratio for complex content |
| Audio | PipeWire -> FFmpeg -> Opus or IMA-ADPCM | 48 kHz stereo, silence-gated; Opus default (64 kbps CBR), ADPCM fallback |
| MCP bridge | Node.js + @playwright/mcp | Streamable HTTP + SSE bridge for browser automation with live supervision |
| Session store | PostgreSQL 16 | Durable owner-scoped `/api/v1/sessions`, workflows, recordings, and reusable runtime inputs |
| Secret store | HashiCorp Vault KV v2 | Externalized workflow credential payloads |
| Deployment | Docker Compose | Local development uses 9 long-lived services; the independent single-node profile uses 4 long-lived services plus broker-launched workloads |

---

## Deployment Topology

Nine long-lived services across the application bridge network
(`172.28.0.0/24`) and a private Docker-control network, plus an
on-demand `workflow-worker` image profile. Workflow and recording workers are
short-lived jobs launched through the selected direct or broker control path;
they are not long-lived compose services. Local compose defaults to the
`docker_pool` session runtime backend. The gateway image trusts the mounted local checkout at
`/workspace` through the workflow source trusted-local-root policy. The source
resolver rejects paths outside that explicit development mount, then supplies
short-lived `safe.directory` entries for only the validated repository while
Git resolves or materializes it. The image does not carry a process-wide Git
trust exception.

The gateway does not mount the host Docker socket. Its Docker CLI uses
`DOCKER_HOST` to reach a digest-pinned `docker-proxy` that is shared only with
the gateway on the internal Docker-control network. The proxy owns the
read-only socket mount and allows the container, volume, daemon-info, ping, and
version API families required by the current runtime implementation. This is a
Compose defense-in-depth boundary: container-create and volume access remain
too broad to constitute resource-level production authorization.

The opt-in production-like `deploy/compose.runtime-broker.yml` topology inserts the authenticated
runtime broker for browser, workflow-worker, and recording-worker lifecycle
operations and its isolated storage-helper adapter. In that mode the broker
reaches the same Docker proxy over a broker-only control network and derives
Docker-sensitive fields from typed BrowserPane intent plus trusted startup
configuration. `broker_pool` routes session-data and browser-context storage
through the same authenticated boundary, while workspace artifact reads and
binding state remain gateway-owned. The gateway has no Docker endpoint, proxy
dependency, socket mount, or Docker-control network membership in this
topology. Base Compose remains the explicit local direct `docker_pool`
compatibility path with a fail-closed broker.

The independent `deploy/single-node/compose.yml` profile applies that broker
boundary to a bounded single-host deployment. It runs only `web`, `gateway`,
`runtime-broker`, and `docker-proxy` as long-lived services and requires
external OIDC, Postgres, Vault, trusted ingress/certificates, and immutable
registry images. The gateway consumes deployment secrets from protected files;
the broker delivers dynamic workflow/recording worker credentials through
bounded one-shot stdin so they are absent from Docker environment, command,
and filesystem inspection. Browser, workflow, recording, and storage-helper
containers remain broker-launched workloads.

```
              Browser / E2E Test
                     │
                     v
       ┌──────────────────────────┐
       │  nginx (web, :8080)      │
       │  / -> /admin-new/        │
       │  /admin/ compatibility   │
       │  /test-embed.html        │
       │  /dist/ -> bpane-client   │
       │  /auth-config.json       │
       │  /cert-hash -> cert.pem  │
       │  /cert-fingerprint ->    │
       │     cert.pem             │
       └────────────┬─────────────┘
                    │
           Docker Bridge Network
                    │
   ┌──────────────┬──────────────┬──────────────┬──────────────┬──────────────┬──────────────┐
   │              │              │              │              │              │              │
   v              v              v              v              v              v              v
┌──────────┐ ┌──────────────┐ ┌───────────────┐ ┌──────────────┐ ┌──────────────┐ ┌──────────┐
│bpane-host│ │bpane-gateway │ │  mcp-bridge   │ │   Keycloak   │ │   Postgres   │ │  Vault   │
│ .0.10    │ │ :4433 (QUIC) │ │ :8931 (/mcp,  │ │ :8080/.8091  │ │ :5432/.5433  │ │ :8200    │
│          │ │ :8932 (HTTP) │ │  /sse)        │ │ local OIDC   │ │ control-plane│ │ KV v2    │
│ Xorg :99 │ │              │ │ @playwright/  │ │ realm        │ │ state        │ │ secrets   │
│ OpenBox  │ │ Unix socket  │ │ mcp (STDIO)   │ │              │ │              │ │          │
│ Chromium │ │ <-> host IPC │ │               │ │              │ │              │ │          │
│ PipeWire │ │              │ │ Supervisor    │ │              │ │              │ │          │
│ FFmpeg   │ │ Session +    │ │ monitor       │ │              │ │ Session,     │ │          │
│bpane-host│ │ workflow API │ │ (polls API)   │ │              │ │ workflow,    │ │          │
│          │ │              │ │               │ │              │ │ recording    │ │          │
│ CDP :9222│ │ Max 10       │ │ MCP clients   │ │              │ │ metadata     │ │          │
│ -> :9223 │ │ viewers      │ │ connect here  │ │              │ │              │ │          │
└──────────┘ └──────────────┘ └───────────────┘ └──────────────┘ └──────────────┘ └──────────┘
      │               ^
      └───────────────┘
       /run/bpane/agent.sock

direct compatibility:
bpane-gateway -- DOCKER_HOST --> docker-proxy -- read-only socket --> Docker daemon

production-like broker topology:
bpane-gateway -- typed OIDC operations --> runtime-broker --> docker-proxy --> Docker daemon
bpane-gateway -X- docker-control; private proxy network; no published proxy port

bounded single-node deployment:
trusted ingress --> web / WebTransport gateway --> runtime-broker --> docker-proxy
external OIDC / Postgres / Vault; four long-lived BrowserPane services
```

**Ports exposed to host machine:**
- `8080/tcp` — nginx (web UI, auth config, cert hash, SDK dist)
- `4433/tcp+udp` — WebTransport (QUIC)
- `8932/tcp` — gateway HTTP API
- `8091/tcp` — local Keycloak realm for dev/testing
- `8931/tcp` — MCP bridge (`/mcp`, `/sessions/{id}/mcp`, `/sse`, `/sessions/{id}/sse`)
- `5433/tcp` — local Postgres for the session control plane
- `8200/tcp` — local Vault dev server for credential bindings

The local MCP bridge runs the package-installed `@playwright/mcp` executable
from its own dependencies rather than downloading `@playwright/mcp@latest` at
first client connect.

### Security Boundaries

The canonical profiles have different security meanings:

- `deploy/compose.yml` is local development. Its demo identity, Vault dev root
  token, published dependency ports, local certificates, direct Docker
  compatibility path, and unconfined direct-runtime seccomp are deliberate
  development exceptions.
- `deploy/compose.yml` plus `deploy/compose.runtime-broker.yml` is
  production-like broker validation. It proves typed runtime authorization,
  gateway Docker isolation, private broker/proxy reachability, immutable
  runtime images, constrained broker process posture, and live browser/worker/
  storage behavior. It is not a supported production package.
- `deploy/single-node/compose.yml` is the hardened, bounded deployment baseline
  for one Linux Docker host. It packages secret files, immutable image inputs,
  external dependencies, structured preflight, broker-only runtime authority,
  and an operator runbook. It is not HA, managed-cloud, complete SLO/capacity,
  compliance, or universal production-readiness evidence. Issue #66 and the
  focused production owners retain those target-specific gates.

The current assets, actors, trust boundaries, controls, and residual risks are
maintained in `docs/THREAT_MODEL.md`. Required application, deployment,
infrastructure, and operator controls are in
`docs/PRODUCTION_SECURITY_BASELINE.md`. Their composed static contract is:

```bash
node scripts/check-production-security-baseline.mjs
```

The contract is necessary evidence, not a substitute for live broker isolation,
affected end-to-end journeys, load/capacity qualification, or external security
review.

**Host container internals:** Xorg with dummy video driver (3840x2160 virtual
framebuffer, runtime resizable via xrandr), OpenBox WM (locked down, no
keybinds), Chromium from xtradeb PPA (software rendering via SwiftShader,
CDP on :9222 proxied to :9223 via socat), PipeWire + PulseAudio compat
(null sink `bpane-desktop` at 48 kHz/stereo/S16LE), FFmpeg for both screen
capture and audio capture, and the `bpane-host` Rust binary.

---

## Components

### bpane-host

The host agent runs inside the Linux environment being shared. It owns the
capture, classification, media, and host-interaction hot paths.

**Capture pipeline:**
- Connects to X11 display via `x11rb` (RustConnection)
- XDamage tracks incremental screen changes (8ms coalesce window)
- XComposite redirects subwindows for reliable capture
- MIT-SHM shared memory for zero-copy pixel access (XRGB8888)
- XFixes cursor shape/position tracking (adaptive 10-60Hz polling)

**Tile system (`tiles/`):**
This is the architectural centerpiece. The screen is divided into a grid of
64x64 pixel tiles. Each frame, the system:

1. **Damages** — XDamage bounding box narrows which tiles to examine
2. **Captures** — SHM GetImage pulls pixels for damaged tiles only
3. **Hashes** — xxHash3 per-tile for change detection
4. **Deduplicates** — two levels:
   - Per-position: skip if hash unchanged at same (col, row)
   - Content-addressable: detect hash reuse across positions (scroll optimization)
5. **Encodes** — multi-codec strategy per tile:
   - Solid color -> `Fill` (~9 bytes)
   - Hash match -> `CacheHit` (~13 bytes)
   - UI content -> `Qoi` or `Zstd` (1-10 KB)
   - Video region -> deferred to H.264 on separate channel
6. **Detects scrolls** — compares tile hash columns to find vertical/horizontal
   displacement, emits `ScrollCopy` + `GridOffset` instead of re-encoding

**H.264 pipeline:**
- FFmpeg x11grab subprocess captures screen -> libx264 encode
- NAL unit extraction from Annex B byte stream
- Keyframe every ~250ms (GOP 15 at 60fps) for fast artifact recovery
- Configurable bitrate, preset, profile via environment variables
- Three modes via `BPANE_H264_MODE`: `always` (full screen), `video_tiles`
  (only CDP-detected video regions), `off` (tiles only)

**CDP integration (`cdp_video.rs`):**
- Connects to Chromium DevTools Protocol (WebSocket)
- Extracts `<video>` element bounds for targeted H.264 encoding
- Reads scroll position for scroll detection tuning
- Pauses page videos during scroll (reduces capture noise)

**Input injection:**
- XTest extension for keyboard and mouse events
- evdev keycodes from browser `KeyboardEvent.code`
- Absolute mouse positioning (client coords -> screen coords)
- Keyboard layout passthrough via CDP `InsertText` for Unicode codepoints

**Audio capture (`audio/`):**
- PipeWire/PulseAudio -> FFmpeg -> configurable codec
- Three codecs: Opus (64 kbps CBR, default), IMA-ADPCM (4:1), raw PCM
- Codec-tagged frame format: `[magic: "WRA1"][codec: u8][reserved][payload]`
- Silence gate: -50 dBFS threshold, 220ms hangover
- Graceful degradation if PipeWire unavailable

**Microphone input (`audio/input.rs`):**
- Receives Opus audio from browser via CH_AUDIO_IN
- Pipes decoded audio to host application via loopback

**Camera ingress (`camera.rs`):**
- Receives H.264 access units from browser via CH_VIDEO_IN
- Spawns FFmpeg to decode H.264 -> v4l2loopback virtual camera
- Chromium's `getUserMedia()` sees it as a real webcam
- Disabled by default in compose; requires `v4l2loopback` on host

**File transfer (`filetransfer.rs`):**
- Upload: browser sends FileHeader -> FileChunk (64 KB) -> FileComplete
- Download: monitors directory for new files, sends chunked
- Session-specific upload directories, size validation

**Clipboard sync (`clipboard.rs`):**
- X11 CLIPBOARD selection via XFixes SelectionNotify
- FNV-1a hash for echo prevention (avoids round-tripping own writes)
- Max 1 MiB text payloads

### bpane-gateway

WebTransport relay, shared-session coordinator, and owner-scoped control-plane
service.

- **WebTransport server** (wtransport crate, QUIC + TLS on port 4433)
- **Lifecycle coordinator** (`lifecycle.rs`): monotonic
  `starting -> running -> draining` state shared by the HTTP and WebTransport
  listeners; the first SIGINT/SIGTERM starts bounded drain and a second signal
  forces termination
- **Readiness aggregation** (`readiness.rs`): concurrent, individually bounded
  checks for the configured session store, runtime manager, credential
  provider, and recording/workspace artifact stores; logs only readiness
  transitions
- **Metrics facade** (`metrics.rs`): gateway-owned OpenMetrics registry with
  bounded HTTP RED labels, scrape-time runtime-capacity gauges, and label-free
  workflow/event-delivery/recording/playback/retention counters registered from
  the same observability instances that serve authenticated operations
  snapshots; resource ids, raw paths, URLs, credentials, browser content, and
  egress data are excluded
- **Prometheus operations example** (`deploy/examples/observability`): private
  gateway scrape configuration, bounded SLI recording rules, conservative
  starter alerts, deterministic upstream `promtool` tests, and a checked-in
  operator runbook. A repository-authoritative Grafana OSS dashboard provisions
  20 aggregate operations panels and a private Prometheus datasource with no
  host ports or embedded credentials. Thresholds remain proposals until
  calibrated against a named deployment and workload; alert routing, durable
  monitoring storage, and public exposure are not included.
- **Runtime trace path** (`bpane-telemetry` plus `bpane-runtime-client`):
  optional W3C `traceparent`/`tracestate` continuation from bounded gateway HTTP
  spans through authenticated runtime-broker calls into fixed broker
  authentication, execution, policy, and Docker lifecycle spans. Export uses
  OTLP gRPC and is disabled by default. BrowserPane does not provide a trace
  storage backend, and baggage plus resource identifiers are excluded.
- **Session hub** (`session_hub.rs`): one host agent, N browser clients
  - Broadcast: host -> all clients (tokio broadcast channel, capacity 1024)
  - Merge: all clients -> host (mpsc channel)
  - Caches SessionReady + last keyframe + grid config for late joiners
  - Browser sessions are collaborative by default
  - If `--exclusive-browser-owner` is enabled, the first browser is owner and later browser clients are viewers
  - Viewer cap: configurable via `--max-viewers` (default 10)
- **Session registry** (`session_registry.rs`): manages hub lifecycle with
  TOCTOU-safe concurrent join (two-phase lock pattern)
- **Session control** (`session_control.rs`): owner-scoped versioned session resources with:
  - Postgres-backed persistence in normal runtime
  - in-memory backend fallback for tests and dev fallback mode
  - session-scoped connect metadata and routing keyed by public `session_id`
  - runtime compatibility metadata so `static_single` / `docker_single` can expose the legacy single-runtime contract while `docker_pool` / `broker_pool` expose true session-runtime routing
- **Session manager** (`session_manager.rs`): internal gateway boundary for session lifecycle/runtime orchestration
  - this is the only runtime-lifecycle surface the rest of the gateway should depend on
  - current responsibilities are:
    - resolve `session_id -> runtime endpoint`
    - attach/reconcile persisted runtime assignments
    - expose runtime profile/capacity semantics to session control
    - mark runtime-backed sessions active/idle and release them on stop
- **Runtime manager** (`runtime_manager.rs`): current backend implementation behind `SessionManager`
  - current backends are:
    - `static_single`: one shared host socket, with idle release semantics in the gateway
    - `docker_single`: opt-in Docker-backed worker startup/shutdown for the active session, with idle timeout and one active runtime at a time
    - `docker_pool`: Docker-backed worker pool with explicit `max_active_runtimes` and `max_starting_runtimes`; this is the default local compose backend
    - `broker_pool`: production-like Docker-host backend that reuses Docker pool admission,
      persistence, and context semantics but sends browser, worker, and typed
      storage operations through `bpane-runtime-client`
  - session resources, runtime capacity, and compatibility routing now derive from this runtime profile
  - local compose exercises `docker_pool` through an internal Docker API proxy, a shared socket-only runtime volume, per-session browser data volumes, and a shared host-worker env profile; the gateway itself has no Docker socket mount
  - the runtime-broker overlay exercises `broker_pool` with broker-owned
    immutable browser and worker images, extension and environment snapshots,
    worker policy, container policy, and Docker adapters, including
    request-scoped bounded input staging and network-disabled storage helpers
    running as the unprivileged `bpane` user; the gateway is isolated from
    Docker control and base Compose remains the direct compatibility path
  - the direct compatibility proxy blocks unrelated API families and is checked
    by `scripts/validate-docker-runtime-boundary.mjs`; the broker topology adds
    request-body policy for owned images, names, networks, mounts, privileges,
    resources, and lifecycle targets, while non-Docker deployments still need
    policy-equivalent orchestrator adapters
  - Docker runtime assignment metadata is now persisted in Postgres and reconciled on gateway startup, so an existing pool-mode worker can be rebound after a gateway restart without launching a duplicate runtime
  - Docker-backed workers now receive `BPANE_SESSION_ID` plus explicit profile/upload/download paths under a session-specific data root, so reconnecting a stopped session reuses cookies/cache/downloads and Chromium session-restore state without exposing one shared browser data root
  - this is profile-backed restoration, not true container/process suspension: exact live in-memory browser state only survives while the worker is still running
  - release lifecycle preserves the session resource and profile while releasing the live runtime; status exposes `runtime_state`, `runtime_resume_mode`, and release/stop timestamps so callers can distinguish exact-live reconnects from profile-backed restarts
- **MCP ownership**: atomic session-automation state in the gateway
  - MCP automation does not by itself demote browser clients into viewers
  - if MCP is the initial active connector it can seed and hold the session
    resolution until ownership is cleared
  - if a browser client is already active, that browser-defined input/ownership
    state remains authoritative while MCP automation attaches alongside it
- **Auth** (`auth/`): OIDC/JWT validation for browser and API clients, plus legacy HMAC token compatibility for migration and tests
- **Identity/access review** (`api/identity.rs`, `api/service_principals.rs`, `api/identity_mappings.rs`): bearer-principal summary, bounded safe OIDC group/claim normalization, owner-scoped service-principal registry metadata, explicit identity-to-project mappings, effective user/service-principal/group/claim mapping evaluation, unmapped-principal signals, sanitized resource counts, project usage, and delegated automation-principal summaries
- **Heartbeat**: disconnects after 15s without CONTROL ping
- **HTTP API** (`api.rs`, :8932):
  - `GET /healthz` — unauthenticated process liveness without resource data
  - `GET /readyz` — unauthenticated lifecycle and sanitized dependency readiness; returns 503 while starting, draining, or degraded
  - `GET /metrics` — unauthenticated aggregate OpenMetrics request/runtime-capacity surface intended for a trusted collector network; it is outside the owner-scoped v1 contract
  - canonical frozen v1 contract: `openapi/bpane-control-v1.yaml`
  - `GET /api/v1/identity/me` — normalized current bearer principal, classified as user, service principal, or legacy dev token
  - `GET /api/v1/identity/access-review` — sanitized owner-scoped access review with service-principal registry metadata, identity-to-project mappings, safe group/claim mapping evaluation, unmapped-principal signals, project usage, resource counts, and automation delegations
  - `POST /api/v1/service-principals` — register an owner-scoped external OIDC client as a service principal
  - `GET /api/v1/service-principals` — list owner-scoped service principals with lifecycle and last-observed metadata
  - `GET /api/v1/service-principals/{id}` — fetch one owner-scoped service principal
  - `PUT /api/v1/service-principals/{id}` — replace one owner-scoped service principal, including active/disabled state
  - `POST /api/v1/identity-mappings` — map an external user, group, claim, or registered service principal to an owner-scoped project
  - `GET /api/v1/identity-mappings` — list owner-scoped identity-to-project mappings
  - `GET /api/v1/identity-mappings/{id}` — fetch one owner-scoped identity mapping
  - `PUT /api/v1/identity-mappings/{id}` — replace one owner-scoped identity mapping, including active/disabled state
  - `POST /api/v1/sessions` — create a persistent session resource with optional project/template/context/network bindings and optional capability restrictions
  - `GET /api/v1/sessions` — list owner-scoped sessions, with catalog filters for template id, lifecycle/runtime state, labels, integration context, limit, and offset
  - `GET /api/v1/sessions/{id}` — fetch one owner-scoped session resource
  - `DELETE /api/v1/sessions/{id}` — safe-stop one owner-scoped session resource
  - `POST /api/v1/browser-contexts` — create an owner-scoped or project-owned browser context catalog entry
  - `GET /api/v1/browser-contexts` — list owner-scoped browser contexts with optional project summary, visible-session, active-runtime, optional profile-storage, storage-limit, and retention-expiry summary
  - `GET /api/v1/browser-contexts/{id}` — fetch one browser context with optional project summary, visible-session, active-runtime, optional profile-storage, storage-limit, and retention-expiry summary
  - `POST /api/v1/browser-contexts/{id}/clone` — clone an inactive reusable context into a new owner-scoped or project-owned reusable context; docker-backed runtimes copy profile volume data when present
  - `GET /api/v1/browser-contexts/{id}/export` — download an inactive reusable context as a zip archive with manifest and optional docker-backed profile payload; ZIP assembly runs on Tokio's blocking pool
  - `POST /api/v1/browser-contexts/import` — import a BrowserPane export archive into a new owner-scoped or project-owned reusable context; authentication precedes bounded body reads, archive preflight runs off the async executor with bounded concurrency, and docker-backed runtimes restore validated `profile.tar.gz` data when present
  - `DELETE /api/v1/browser-contexts/{id}` — delete one browser context; docker-backed runtimes remove the context profile volume and reject active writers
  - `POST /api/v1/session-templates` — create a reusable owner-scoped session template
  - `GET /api/v1/session-templates` — list reusable owner-scoped session templates
  - `GET /api/v1/session-templates/{id}` — fetch one session template
  - `PUT /api/v1/session-templates/{id}` — replace a session template and increment its version
  - `POST /api/v1/projects` — create an owner-scoped project with labels, state, quota metadata, usage-budget enforcement mode, template/egress/extension/reusable-context/file-workspace policy bindings, browser upload/download, session-file binding, manual-recording policy switches, and usage counters
  - `GET /api/v1/projects` — list owner-scoped projects with sanitized usage summaries
  - `GET /api/v1/projects/{id}` — fetch one project
  - `PUT /api/v1/projects/{id}` — replace one project, including quota metadata, policy bindings, and lifecycle state
  - `GET /api/v1/projects/{id}/usage` — fetch current project usage counters
  - `POST /api/v1/egress-profiles` — create an owner-scoped or project-scoped egress profile with sanitized proxy, optional proxy-auth credential binding reference, bypass, custom CA, and traffic-observation metadata
  - `GET /api/v1/egress-profiles` — list owner-visible egress profiles with optional project summaries
  - `GET /api/v1/egress-profiles/{id}` — fetch one egress profile
  - session and workflow-run resources can carry `project_id`, a project summary, and an admission decision; project-scoped session creation enforces active-session quotas plus project template/egress/extension/reusable-context allow-lists and can reject new sessions when `usage_budget_enforcement=block_session_creation` and either `max_session_creations`, the rolling `max_session_creations_per_window` budget, or `max_runtime_usage_ms` is exhausted; project policy can also block live browser uploads/downloads, session-file bindings, manual recording starts, and unapproved file workspaces for project sessions and workflow runs, with session capabilities reflecting both explicit create-time restrictions and project file-transfer restrictions; project-scoped workflow dispatch queues runs when `max_active_workflow_runs` is exhausted, project usage reports session creations, live-plus-finalized browser runtime milliseconds, sanitized egress receive/transmit byte totals, retained storage, and usage alerts, and project retained-storage quotas are enforced for workflow produced files, completed recording artifacts, session files, and files retained in project-owned file workspaces
  - egress traffic observation is intentionally proxy-side: session resources and gateway startup logs expose safe correlation metadata, while the configured egress proxy or secure web gateway owns URL/status/bytes/timing logs. Egress usage ingestion accepts sanitized byte deltas through session-scoped APIs, and the local egress-observer fixture includes a Squid-log reporter that joins docker runtime labels to proxy client IPs without sending URLs, status, timing, payload, credentials, CA material, or decrypted traffic to BrowserPane. TLS-intercept mode is an explicit egress profile setting and requires proxy, custom CA, and sensitive-log sink references. Egress profiles and proxy authentication bindings can be owner-scoped or project-scoped; project-bound profiles and bindings are only usable by sessions in the same project, and proxy credentials are materialized only as a session-local runtime auth file.
  - `POST /api/v1/sessions/{id}/access-tokens` — mint a short-lived session-scoped connect ticket
  - `POST /api/v1/sessions/{id}/stop` — explicit safe-stop with blocker reporting
  - `POST /api/v1/sessions/{id}/release` — release the live runtime while preserving the session resource and profile
  - `POST /api/v1/sessions/{id}/kill` — force-kill live attachments and release runtime
  - `POST /api/v1/sessions/{id}/connections/{connection_id}/disconnect` — disconnect one live attachment
  - `POST /api/v1/sessions/{id}/connections/disconnect-all` — disconnect all live attachments without force-killing the session
  - `POST /api/v1/sessions/{id}/automation-owner` — delegate one session to an automation principal
  - `DELETE /api/v1/sessions/{id}/automation-owner` — clear automation delegation
  - `GET /api/v1/sessions/{id}/status` — side-effect-free session-scoped lifecycle/runtime/presence view, including runtime resume mode, role counts, idle timing, stop eligibility, live connection descriptors, and stopped-session snapshots
  - `POST /api/v1/sessions/{id}/mcp-owner` — session-scoped MCP ownership claim
  - `DELETE /api/v1/sessions/{id}/mcp-owner` — session-scoped MCP ownership release
  - session-scoped file binding routes attach owner-approved workspace files to
    a session mount contract, expose bound content through session-scoped APIs,
    and preserve automation-read access before runtime materialization
  - session-scoped recording routes expose segment lifecycle, playback/export, and artifact download
  - workflow routes expose definitions, immutable versions, runs, logs, events, and run-scoped automation access
  - project-scoped Workflow Endpoint routes bind one approved immutable
    version to a stable key, enforce narrow registered-service-principal
    invoke/read/cancel/artifact grants, and persist endpoint/caller idempotency
    plus typed outcome and side-effect evidence without broadening owner APIs
  - reusable workflow input routes expose file workspaces, credential bindings, and approved extensions
  - `GET /api/session/status` — client counts, resolution, telemetry
  - `POST /api/session/mcp-owner` — claim session, lock resolution
  - `DELETE /api/session/mcp-owner` — release ownership
  - owner and worker/internal resource endpoints require their documented
    bearer credential; `/healthz`, `/readyz`, and `/metrics` are intentionally
    unauthenticated resource-free operational endpoints and require deployment
    network policy
  - the `/api/session/*` routes are compatibility-only and are intentionally outside the frozen v1 contract
- **Relay** (`relay.rs`): bidirectional Unix socket <-> async bridge, 64 KB read
  buffer, zero-copy frame slicing with `Bytes`
- **Recording lifecycle** (`recording_lifecycle.rs`, `recording/retention.rs`, `recording/artifact_store.rs`):
  - starts/stops passive recorder workers for `recording.mode=always`
  - preserves the direct Docker path while `broker_pool` delegates typed
    launch/inspect/remove operations to the runtime broker
  - launches recorder workers with session-scoped connect tickets, ordinary
    read/connect automation access, and a separate completion/failure
    capability bound to one session and recording
  - accepts only the deterministic regular WebM under the configured shared
    staging root, rejects path aliases and symlinks, and derives retained bytes
    from the staged artifact before moving it into the separate managed store
  - persists per-segment metadata, linkage, termination reasons, and artifact refs
  - enforces retention and playback/export visibility through the control plane
- **Browser context lifecycle** (`browser_contexts/retention.rs`, `runtime_manager.rs`, `session_control.rs`):
  - reusable profile metadata carries optional storage limits, retention windows, and derived expiry timestamps
  - rejects new reusable sessions from a context once inspected docker profile storage exceeds the configured per-context limit
  - clones inactive reusable contexts into new owner-scoped reusable contexts and copies docker-backed Chromium profile volume data when present
  - exports inactive reusable contexts as zip archives containing manifest metadata plus `profile.tar.gz` when docker profile data exists
  - imports BrowserPane export archives into new reusable contexts after bounding compressed/expanded bytes and entry counts and rejecting traversal, links, and special files; imports never overwrite existing context ids
  - scans expired ready contexts on startup and then on a configurable interval
  - removes docker-backed context profile volumes through the runtime manager and skips active writers for a later pass
- **Workflow lifecycle** (`workflow_lifecycle.rs`, `workflow/observability.rs`, `workflow/retention.rs`):
  - resolves git-backed workflow versions to immutable snapshots
  - validates new supported package publications as commit-pinned Playwright
    TypeScript with the fixed Node 22/Playwright 1.59 runtime tuple, Draft
    2020-12 schemas, explicit resource requirements, and reviewed regression
    evidence; additive manifest persistence leaves old versions readable with
    `legacy` or `unsupported` compatibility state
  - launches workflow workers with run-scoped automation access through the
    selected direct or broker worker-control path
  - exposes queued/admission state when worker capacity or project workflow-run quotas are exhausted
  - persists run logs, events, outputs, produced files, linked recordings, and correlation metadata
  - reconciles runtime hold/release semantics for paused runs
  - returns structured workflow-source failures with machine-readable `code`, `category`, and `recovery_hint` fields that the admin app can surface directly
- **Workflow endpoints** (`workflow_endpoints/`, `api/workflow_endpoints/`,
  `session_control/*/workflow_endpoints.rs`):
  - keep endpoint identity project-scoped and endpoint keys immutable
  - validate Draft 2020-12 input before runtime creation and output before a
    terminal success can be persisted
  - converge concurrent identical endpoint/caller idempotency reservations on
    one invocation and reject changed normalized requests
  - expose a restricted machine projection with RFC 9457 request failures,
    typed terminal outcomes, side-effect certainty, and authorized artifact
    references; owner-only labels, logs, credentials, and unrelated artifacts
    do not cross this boundary
  - record bounded endpoint operation/outcome metrics without endpoint,
    principal, project, request, URL, or input labels
- **Workflow event delivery** (`workflow_event_delivery/`):
  - persists owner-scoped outbound webhook subscriptions
  - signs lifecycle deliveries and records attempt diagnostics
  - preserves lifecycle ordering across `created`, `running`, `awaiting_input`, `resumed`, terminal states, and retries
  - parses and canonicalizes targets with the URL Standard implementation,
    resolves and classifies every IPv4/IPv6 answer, and revalidates persisted
    destinations before each attempt
  - pins approved DNS answers into a per-delivery `reqwest` client while
    retaining the original host for HTTP Host and TLS certificate verification
  - disables redirects and implicit system proxies; public HTTPS is the default,
    with repeatable exact-origin exceptions for deployment-controlled receivers

### bpane-client

Runs in Chromium desktop. No WASM runtime — pure TypeScript with fzstd for Zstd
decompression.

- **Session lifecycle** (`bpane.ts` and `session/`):
  - `BpaneSession.connect(options)` factory — probes mic/camera support first
  - `accessToken`-based connect path (legacy `token` still accepted for compatibility)
  - ResizeObserver -> 150ms debounce -> ResolutionRequest
  - Canvas pixel dimensions = container pixel dimensions (optional HiDPI scaling)
  - WebTransport connection with cert hash fetching for self-signed certs
  - Channel multiplexing across reliable streams + datagrams
  - Ping/pong heartbeat (5s interval)
  - Resolution lock awareness for viewer clients
  - Feature callbacks: `onConnect`, `onDisconnect`, `onError`,
    `onCapabilitiesChange`, `onResolutionChange`

- **WebGL tile renderer** (`webgl-compositor.ts`):
  - WebGL 2 GPU-accelerated rendering (preferred path)
  - Vertex/fragment shader program for tile rects and solid fills
  - Persistent GPU textures for video frames (zero-copy upload on Chrome)
  - Framebuffer-based scroll blit (GPU copy for ScrollCopy)
  - Software renderer detection (SwiftShader, llvmpipe, Lavapipe)
  - Automatic fallback to Canvas 2D if WebGL 2 unavailable or software-only
  - Diagnostics: renderer name, vendor, backend selection reason

- **Tile compositor** (`tile-compositor.ts`):
  - Processes batched tile commands in frame-sequence order
  - Promise-chain serialization for async decode/draw
  - Epoch-based staleness (ignores completions after grid reset)
  - Dispatches to WebGL renderer or Canvas 2D context
  - Redundant QOI/Zstd detection for scroll batch optimization

- **Tile cache** (`tile-cache.ts`):
  - LRU hashmap: 8,192 entries, 50 MB cap (dual-limit eviction)
  - Stores `ImageBitmap` (Chrome GPU path) or `ImageData` (fallback)
  - Hit/miss/eviction counters for telemetry

- **NAL reassembly** (`nal.ts`):
  - Reassembles fragmented H.264 NALs from datagrams (QUIC MTU ~1200 bytes)
  - Ring-buffer deduplication (128-entry window)
  - VideoTileInfo parsing for partial-screen video compositing

- **Input** (`input-controller.ts` and `input-map.ts`):
  - KeyboardEvent.code -> evdev keycode mapping (comprehensive table)
  - Dead-key composition with 16ms timeout for accent generation
  - macOS-specific remapping: Command -> Ctrl, Option -> Alt/AltGr
  - Synthetic dead-accent generation for macOS backtick/circumflex
  - Scroll normalization with fractional accumulation (60px = 1 step)
  - 16ms mouse move throttle
  - Clipboard sync with FNV-1a echo prevention

- **Audio** (`audio-controller.ts` and `audio-worklet.ts`):
  - Decodes Opus (via WebCodecs AudioDecoder), IMA-ADPCM, raw PCM
  - AudioWorklet playback with ring buffer (1s capacity)
  - Jitter management: 110ms pre-buffer, 200ms overflow drop
  - Microphone capture: `getUserMedia()` -> Opus encode (32 kbps) -> CH_AUDIO_IN

- **Camera** (`camera-controller.ts`):
  - WebCodecs H.264 encode from `getUserMedia()` video
  - Three profiles: 720p/30fps/1.6Mbps, 540p/24fps/950kbps, 360p/18fps/450kbps
  - Adaptive bitrate: monitors `qualityLimitationReason`, downgrades on
    bandwidth/CPU pressure, upgrades after stability window
  - Frame replacement on queue overflow (latest-wins)

- **File transfer** (`file-transfer.ts`):
  - Upload via drag-drop or file picker, 64 KB chunks
  - Download auto-saves via Blob URL
  - Wire format: FileHeader (metadata) -> FileChunk (data) -> FileComplete

- **Session stats** (`session-stats.ts`):
  - Per-channel transfer counters (bytes, frames)
  - Tile command type counters, cache hit rates
  - Scroll health tracking (fallback rate, saved tiles, rolling windows)
  - Video frame decode/drop counts
  - Camera encode telemetry

### mcp-bridge

Optional. Bridges external MCP clients (e.g., Claude Code) to Playwright MCP
running against the Chromium instance inside the host container.

- Compatibility Streamable HTTP server on `/mcp`, recommended session-scoped
  Streamable HTTP on `/sessions/{id}/mcp`, compatibility SSE on `/sse`, and
  session-scoped legacy SSE on `/sessions/{id}/sse`
- Proxies tool calls to @playwright/mcp subprocess (STDIO mode)
- Resolves the local package-installed @playwright/mcp executable instead of
  invoking `npx @playwright/mcp@latest`
- Supervisor-aware: adds configurable delay (default 1500ms) when browser
  viewers are watching (polls gateway status every 2s)
- Lazy registration: only claims MCP ownership on first MCP client connect
- Registers/clears MCP ownership with the gateway so delegated automation can attach without forcing browser clients into viewer mode
- Uses OIDC client-credentials for gateway API access in the local compose stack
- Exposes a compatibility control-session API on `:8931`; local compose protects
  that bridge-local target with an internal bearer token, and browser/admin
  callers mutate it through the authenticated gateway proxy at
  `/api/v1/mcp-bridge/control-session`
- Supports per-connection session routing so external MCP clients can bind to a
  delegated BrowserPane session without mutating one bridge-global target
- `/health` keeps legacy `control_session_*` fields and also reports a
  normalized `managed_sessions` array covering the compatibility control
  session plus session-scoped MCP clients
- Health URL derivation preserves path prefixes when the bridge is mounted
  behind a reverse proxy.
- Resolves the delegated session's runtime CDP endpoint from the gateway session
  resource before binding Playwright MCP
- Graceful shutdown: always releases ownership on SIGINT/SIGTERM

### workflow-worker

On-demand executor launched and supervised by the gateway for workflow runs.

- Downloads the workflow run, pinned source snapshot, and workspace inputs from the gateway
- Mints or adopts session automation access for the run's backing session
- Resolves Vault-backed credential bindings through gateway-owned APIs; project-bound bindings are only consumable by runs in the same project
- Exposes worker runtime helpers to the workflow entrypoint:
  - `credentials.load(...)`
  - `credentials.apply(...)`
  - `credentials.generateTotp(...)`
- Runs the pinned Playwright entrypoint from the materialized source tree
- Streams task/run logs, state transitions, outputs, and produced files back to the gateway
- Applies finite control-plane/OIDC request deadlines and retains a configurable
  tail of entrypoint stdout/stderr instead of buffering unbounded output

### recording-worker

Gateway-supervised passive session recorder.

- Attaches as a `recorder` client to the selected session
- Uses a gateway-issued session connect ticket and a minimal recorder page rather than driving the admin UI
- Captures WebM output from the browser-facing recording surface
- Finalizes recording segments back into gateway-managed artifact storage
- Supports manual session recordings and `recording.mode=always` auto-recording
- Reports completion/failure into the control plane so playback/export reflects real segment state
- Sends the dedicated recording-worker capability only on internal
  completion/failure requests; ordinary owner or session-automation access
  cannot finalize artifacts
- Polls recording state sequentially with a finite control-plane/OIDC request
  deadline; the gateway supervisor drains recorder stdout/stderr into bounded
  per-stream buffers

---

## Local Auth Flow

The default dev stack no longer uses a shared token file.

- `web` serves `/auth-config.json`
- both admin consoles consume `code/web/bpane-admin-auth`; the package delegates
  OIDC discovery, PKCE, authorization-response validation, token grants,
  signature/claim validation, and JWKS rotation to the OpenID-certified
  `oauth4webapi` implementation and owns the validated admin-event access,
  mapping, WebSocket handshake, and reconnect primitives shared by both apps
- BrowserPane's auth adapter owns runtime config, a ten-minute login transaction,
  memory-only token lifetime, admin auth snapshots, redirects, and recovery
- access, ID, and refresh tokens are never written to web storage; only the
  bounded PKCE transaction uses per-tab `sessionStorage`, and page reloads
  recover through a normal provider SSO redirect
- local browser users authenticate against Keycloak on `http://localhost:8091`
- the local demo user is `demo / demo-demo`
- after login, the admin console lists owner-scoped `/api/v1/sessions`, projects, session templates, egress profiles, browser contexts, file workspaces, session-derived recording segments, and the current `/api/v1/identity/access-review`; it lets the user join an existing session, start a new one with optional project, template, network-identity, egress-profile, reusable-context, and capability bindings, create project-owned reusable contexts and file workspaces where needed, inspect and download retained recording artifacts where available, inspect project/admission metadata on live rows and session detail views, inspect the current principal, resource counts, project usage, registered service principals, identity-to-project mappings, unmapped principal signals, and delegated automation principals in the Identity tab, create/edit/disable/re-enable service principals and identity-to-project mappings from that tab, inspect API-backed reusable context references, active writer state, profile storage usage, storage-limit state, and retention expiry, clone or export inactive reusable contexts, import BrowserPane export archives as new reusable contexts, and delete unused contexts in the operations overlay or `/admin/browser-contexts`, then uses the selected session resource's connect metadata
- admin-new's `/api`, `/coverage`, and `/docs` routes load public committed
  contract evidence only; copyable commands contain environment placeholders,
  and the active in-memory owner bearer is neither inserted nor persisted
- docker-backed reusable browser contexts mount a context-scoped Chromium profile volume at the session profile path while keeping uploads, downloads, and session-file mounts in the session-scoped data volume; runtime admission allows only one active writer per reusable context
- browser-context retention cleanup is metadata-driven per context and removes expired reusable profile data only when the runtime manager confirms there is no active writer
- the console then mints a short-lived `session_connect_ticket` through `POST /api/v1/sessions/{id}/access-tokens`
- both admin apps mint a short-lived `admin_event_access_token` through `POST /api/v1/admin/events/access-tokens`, open `/api/v1/admin/events` without query credentials, and authenticate with the scoped token in the first WebSocket message; reconnects mint fresh tokens, while admin-new projects selected-session evidence into a bounded in-memory observability timeline
- connect, automation, and admin-event credentials use purpose-separated v2 HMAC domains derived from the configured root secret; a credential issued for one domain is rejected by the other validators
- admin-created sessions currently request `idle_timeout_sec = 300`, and the gateway stops them automatically once they stay unused or idle for that timeout window
- switching the selected session disconnects the embedded browser from the previous live session before selecting the new one
- `Delegate MCP` calls `POST /api/v1/sessions/{id}/automation-owner` for the local `bpane-mcp-bridge` principal and then assigns that same session to `mcp-bridge` through the gateway-mediated `/api/v1/mcp-bridge/control-session` proxy
- the console shows whether the currently selected session is the exact session delegated to `mcp-bridge` and exposes the recommended `/sessions/{session_id}/mcp` endpoint for external clients
- `mcp-bridge` now resolves the managed session's runtime CDP endpoint from the session resource and lazily binds Playwright MCP on first client connect
- `workflow-worker` uses OIDC client credentials in local compose for gateway API bootstrap and then switches to run-scoped automation access
- the resulting access token is sent to `bpane-gateway` as:
  - HTTP API bearer token for authenticated control calls
- the browser transport then uses the minted ticket as:
  - WebTransport query param: `session_ticket=...`
- gateway rejection diagnostics remove query strings and control characters before logging WebTransport request paths
- `bpane-gateway` resolves that ticket back to the delegated or owner-visible `session_id` before admitting the transport
- `mcp-bridge` obtains its own bearer token with client credentials
- the versioned session API is also bearer-protected and owner-scoped
- the current session resource connect contract advertises `auth_type: session_connect_ticket`; `compatibility_mode` reflects the selected runtime backend (`legacy_single_runtime` for `static_single` / `docker_single`, `session_runtime_pool` for `docker_pool` / `broker_pool`)
- the default compose stack runs the `docker_pool` runtime backend for local multi-session testing
- `docker_single` keeps the old single-runtime compatibility behavior with start/stop-on-idle worker lifecycle
- `docker_pool` enables multiple runtime-backed sessions, and legacy global routes like `/api/session/status` are intentionally not available there
- `broker_pool` has the same session-runtime compatibility contract while
  isolating browser, worker, and storage operations behind the typed broker; it
  is the production-like Docker-host topology used by the bounded single-node
  profile and gives the gateway no Docker endpoint or Docker-control network
  access
- `mcp-bridge` has an optional session-control bootstrap (`BPANE_SESSION_ID` /
  `BPANE_SESSION_BOOTSTRAP_MODE`), compatibility delegated-session assignment
  through its bridge-local `/control-session` API, and per-connection session
  routing through `/sessions/{session_id}/mcp`; in local compose the mutable
  bridge-local control target is bearer-protected and fronted by the gateway
  proxy
- for external clients, `/sessions/{session_id}/mcp` and
  `/sessions/{session_id}/sse` are the preferred MCP connection surfaces
  because the BrowserPane session binding is immutable for that connection;
  `/control-session` remains a compatibility bridge-global target
- the local smoke path for this model now lives in `code/web/bpane-client/scripts/run-multi-session-smoke.mjs` and verifies:
  - two parallel pool-mode browser sessions
  - viewer join on an existing session
  - MCP delegation and bridge runtime switching
  - explicit per-session MCP clients route actions to their selected runtimes
  - clean teardown back to zero active runtime assignments

The default imported local realm contains:

- browser client: `bpane-web`
- gateway audience client: `bpane-gateway`
- service-account client: `bpane-mcp-bridge`
- fake-BPM service-account client: `bpane-fake-bpm` (local conformance only)
- example user: `demo / demo-demo`

### Workflow Control Plane

The workflow layer sits on top of the owner-scoped session APIs.

- workflow definitions are durable owner-scoped resources with immutable versions
- workflow versions can pin git sources by repository, ref, resolved commit, and entrypoint
- workflow runs materialize a source snapshot archive before execution
- run creation supports upstream correlation via `source_system`, `source_reference`, and idempotent `client_request_id`
- workflow runs inherit the project from their bound session unless `project_id`
  is supplied explicitly; project-scoped dispatch enforces active workflow-run
  quotas with visible queued admission metadata
- project-scoped session creation persists visible `queued` session resources
  when `max_active_sessions` is exhausted; queued sessions carry stable
  project-admission metadata plus queue position/age/blocker details, can be
  cancelled before admission, and are promoted to `ready` when capacity opens
- workflow-created sessions pass through the same project template/egress
  policy binding checks as direct session creates before runtime launch
- project retained-storage usage includes workflow produced files, completed
  recording artifacts, uploaded/downloaded session files linked through the
  project session or run, and files retained in project-owned file workspaces;
  workflow outputs stored in a workspace owned by the same project are counted
  once through the workspace. Reusable-context profile bytes remain governed by
  per-context storage limits rather than project retained-storage quotas.
- project usage also reports total session creations, live-plus-finalized
  browser runtime milliseconds, and sanitized egress receive/transmit byte
  counters; optional budgets emit usage alerts at 80% and 100%, and project
  policy can opt into blocking new session creation once `max_session_creations`,
  the rolling `max_session_creations_per_window` budget, or
  `max_runtime_usage_ms` is exhausted; existing sessions are not stopped by
  runtime-budget admission, metadata-only egress-byte budgets remain advisory,
  and proxy-side observers remain responsible for URL/status/timing logs and
  future authoritative traffic totals
- run resources expose `admission`, `intervention`, and `runtime` subresources so external systems can reason about backpressure, operator handoff, and resume mode
- runs can bind reusable file workspace inputs, Vault-backed credential bindings, and approved extensions; project-bound credential bindings are rejected when a run belongs to another project
- the current execution model is Playwright-first, but the control-plane contract is executor-oriented rather than CDP-specific
- the gateway persists run logs, events, outputs, produced files, linked recordings, and retention metadata
- owner actions now include durable `submit-input`, `resume`, `reject`, and `cancel` transitions on workflow runs
- workflow lifecycle subscriptions provide signed outbound delivery plus persisted delivery diagnostics for external systems
- project Workflow Endpoints expose one approved immutable version through a
  stable asynchronous invoke/status/cancel contract. Machine access requires
  an active external-OIDC service principal, project membership, a matching
  narrow endpoint grant, and the operation scope; it grants no workflow edit,
  session, credential, or project-catalog authority.
- endpoint invocation validates input before runtime creation, validates output
  before success, scopes idempotency to endpoint/caller, and retains typed
  outcome, timeout/cancellation, side-effect certainty, and authorized artifact
  evidence. Challenges are terminal `external_intervention_required`; no
  BrowserPane Human Handoff resource is created.
- canonical local workflow CLI commands use `./scripts/bpane workflow` and
  exercise the same v1 HTTP routes as the browser UI; the package-level
  `workflow-cli.mjs` entrypoint is a temporary compatibility wrapper around the
  same implementation
- workflow source listing and snapshot materialization enforce configurable file
  count and byte limits before workflow workers receive source archives
- workflow source resolution and materialization errors are structured with a
  machine-readable code/category plus recovery hint so operators can distinguish
  invalid sources, ref resolution failures, repository access failures, snapshot
  failures, and local infrastructure/tooling problems

### Operator CLI

The supported local operator CLI lives in
`code/web/bpane-client/scripts/bpane-cli.mjs`, is exposed as the package binary
`bpane`, and has a repo-level wrapper at `scripts/bpane`. The contract-family
support boundary and local decision path are maintained in
`docs/OPERATOR_CLI_AND_LOCAL_DIAGNOSTICS.md`.

- Commands cover profile inspection/init, identity me/access-review, service
  principals, identity mappings, projects, egress profiles, reusable browser
  contexts, session templates, sessions, and MCP delegation. File-workspace
  commands cover workspace create/list/get and exact-byte file
  list/upload/download/delete. Extension commands cover definition creation,
  version publication, inspection, and enable/disable transitions. Credential
  bindings expose sanitized create/list/get metadata, while workflow event
  subscriptions expose create/list/get/delivery diagnostics/delete. These
  commands share the same profile, auth, JSON, secret-redaction, and stable
  error contract; resolved credentials stay worker-only. Egress-profile
  create/update commands can attach a proxy-auth credential binding with
  `--proxy-credential-binding-id`.
- Recording playback exports read retained segment artifacts asynchronously and
  move CPU-bound ZIP assembly onto Tokio's blocking pool so large exports do not
  monopolize asynchronous request threads.
- Session evidence commands expose read-only file and file-binding
  list/get/download operations plus recording segment inspection/download and
  session playback metadata, manifest, and zip export. Binary downloads require
  explicit output paths and preserve exact response bytes. Binding mutations,
  recording policy changes, recorder lifecycle transitions, and worker
  completion/failure routes remain outside the owner CLI.
- `deploy/examples/egress-observer` provides local Squid forward-proxy
  examples for metadata-only access-log observation, session/container IP
  correlation, authenticated proxy validation, and sanitized egress-usage
  reporting, plus a mitmproxy TLS-intercept fixture for local inspection checks
  with an explicit custom CA and sensitive-log sink. On localhost, the admin app
  auto-creates owner-scoped local presets for the unauthenticated proxy and
  TLS-intercept variants.
- MCP commands cover health, authorize, revoke, set-default, clear-default,
  doctor, preflight, and repair.
- `mcp repair` applies missing automation delegation and bridge default-session
  selection only after the target session is visible to the current owner token,
  then reruns strict diagnostics.
- CLI profile writes enforce `0600` file permissions. Access tokens are only
  persisted when `profile init --save-token` is used.
- All successful responses and structured errors are JSON, with stable exit
  codes for usage, auth, API, and unexpected failures.
- `code/web/bpane-client/scripts/run-bpane-cli-smoke.mjs` logs in through the
  admin app and integration-smokes profile, identity, project, file-workspace
  binary transfer, session, MCP, and cleanup paths against local Compose.

### Wire Protocol (`bpane-protocol` plus the TypeScript client codec)

The Rust crate defines typed message and binary-frame behavior for native
services and supports `no_std` with `alloc`. The browser client implements the
corresponding codec in TypeScript; it does not consume a Rust/WASM build of the
crate. [The BrowserPane v1 wire contract](docs/REMOTE_PROTOCOL_V1.md) is the
normative language-neutral definition of framing, current messages, numeric
registries, limits, negotiation, failure, and legacy compatibility rules. Rust
and TypeScript now expose separate bounded `ClientHello`, `ServerSelection`,
and `ProtocolReject` codecs plus pure highest-common selection. Their shared
schema-v2 corpus retains 15 current seeds and adds 41 exact negotiation frames
and 10 selection cases. After authentication and visibility checks, the gateway
opens the reliable stream and requires selected v1 or the explicit checked
legacy profile before runtime resolution, hub membership, ownership, resize, or
forwarding. Browser enforcement, fuzzing, and real gateway/client compatibility
qualification remain sequenced under issue #175. See ADR 0003.

**Frame envelope:**
```
+-------------+--------------+---------------------+
| channel: u8 | length: u32  | payload: [u8; length]|
+-------------+--------------+---------------------+
```
All integers little-endian. Max payload 16 MiB. No JSON, no protobuf, no serde.

**11 channels:**

| ID | Channel | Transport | Direction | Purpose |
|----|---------|-----------|-----------|---------|
| 0x01 | Video | Datagram / stream | S->C | H.264 delta fragments / reliable keyframe fragments |
| 0x02 | AudioOut | Stream | S->C | Desktop audio (Opus/ADPCM/PCM) |
| 0x03 | AudioIn | Stream | C->S | Microphone (Opus) |
| 0x04 | VideoIn | Stream | C->S | Webcam (H.264) |
| 0x05 | Input | Stream | C->S | Mouse, keyboard, scroll |
| 0x06 | Cursor | Stream | S->C | Shape + position |
| 0x07 | Clipboard | Stream | Bidi | Text sync |
| 0x08 | FileUp | Stream | C->S | Upload chunks |
| 0x09 | FileDown | Stream | S->C | Download chunks |
| 0x0A | Control | Stream | Bidi | Resize, ping, session, bitrate hints |
| 0x0B | Tiles | Stream | Bidi | Tile rendering commands and client cache misses |

**Current runtime control message types (10 variants):**
ResolutionRequest, ResolutionAck, SessionReady, Ping, Pong,
KeyboardLayoutInfo, BitrateHint, ResolutionLocked, ClientAccessState, ViewerVisibility. The
v1 negotiation codec additionally implements ClientHello, ServerSelection, and
ProtocolReject on the control channel. The gateway consumes these messages and
never forwards them to the host; browser-side state integration remains #266.

**Tile message types (15 variants):**
GridConfig, CacheHit, CacheMiss, Fill, Qoi, Zstd, VideoRegion, BatchEnd,
ScrollCopy, GridOffset, TileDrawMode, ScrollStats, GpuBegin, GpuAck, Group.

The [Hermes import](docs/HERMES_BROWSER_IMPORT_PLAN.md) adds bounded concurrent
admission and independent egress lanes. Optional urgent streams carry audio and
cursor frames with fallback to the main stream. Optional compressed groups are
expanded before capability filtering for viewers that did not offer them.
Visibility is tracked per viewer; opt-in picture pausing stops CPU capture only
when no connected viewer wants the picture. The aggregate loopback presence API
is not an owner-scoped resource. GPU lease codecs are present, but the separate
native GPU worker is not shipped or enabled by BrowserPane deployment profiles.

**Video fragment format:**
```
nal_id(u32) + fragment_seq(u16) + fragment_total(u16) + is_keyframe(u8)
+ pts_us(u64) + data_len(u32) + data + [flags(u8) + tile_info(12 bytes)]
```

Delta fragments carry that payload directly in WebTransport datagrams.
Keyframe fragments carry it inside reliable Video-channel envelopes. The
gateway normalizes host `SessionReady.version` to selected v1 and bounds frames
to negotiated capabilities while retaining host compatibility. The checked
current browser still uses explicit legacy mode until #266; fuzz and final
rolling qualification remain #267-#268.

---

## Data Flow

### Static Content (text, UI)
```
XDamage event
  -> SHM GetImage (damaged tiles only)
  -> xxHash3 per tile
  -> hash unchanged? -> skip (zero bytes)
  -> hash seen before at different position? -> CacheHit (13 bytes)
  -> solid color? -> Fill (9 bytes)
  -> encode Qoi/Zstd -> Qoi/Zstd message (1-10 KB)
  -> BatchEnd (frame sequence number)
```

### Scroll
```
Scroll input event
  -> CDP scroll position delta (or tile hash column comparison)
  -> ScrollCopy(dx, dy, region bounds)
  -> GridOffset(offset_x, offset_y)
  -> encode only newly exposed edge tiles
```

### Video Content
```
CDP detects <video> element bounds
  -> SetRegion narrows FFmpeg x11grab to video area
  -> H.264 encode (only the video rectangle)
  -> NAL fragment -> VideoDatagram with VideoTileInfo
  -> client composites at video region bounds over tile layer
```

### Input (browser -> host)
```
KeyboardEvent.code -> evdev keycode + modifiers
  -> InputMessage::KeyEvent (or KeyEventEx with key_char for Unicode)
  -> reliable stream -> gateway -> Unix socket -> XTest injection
  -> (KeyEventEx with codepoint -> CDP InsertText for layout passthrough)
```

### Audio (host -> browser)
```
Desktop app -> PipeWire null sink (bpane-desktop)
  -> FFmpeg captures monitor source
  -> Encode: S16LE -> Opus (default) or IMA-ADPCM
  -> Codec-tagged frame [WRA1 magic + codec byte + payload]
  -> CH_AUDIO_OUT stream -> gateway -> browser
  -> AudioDecoder (Opus) or JS decode (ADPCM)
  -> AudioWorklet ring buffer -> speakers
```

### Camera (browser -> host)
```
getUserMedia() -> canvas draw -> VideoFrame
  -> VideoEncoder (H.264 baseline, adaptive profile)
  -> CH_VIDEO_IN stream -> gateway -> Unix socket
  -> FFmpeg H.264 -> v4l2loopback virtual camera
  -> Chromium getUserMedia() sees webcam
```

---

## Rendering Pipeline (Client)

The client uses a two-layer compositing model:

```
+-------------------------------------------+
|          Cursor overlay canvas             |  (top, separate z-index)
+-------------------------------------------+
|   Video texture   |                        |  (WebGL persistent texture,
|   (H.264 decode)  |    Tile layer          |   composited over tiles every
|                    |    (QOI/Zstd/Fill/     |   rAF frame)
|                    |     CacheHit draws)    |
+-------------------------------------------+
```

**Display loop** (requestAnimationFrame):
1. If pending VideoFrame -> upload to GPU texture (WebGL) or draw to buffer (Canvas 2D)
2. Composite video over tiles at video region bounds
3. Only render if `displayDirty` flag set (tile batch arrived or video frame decoded)

**WebGL path (preferred):**
- `fillRect()` — uniform color, no texture bind
- `drawTile()` — texture upload from ImageBitmap/ImageData
- `uploadVideoFrame()` — zero-copy VideoFrame -> GPU texture on Chrome
- `scrollCopy()` — FBO blit: read from scroll texture, write shifted to canvas

**Canvas 2D path (fallback):**
- `drawImage()` / `fillRect()` for tiles
- Scratch canvas for scroll copy operations
- Used when WebGL 2 unavailable or only software renderer detected

---

## What We Understood From Adjacent Systems

The notes below are directional takeaways from studying classic VNC/RFB stacks,
noVNC, Apache Guacamole, and Kasm/KasmVNC. They are not formal benchmarks and
should not be read as exhaustive claims about those projects.

### Compared With Classic VNC / RFB

| Aspect | Classic VNC / RFB | BrowserPane |
|--------|--------------------|-------------|
| Transport | TCP | QUIC via WebTransport |
| Update model | Framebuffer updates using standard encodings like Raw, CopyRect, Hextile, and ZRLE, plus many implementation-specific extensions | Explicit multi-channel protocol with tiles, ROI video, audio, clipboard, and file transfer |
| Resize | Standard `DesktopSize` plus common extensions such as `ExtendedDesktopSize` depending on implementation | Built-in `ResolutionRequest` / `ResolutionAck`, container-driven sizing |
| Browser client story | Usually via a web client such as noVNC, typically over WebSocket | Browser-native client designed around WebTransport, WebCodecs, and WebGL 2 |

### Where BrowserPane Seems Strong

**Embed-first sizing.** BrowserPane is designed around the idea that a remote
desktop should behave like a web component. Container-driven sizing is central
to the protocol instead of an afterthought.

**Mixed-content rendering.** BrowserPane treats text/UI, scroll movement, and
video as different classes of content. The tile/cache pipeline plus targeted
video overlay can reduce redundant work on UI-heavy pages.

**Transport separation.** QUIC/WebTransport lets this design separate reliable
state from lossy media, which is a better fit for a browser-native client than
a single ordered TCP stream.

**Built for supervised interaction.** Clipboard, file transfer, mic, camera,
and MCP-driven supervision are first-class parts of this codebase rather than
external add-ons.

### Where Mature VNC-Style Systems Still Win

**Maturity and ecosystem.** RFB-based systems have decades of operational
history, multiple mature server/client implementations, and far broader field
testing.

**Compatibility.** Traditional VNC-style stacks run across more operating
systems, more deployment shapes, and more browsers today than BrowserPane.

**Operational simplicity.** A minimal VNC stack can be simpler to deploy and
debug than BrowserPane's host + gateway + browser client + optional MCP bridge.

**Less bespoke logic.** BrowserPane's tile pipeline, scroll reuse, CDP
integration, and browser media plumbing are powerful, but they also introduce
more custom code and therefore more surface area for bugs.

---

## Honest Assessment

### What Works Well

- **Tile deduplication is effective.** On static or slowly-changing content
  (dashboards, documents, IDEs), bandwidth usage is dramatically lower than
  full-frame encoding. CacheHit at 13 bytes vs re-encoding an unchanged tile
  at 2-8 KB is a real win.

- **Scroll detection is clever.** Hash-column comparison for displacement
  detection is fast and avoids the complexity of optical flow. It works
  reliably for the common case (vertical page scroll) and degrades gracefully
  to full re-encode when it can't find a match.

- **Container-driven sizing is the right call.** Embedding a remote desktop
  as a responsive web component (not a fixed-size viewer) is a genuine UX
  improvement over VNC/RDP viewers.

- **WebTransport is a strong fit for this architecture.** Independent streams,
  datagram support for lossy video, and built-in TLS line up well with the way
  BrowserPane separates state, media, and control.

- **The MCP supervision model is distinctive.** Allowing an AI agent to control
  the desktop via Playwright while a human watches through the same session is
  a meaningful differentiator for this codebase.

- **WebGL 2 rendering.** GPU-accelerated tile compositing with persistent video
  textures and framebuffer scroll blits reduces client CPU usage and enables
  smooth 60fps compositing.

- **Opus audio.** Full Opus codec support (64 kbps CBR) provides good quality
  desktop audio at low bandwidth. Silence gating eliminates idle audio traffic.

- **Camera/microphone bidirectional media.** H.264 camera ingress via WebCodecs
  with adaptive bitrate profiles and Opus microphone capture make BrowserPane a
  bidirectional media channel, not just a screen viewer.

### What Needs Work

- **Idle CPU is acceptable but not great.** At ~5-6% idle with the current
  optimizations (down from ~50%), it's usable but not invisible. The main
  cost is Chromium's software rendering (SwiftShader) and XDamage-driven
  tile capture. A GPU-accelerated environment would change the picture
  significantly.

- **Single-browser, single-OS.** Chromium-only in practice today and Linux-only
  on the host side limits the addressable market. The underlying web standards
  are broader now, but this project does not target Firefox or Safari for
  production.

- **No hardware encode path yet.** The H.264 pipeline uses libx264 (CPU).
  VAAPI hardware encoding is specced but not implemented. For video-heavy
  workloads in production, this matters.

- **Production operations are still limited.** The gateway now has a durable
  owner-scoped control plane, project-scoped active-session admission,
  project-scoped workflow-run admission and retained-storage quotas across
  workflow outputs, recordings, session files, and project-owned workspace
  files, warning-first project usage budgets plus opt-in session-creation budget
  blocking,
  docker-backed runtime assignments, and profile-backed reconnect/release
  semantics. It is still not an HA production control plane: hard cross-resource
  project quotas, proxy-side egress usage ingestion, backup/restore,
  zero-downtime upgrades, multi-node runtime scheduling, and full enterprise
  governance remain future work.

- **No end-to-end testing of the visual pipeline.** The protocol has unit tests
  and integration tests for framing. The tile compositor has unit tests. But
  there's no automated test that captures a known screen, sends it through the
  full pipeline, and verifies the client rendered it correctly. Visual
  correctness is currently validated manually.

### What We Took Away From noVNC, Guacamole, and Kasm/KasmVNC

- **noVNC** prioritizes compatibility and reuse of existing VNC infrastructure.
  It fits well when the goal is "make a VNC session available in the browser"
  with minimal invention.

- **Apache Guacamole** prioritizes broad protocol coverage and deployability.
  It is a mature HTML5 remote-access gateway with a wider compatibility story
  than BrowserPane.

- **Kasm/KasmVNC** already pushes beyond classic VNC assumptions. It uses more
  modern browser-side technology than a plain "Canvas over WebSocket" mental
  model suggests, and it should not be caricatured as a basic legacy VNC stack.

- **BrowserPane** is narrower and more opinionated. The interesting part is not
  "remote desktop in a browser" by itself, but the combination of embed-first
  sizing, tile-first rendering, targeted video, and supervised human/AI control.

BrowserPane occupies a niche: embeddable remote browser surfaces for controlled
Linux container sessions, especially when human supervision and AI-driven
operation need to coexist.

That means the project is not trying to win on breadth. It is trying to be very
good at one specific shape of problem. For general remote desktop needs, mature
VNC-style systems or Kasm are still the more pragmatic default today.
