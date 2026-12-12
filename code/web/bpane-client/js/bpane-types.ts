export type RenderBackendPreference = 'auto' | 'canvas2d' | 'webgl2';
export type SessionClientRole = 'interactive' | 'recorder';
export type SessionResizeSourcePreference = 'canvas' | 'container';
export type SessionResizeAlignmentPreference = number | { width: number; height: number };
export interface SessionCaptureSize { width: number; height: number; }
export interface SessionDisplayState {
  /** Effective capture pixels per preferred local CSS pixel; not remote Chrome UI DPI. */
  captureScale: number;
  resolutionLocked: boolean;
  /** Last acknowledged/locked physical capture dimensions; initial canvas size before acknowledgement. */
  width: number;
  height: number;
}

export interface BpaneOptions {
  container: HTMLElement;
  gatewayUrl: string;
  /** OIDC/JWT access token for the gateway session. */
  accessToken?: string;
  /** Short-lived session-scoped connect ticket minted from the control plane. */
  connectTicket?: string;
  /** Legacy dev-token compatibility path. Prefer `accessToken`. */
  token?: string;
  /** Optional browser client role for gateway policy decisions. */
  clientRole?: SessionClientRole;
  hiDpi?: boolean;
  /** Explicit density from 1 through 3. Overrides hiDpi; does not change remote Chrome UI DPI. */
  captureScale?: number;
  /** Exact physical capture size (positive uint16 dimensions), independent of CSS fit/density.
   * Caller owns the aspect-correct canvas container layout and host-specific size limits/alignment. */
  captureSize?: SessionCaptureSize;
  audio?: boolean;
  microphone?: boolean;
  camera?: boolean;
  clipboard?: boolean;
  fileTransfer?: boolean;
  /** URL to fetch TLS cert SHA-256 hash (base64) for self-signed certs */
  certHashUrl?: string;
  /** Diagnostic backend override. Defaults to 'auto'. */
  renderBackend?: RenderBackendPreference;
  /** Resize measurement source. Defaults to rendered canvas sizing for embedded clients. */
  resizeSource?: SessionResizeSourcePreference;
  /** Physical-pixel alignment for container-driven resize. Defaults to 1;
   * use 2 for even capture or { width: 8, height: 2 } for X11/CVT + H.264.
   * This does not impose host-specific minimum/maximum capture sizes.
   * Canvas-driven sizing and
   * authoritative resolution locks are unchanged. */
  resizeAlignment?: SessionResizeAlignmentPreference;
  /** Diagnostic switch. Disable retained scroll-copy reuse and rely on repair tiles only. */
  scrollCopy?: boolean;
  /** Tell the gateway when this page is hidden or shown again. Defaults to true.
   * A gateway with its hidden-viewer pause on then sends no picture while the
   * page is hidden and a full refresh when it is shown; sound and input stay.
   * Any other gateway only counts the viewer as not present. */
  announceVisibility?: boolean;
  onConnect?: () => void;
  onDisconnect?: (reason: string) => void;
  onError?: (error: Error) => void;
  onCapabilitiesChange?: (capabilities: SessionCapabilities) => void;
  onResolutionChange?: (width: number, height: number) => void;
  onDisplayStateChange?: (state: SessionDisplayState) => void;
}

export interface SessionCapabilities {
  audio: boolean;
  microphone: boolean;
  camera: boolean;
  fileTransfer: boolean;
  keyboardLayout: boolean;
}

export interface SessionRecordingOptions {
  frameRate?: number;
  mimeType?: string;
  videoBitsPerSecond?: number;
  audioBitsPerSecond?: number;
}
