#!/bin/bash
set -e

normalize_path() {
  python3 - "$1" <<'PY'
import sys
from pathlib import Path

print(Path(sys.argv[1]).resolve(strict=False))
PY
}

path_is_within() {
  local child="$1"
  local root="$2"
  case "$child" in
    "$root"|"$root"/*) return 0 ;;
    *) return 1 ;;
  esac
}

validate_session_data_path() {
  local name="$1"
  local value="$2"
  local root="$3"
  local normalized
  normalized="$(normalize_path "$value")"
  if ! path_is_within "$normalized" "$root"; then
    echo "invalid ${name}: ${value} escapes BPANE_SESSION_DATA_DIR=${root}" >&2
    exit 64
  fi
}

validate_browser_local_file_policy() {
  local policy_file="$1"
  BPANE_CHROMIUM_POLICY_FILE="$policy_file" python3 - <<'PY'
import json
import os
import sys
from pathlib import Path

policy_path = Path(os.environ["BPANE_CHROMIUM_POLICY_FILE"])
try:
    policy = json.loads(policy_path.read_text())
except FileNotFoundError:
    print(f"missing Chromium managed policy file: {policy_path}", file=sys.stderr)
    sys.exit(64)
except json.JSONDecodeError as error:
    print(f"invalid Chromium managed policy JSON {policy_path}: {error}", file=sys.stderr)
    sys.exit(64)

url_blocklist = policy.get("URLBlocklist")
blocks_file_urls = (
    isinstance(url_blocklist, list)
    and ("file://*" in url_blocklist or "file:///*" in url_blocklist)
)
blocks_file_system_read = policy.get("DefaultFileSystemReadGuardSetting") == 2
blocks_file_system_write = policy.get("DefaultFileSystemWriteGuardSetting") == 2
mode = (
    "deny_all"
    if blocks_file_urls and blocks_file_system_read and blocks_file_system_write
    else "custom_or_incomplete"
)

print(
    "Browser local file access policy: "
    f"mode={mode} "
    f"file_url_navigation={'blocked' if blocks_file_urls else 'not_blocked'} "
    f"file_system_read={'blocked' if blocks_file_system_read else 'not_blocked'} "
    f"file_system_write={'blocked' if blocks_file_system_write else 'not_blocked'} "
    f"policy_file={policy_path}",
    file=sys.stderr,
)

if mode != "deny_all":
    sys.exit(64)
PY
}

# Create a dedicated Chromium profile and transfer roots for the current
# BrowserPane session. Docker-backed runtimes provide BPANE_SESSION_DATA_DIR and
# must keep browser data below that root; static_single remains a legacy path.
BPANE_SESSION_ID="${BPANE_SESSION_ID:-static-default}"
BPANE_PROFILE_ROOT="${BPANE_PROFILE_ROOT:-/home/bpane/.bpane-chromium-sessions}"
SESSION_STATE_DIR="${BPANE_PROFILE_ROOT%/}/${BPANE_SESSION_ID}"
PROFILE_DIR="${BPANE_PROFILE_DIR:-${SESSION_STATE_DIR}/chromium}"
BPANE_UPLOAD_DIR="${BPANE_UPLOAD_DIR:-${SESSION_STATE_DIR}/uploads}"
BPANE_DOWNLOAD_DIR="${BPANE_DOWNLOAD_DIR:-${SESSION_STATE_DIR}/downloads}"
BPANE_CHROMIUM_POLICY_FILE="${BPANE_CHROMIUM_POLICY_FILE:-/etc/chromium/policies/managed/bpane.json}"

if [ "${BPANE_VALIDATE_BROWSER_POLICY_ONLY:-0}" = "1" ]; then
  validate_browser_local_file_policy "$BPANE_CHROMIUM_POLICY_FILE"
  exit 0
fi

if [ -n "${BPANE_SESSION_DATA_DIR:-}" ]; then
  BPANE_SESSION_DATA_DIR="$(normalize_path "$BPANE_SESSION_DATA_DIR")"
  if [ "$BPANE_SESSION_DATA_DIR" = "/" ]; then
    echo "invalid BPANE_SESSION_DATA_DIR: refusing to use / as the session data root" >&2
    exit 64
  fi
  validate_session_data_path "BPANE_PROFILE_DIR" "$PROFILE_DIR" "$BPANE_SESSION_DATA_DIR"
  validate_session_data_path "BPANE_UPLOAD_DIR" "$BPANE_UPLOAD_DIR" "$BPANE_SESSION_DATA_DIR"
  validate_session_data_path "BPANE_DOWNLOAD_DIR" "$BPANE_DOWNLOAD_DIR" "$BPANE_SESSION_DATA_DIR"
  if [ -n "${BPANE_CHROMIUM_TRUSTED_CA_BUNDLE:-}" ]; then
    validate_session_data_path "BPANE_CHROMIUM_TRUSTED_CA_BUNDLE" "$BPANE_CHROMIUM_TRUSTED_CA_BUNDLE" "$BPANE_SESSION_DATA_DIR"
  fi
  if [ -n "${BPANE_CHROMIUM_PROXY_AUTH_FILE:-}" ]; then
    validate_session_data_path "BPANE_CHROMIUM_PROXY_AUTH_FILE" "$BPANE_CHROMIUM_PROXY_AUTH_FILE" "$BPANE_SESSION_DATA_DIR"
  fi
  export BPANE_SESSION_DATA_DIR
fi
export BPANE_SESSION_ID BPANE_PROFILE_ROOT PROFILE_DIR BPANE_UPLOAD_DIR BPANE_DOWNLOAD_DIR

if [ "${BPANE_VALIDATE_RUNTIME_PATHS_ONLY:-0}" = "1" ]; then
  exit 0
fi

validate_browser_local_file_policy "$BPANE_CHROMIUM_POLICY_FILE"

# The display number is 99 unless the supervisor names another one, so that a
# server this script owns never takes the socket path of an external display.
BPANE_X11_DISPLAY="${BPANE_X11_DISPLAY:-99}"
case "$BPANE_X11_DISPLAY" in
  ''|*[!0-9]*|????*) echo 'BPANE_X11_DISPLAY must be a display number from 0 to 999' >&2; exit 64 ;;
esac
export DISPLAY=":${BPANE_X11_DISPLAY}"
case "${BPANE_X11_BACKEND:-dummy}" in
  dummy)
    # Only this backend owns these locks and the Xorg process.
    rm -f "/tmp/.X${BPANE_X11_DISPLAY}-lock" "/tmp/.X11-unix/X${BPANE_X11_DISPLAY}"
    Xorg "$DISPLAY" -noreset -config /etc/X11/xorg-dummy.conf -nocursor 2>/dev/null &
    sleep 1
    xrandr --newmode "1280x720_60.00" 74.48 1280 1344 1472 1664 720 723 728 748 -hsync +vsync 2>/dev/null || true
    xrandr --addmode DUMMY0 "1280x720_60.00" 2>/dev/null || true
    xrandr --output DUMMY0 --mode "1280x720_60.00" 2>/dev/null || true
    ;;
  gpu-dummy)
    # The dedicated GPU display sidecar owns its socket, lock and lifetime.
    # Never remove those files or launch a second server on its display.
    ready=0
    for attempt in $(seq 1 150); do
      if xdpyinfo -queryExtensions 2>/dev/null | grep -q 'DRI3'; then ready=1; break; fi
      sleep 0.2
    done
    [ "$ready" = 1 ] || { echo 'GPU X11 display is unavailable or lacks DRI3' >&2; exit 1; }
    ;;
  *) echo 'BPANE_X11_BACKEND must be dummy or gpu-dummy' >&2; exit 64 ;;
esac
# Apply DPI scaling for larger UI (Chromium chrome + web content)
BPANE_DPI=${BPANE_DPI:-144}
xrandr --dpi "$BPANE_DPI" 2>/dev/null || true

# Generate a locked-down Openbox config for the embedded Chromium window.
write_openbox_config() {
  mkdir -p /home/bpane/.config/openbox
  cat > /home/bpane/.config/openbox/rc.xml <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<openbox_config xmlns="http://openbox.org/3.4/rc">
  <theme>
    <name>Clearlooks</name>
    <!-- Keep the frame/titlebar, but remove iconify/maximize/close buttons. -->
    <titleLayout>NL</titleLayout>
    <keepBorder>yes</keepBorder>
    <animateIconify>no</animateIconify>
    <font place="ActiveWindow"><name>sans</name><size>8</size><weight>bold</weight><slant>normal</slant></font>
    <font place="InactiveWindow"><name>sans</name><size>8</size><weight>bold</weight><slant>normal</slant></font>
    <font place="MenuHeader"><name>sans</name><size>9</size><weight>normal</weight><slant>normal</slant></font>
    <font place="MenuItem"><name>sans</name><size>9</size><weight>normal</weight><slant>normal</slant></font>
    <font place="ActiveOnScreenDisplay"><name>sans</name><size>9</size><weight>bold</weight><slant>normal</slant></font>
    <font place="InactiveOnScreenDisplay"><name>sans</name><size>9</size><weight>bold</weight><slant>normal</slant></font>
  </theme>
  <keyboard>
    <!-- Intentionally omit all keybinds so Openbox cannot close, iconify,
         move, resize, or open the client/root window menus. -->
    <chainQuitKey>C-g</chainQuitKey>
    <rebindOnMappingNotify>yes</rebindOnMappingNotify>
  </keyboard>
  <mouse>
    <!-- Keep core timing config, but omit all contexts to disable Alt-drag
         move/resize and desktop/client menu bindings. -->
    <dragThreshold>8</dragThreshold>
    <doubleClickTime>200</doubleClickTime>
    <screenEdgeWarpTime>0</screenEdgeWarpTime>
  </mouse>
  <applications>
    <!-- Match common Chromium browser windows, hide the WM frame, and pin only
         top-level normal windows maximized. Native dialogs share Chromium's
         WM_CLASS, but must keep their requested dialog size. -->
    <application class="Chromium" type="normal">
      <decor>no</decor>
      <maximized>yes</maximized>
    </application>
    <application class="chromium" type="normal">
      <decor>no</decor>
      <maximized>yes</maximized>
    </application>
    <application class="chromium-browser" type="normal">
      <decor>no</decor>
      <maximized>yes</maximized>
    </application>
    <application type="dialog">
      <decor>no</decor>
      <maximized>no</maximized>
      <position force="yes">
        <x>center</x>
        <y>center</y>
      </position>
    </application>
    <application role="GtkFileChooserDialog" type="dialog">
      <decor>no</decor>
      <maximized>yes</maximized>
    </application>
    <application type="utility">
      <decor>no</decor>
      <maximized>no</maximized>
      <position force="yes">
        <x>center</x>
        <y>center</y>
      </position>
    </application>
  </applications>
</openbox_config>
EOF
}

# Start openbox window manager
write_openbox_config
openbox &
sleep 0.5
openbox --reconfigure

# GTK scale factors for native dialogs and Chromium chrome.
export GDK_SCALE=${GDK_SCALE:-2}
export GDK_DPI_SCALE=${GDK_DPI_SCALE:-0.8}

# Chromium on Linux reads caret blink behavior from GTK settings.
# Disable blinking to avoid periodic damage on otherwise static pages.
for gtk_dir in /home/bpane/.config/gtk-3.0 /home/bpane/.config/gtk-4.0; do
  mkdir -p "$gtk_dir"
  cat > "${gtk_dir}/settings.ini" <<'EOF'
[Settings]
gtk-cursor-blink=false
gtk-cursor-blink-time=0
EOF
done

mkdir -p "$PROFILE_DIR" "$BPANE_UPLOAD_DIR" "$BPANE_DOWNLOAD_DIR"
rm -f \
  "${PROFILE_DIR}/SingletonLock" \
  "${PROFILE_DIR}/SingletonSocket" \
  "${PROFILE_DIR}/SingletonCookie"

write_chromium_preferences() {
  local profile_dir="$1"
  PROFILE_DIR="$profile_dir" BPANE_DOWNLOAD_DIR="$BPANE_DOWNLOAD_DIR" BPANE_CHROMIUM_ACCEPT_LANG="${BPANE_CHROMIUM_ACCEPT_LANG:-}" python3 - <<'PY'
import json
import os
from pathlib import Path

profile_dir = Path(os.environ["PROFILE_DIR"])
download_dir = os.environ["BPANE_DOWNLOAD_DIR"]
accept_languages = os.environ.get("BPANE_CHROMIUM_ACCEPT_LANG", "").strip()
preferences_path = profile_dir / "Default" / "Preferences"
preferences_path.parent.mkdir(parents=True, exist_ok=True)

data = {}
if preferences_path.exists():
    try:
        data = json.loads(preferences_path.read_text())
    except Exception:
        data = {}

browser = data.setdefault("browser", {})
# Force Chromium onto the native WM frame so Openbox owns the titlebar buttons.
browser["custom_chrome_frame"] = False
browser["restore_on_startup"] = 1
browser["restore_on_startup_migrated"] = True
download = data.setdefault("download", {})
download["default_directory"] = download_dir
download["prompt_for_download"] = False
download["directory_upgrade"] = True
profile = data.setdefault("profile", {})
default_content = profile.setdefault("default_content_setting_values", {})
default_content["media_stream_camera"] = 1
default_content["media_stream_mic"] = 1
if accept_languages:
    intl = data.setdefault("intl", {})
    intl["accept_languages"] = accept_languages

preferences_path.write_text(json.dumps(data, separators=(",", ":")))
PY
}

install_chromium_trusted_ca_bundle() {
  local ca_bundle="${BPANE_CHROMIUM_TRUSTED_CA_BUNDLE:-}"
  if [ -z "$ca_bundle" ]; then
    return 0
  fi
  if [ ! -r "$ca_bundle" ]; then
    echo "Configured egress inspection CA bundle is not readable: $ca_bundle" >&2
    exit 64
  fi
  if ! command -v certutil >/dev/null 2>&1; then
    echo "Configured egress inspection CA bundle requires certutil from libnss3-tools" >&2
    exit 64
  fi

  local cert_name="${BPANE_CHROMIUM_TRUSTED_CA_NAME:-BrowserPane Egress Interception CA}"
  local db_dir
  for db_dir in "${HOME}/.pki/nssdb" "$PROFILE_DIR"; do
    mkdir -p "$db_dir"
    if [ ! -f "${db_dir}/cert9.db" ]; then
      certutil -N --empty-password -d "sql:${db_dir}" >/dev/null 2>&1 || true
    fi
    certutil -D -d "sql:${db_dir}" -n "$cert_name" >/dev/null 2>&1 || true
    certutil -A -d "sql:${db_dir}" -n "$cert_name" -t "C,," -i "$ca_bundle"
  done
  echo "Browser egress inspection CA installed: name=${cert_name} bundle=${ca_bundle}" >&2
}

# Chromium runtime flags tuned to keep rendering deterministic and reduce
# background activity/noise similar to our previous Firefox profile.
# Keep background networking enabled so policy-installed extensions can fetch.
CHROMIUM_FLAGS=(
  --no-first-run
  --no-default-browser-check
  --disable-background-timer-throttling
  --disable-breakpad
  --disable-client-side-phishing-detection
  --disable-component-update
  --disable-default-apps
  --disable-domain-reliability
  --disable-features=Translate,MediaRouter,OptimizationHints,AutofillServerCommunication,SafetyCheck,CalculateNativeWinOcclusion,PushMessaging
  --disable-gpu
  --disable-gpu-compositing
  --disable-renderer-backgrounding
  --disable-smooth-scrolling
  --disable-sync
  --disable-image-animation-resync
  --autoplay-policy=user-gesture-required
  --force-prefers-reduced-motion
  --metrics-recording-only
  --password-store=basic
  --restore-last-session
  --hide-crash-restore-bubble
  --use-gl=swiftshader
  --ozone-platform=x11
  "--user-data-dir=${PROFILE_DIR}"
  "--force-device-scale-factor=${BPANE_DEVICE_SCALE:-2}"
  "--window-size=${BPANE_WINDOW_SIZE:-1280,720}"
)

# Load unpacked extensions from runtime-provided directories plus the default
# local override extension when present. Keep this additive so policy-installed
# extensions such as AdBlock remain active.
CHROMIUM_EXTENSION_DIRS=()
if [ -n "${BPANE_EXTENSION_DIRS:-}" ]; then
  IFS=',' read -r -a REQUESTED_EXTENSION_DIRS <<< "${BPANE_EXTENSION_DIRS}"
  for extension_dir in "${REQUESTED_EXTENSION_DIRS[@]}"; do
    if [ -d "${extension_dir}" ]; then
      CHROMIUM_EXTENSION_DIRS+=("${extension_dir}")
    fi
  done
fi
BPANE_EXTENSION_DIR="${BPANE_EXTENSION_DIR:-/home/bpane/bpane-ext}"
if [ -d "${BPANE_EXTENSION_DIR}" ]; then
  CHROMIUM_EXTENSION_DIRS+=("${BPANE_EXTENSION_DIR}")
fi

if [ -n "${BPANE_CHROMIUM_PROXY_AUTH_FILE:-}" ]; then
  if [ ! -s "${BPANE_CHROMIUM_PROXY_AUTH_FILE}" ]; then
    echo "Configured proxy auth file is missing or empty: ${BPANE_CHROMIUM_PROXY_AUTH_FILE}" >&2
    exit 1
  fi
  PROXY_AUTH_EXTENSION_DIR="${BPANE_SESSION_DATA_DIR:-/tmp}/proxy-auth-extension"
  mkdir -p "${PROXY_AUTH_EXTENSION_DIR}"
  cat > "${PROXY_AUTH_EXTENSION_DIR}/manifest.json" <<'JSON'
{
  "manifest_version": 3,
  "name": "BrowserPane Proxy Auth",
  "version": "1.0",
  "description": "Provides BrowserPane-managed proxy credentials for the configured runtime proxy",
  "permissions": ["webRequest", "webRequestAuthProvider"],
  "host_permissions": ["<all_urls>"],
  "background": {
    "service_worker": "background.js"
  }
}
JSON
  {
    printf 'const BPANE_PROXY_AUTH = '
    cat "${BPANE_CHROMIUM_PROXY_AUTH_FILE}"
    cat <<'JS'
;

chrome.webRequest.onAuthRequired.addListener(
  (details, callback) => {
    if (!details.isProxy) {
      callback({});
      return;
    }
    callback({
      authCredentials: {
        username: String(BPANE_PROXY_AUTH.username || ''),
        password: String(BPANE_PROXY_AUTH.password || '')
      }
    });
  },
  { urls: ['<all_urls>'] },
  ['asyncBlocking']
);
JS
  } > "${PROXY_AUTH_EXTENSION_DIR}/background.js"
  CHROMIUM_EXTENSION_DIRS+=("${PROXY_AUTH_EXTENSION_DIR}")
fi

if [ "${#CHROMIUM_EXTENSION_DIRS[@]}" -gt 0 ]; then
  CHROMIUM_FLAGS+=("--load-extension=$(IFS=,; echo "${CHROMIUM_EXTENSION_DIRS[*]}")")
fi

if [ "${BPANE_CHROMIUM_DEBUG_ENABLE:-1}" != "0" ]; then
  CHROMIUM_FLAGS+=(
    "--remote-debugging-address=${BPANE_CHROMIUM_DEBUG_ADDRESS:-0.0.0.0}"
    "--remote-debugging-port=${BPANE_CHROMIUM_DEBUG_PORT:-9222}"
  )
fi

if [ -n "${BPANE_CHROMIUM_LANG:-}" ]; then
  CHROMIUM_FLAGS+=("--lang=${BPANE_CHROMIUM_LANG}")
fi

if [ -n "${BPANE_CHROMIUM_ACCEPT_LANG:-}" ]; then
  CHROMIUM_FLAGS+=("--accept-lang=${BPANE_CHROMIUM_ACCEPT_LANG}")
fi

if [ -n "${BPANE_CHROMIUM_USER_AGENT:-}" ]; then
  CHROMIUM_FLAGS+=("--user-agent=${BPANE_CHROMIUM_USER_AGENT}")
fi

if [ -n "${BPANE_CHROMIUM_PROXY_SERVER:-}" ]; then
  CHROMIUM_FLAGS+=("--proxy-server=${BPANE_CHROMIUM_PROXY_SERVER}")
fi

if [ -n "${BPANE_CHROMIUM_PROXY_BYPASS_LIST:-}" ]; then
  CHROMIUM_FLAGS+=("--proxy-bypass-list=${BPANE_CHROMIUM_PROXY_BYPASS_LIST}")
fi

if [ -n "${BPANE_CHROMIUM_EXTRA_FLAGS:-}" ]; then
  # shellcheck disable=SC2206
  EXTRA_CHROMIUM_FLAGS=(${BPANE_CHROMIUM_EXTRA_FLAGS})
  CHROMIUM_FLAGS+=("${EXTRA_CHROMIUM_FLAGS[@]}")
fi

install_chromium_trusted_ca_bundle
write_chromium_preferences "$PROFILE_DIR"

CHROMIUM_PIPE_PID=""

chromium_log_filter() {
  grep -v \
    -e 'dbus/bus.cc' \
    -e 'dbus/object_proxy.cc' \
    -e 'registration_request.cc' \
    -e 'PHONE_REGISTRATION_ERROR' \
    -e 'QUOTA_EXCEEDED' \
    >&2
}

chromium_has_saved_session() {
  # Preferences alone are not session state: we write them before the first run.
  # Chromium owns restoration/validation. Do not inspect or rewrite its records.
  # Its eight-byte file header alone cannot restore any tabs.
  local session_file
  for session_file in \
    "${PROFILE_DIR}/Default/Sessions"/Session_* \
    "${PROFILE_DIR}/Default/Current Session" \
    "${PROFILE_DIR}/Default/Last Session"; do
    if [ -f "$session_file" ] && [ -r "$session_file" ] && \
       [ "$(wc -c < "$session_file")" -gt 8 ]; then
      return 0
    fi
  done
  return 1
}

launch_chromium() {
  local url="$1"
  local mode="${BPANE_CHROMIUM_SANDBOX_MODE:-auto}"
  # When --app= is in the flags, skip the positional URL to avoid opening a second window.
  local app_mode=0
  for flag in "${CHROMIUM_FLAGS[@]}"; do
    if [[ "$flag" == --app=* ]]; then
      app_mode=1
      break
    fi
  done
  run_chromium_once() {
    local sandbox_mode="$1"
    shift
    case "$sandbox_mode" in
      on|strict)
        chromium "$@" 2>&1 | chromium_log_filter
        ;;
      off|disable|none)
        chromium "$@" --no-sandbox 2>&1 | chromium_log_filter
        ;;
      auto|*)
        chromium "$@" 2>&1 | chromium_log_filter &
        CHROMIUM_PIPE_PID=$!
        sleep 2
        if kill -0 "$CHROMIUM_PIPE_PID" 2>/dev/null; then
          wait "$CHROMIUM_PIPE_PID"
          return $?
        fi
        echo "Chromium sandbox start failed; retrying with --no-sandbox" >&2
        chromium "$@" --no-sandbox 2>&1 | chromium_log_filter
        ;;
    esac
  }

  (
    while true; do
      # A positional URL is appended to --restore-last-session as another tab.
      # Recheck on every retry: a fresh first run may have saved its session since
      # the supervisor started. Never close, deduplicate or replace restored tabs.
      local url_args=()
      if [ "$app_mode" = 0 ] && ! chromium_has_saved_session; then
        url_args=("$url")
      fi
      if run_chromium_once "$mode" "${CHROMIUM_FLAGS[@]}" "${url_args[@]}"; then
        exit_code=0
      else
        exit_code=$?
      fi
      echo "Chromium exited with status ${exit_code}; restarting" >&2
      sleep 1
      write_chromium_preferences "$PROFILE_DIR"
    done
  ) &
}

# Start PipeWire audio stack (provides PulseAudio compat for FFmpeg capture)
export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/tmp/runtime-bpane}"
mkdir -p "$XDG_RUNTIME_DIR"
# D-Bus session bus is required by PipeWire and WirePlumber
eval "$(dbus-launch --sh-syntax)"
export DBUS_SESSION_BUS_ADDRESS

# Suppress libcamera IPA warnings (not needed for our use case)
export LIBCAMERA_LOG_LEVELS="*:ERROR"

# Suppress PipeWire RT-scheduling and JACK detection noise (no system bus in container).
# PipeWire and WirePlumber still function correctly without RT priority.
pipewire 2>&1 | grep -v -e 'mod.rt' -e 'pw_rtkit_bus_get' -e 'rtkit_get_bus' >&2 &
sleep 0.3
pipewire-pulse 2>&1 | grep -v -e 'mod.rt' -e 'pw_rtkit_bus_get' -e 'rtkit_get_bus' >&2 &
sleep 0.3
wireplumber 2>&1 | grep -v -e 'mod.rt' -e 'pw_rtkit_bus_get' -e 'rtkit_get_bus' -e 'jackdbus' >&2 &
sleep 0.5

# Create a dedicated desktop audio sink for capture.
# Apps play to this sink; FFmpeg captures from its monitor.
# This prevents the mic virtual source from interfering with audio capture.
pactl load-module module-null-sink sink_name=bpane-desktop \
  sink_properties=device.description=BrowserPane-Desktop-Audio \
  format=s16le rate=48000 channels=2 > /dev/null
pactl set-default-sink bpane-desktop
pactl set-default-source bpane-desktop.monitor

# Launch Chromium with full chrome (tabs + URL bar).
# Sandbox mode is auto by default: fallback to --no-sandbox only if required.
launch_chromium "${BPANE_URL:-https://example.org}"
sleep 5

# Chromium ignores --remote-debugging-address on newer versions and binds CDP
# to 127.0.0.1 only. Proxy it on a separate port (default 9223) bound to all
# interfaces so the MCP bridge container can reach it via the Docker network.
# Colocated MCP deployments disable this otherwise unauthenticated extra listener.
if [ "${BPANE_CHROMIUM_DEBUG_ENABLE:-1}" != "0" ] && [ "${BPANE_CDP_PROXY_ENABLE:-1}" != "0" ]; then
  CDP_PORT="${BPANE_CHROMIUM_DEBUG_PORT:-9222}"
  CDP_PROXY_PORT="${BPANE_CDP_PROXY_PORT:-9223}"
  socat TCP-LISTEN:"${CDP_PROXY_PORT}",fork,bind=0.0.0.0,reuseaddr TCP:127.0.0.1:"${CDP_PORT}" &
fi

# Start the BrowserPane host agent
BPANE_SOCKET_PATH="${BPANE_SOCKET_PATH:-/run/bpane/agent.sock}"
mkdir -p "$(dirname "$BPANE_SOCKET_PATH")"
chmod 0770 "$(dirname "$BPANE_SOCKET_PATH")"
exec /usr/local/bin/bpane-host --socket "$BPANE_SOCKET_PATH" --fps "${BPANE_FPS:-30}"
