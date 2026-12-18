#!/usr/bin/env bash
# Herdr plugin pane launcher and action dispatcher for frn.
set -euo pipefail
CDPATH=""

ACTION="${1:-open}"
PLUGIN_ID="${HERDR_PLUGIN_ID:-quigleybits.frn}"
HERDR_BIN="${HERDR_BIN_PATH:-herdr}"
JSON_TOOL=""
LOCK_HELD=0
LOCK_SCOPE_KEY=""

herdr_cmd() {
    "$HERDR_BIN" "$@" 9>&-
}

realpath_dir() {
    local -n _rp_out="$1"
    local _rp_dir="$2" _rp_target="$2" _rp_raw=""
    if [[ -n "$_rp_target" && "$_rp_target" != /* ]]; then
        _rp_target="./${_rp_target}"
    fi
    if [[ -n "$_rp_target" ]] && _rp_raw="$(cd -- "$_rp_target" 2>/dev/null && pwd -P && printf '.')"; then
        _rp_raw="${_rp_raw%.}"
        _rp_out="${_rp_raw%$'\n'}"
    else
        _rp_out="$_rp_dir"
    fi
}

realpath_file() {
    local -n _rf_out="$1"
    local _rf_path="$2" _rf_target="$2" _rf_raw="" _rf_dir="" _rf_base="" _rf_dir_real=""
    _rf_out=""
    [[ -n "$_rf_path" ]] || return 1
    if [[ "$_rf_target" != /* ]]; then
        _rf_target="./${_rf_target}"
    fi
    if [[ "$JSON_TOOL" == "python3" ]]; then
        _rf_raw="$(python3 -c 'import os,sys; sys.stdout.write(os.path.realpath(sys.argv[1])+".")' "$_rf_target" 2>/dev/null)" || return 1
        _rf_out="${_rf_raw%.}"
        return 0
    fi
    if command -v realpath >/dev/null 2>&1; then
        _rf_raw="$(realpath -- "$_rf_target" 2>/dev/null && printf '.')" || return 1
        _rf_raw="${_rf_raw%.}"
        _rf_out="${_rf_raw%$'\n'}"
        return 0
    fi
    if command -v readlink >/dev/null 2>&1; then
        _rf_raw="$(readlink -f -- "$_rf_target" 2>/dev/null && printf '.')" || return 1
        _rf_raw="${_rf_raw%.}"
        _rf_out="${_rf_raw%$'\n'}"
        return 0
    fi
    if [[ "$_rf_path" == */* ]]; then
        _rf_dir="${_rf_path%/*}"
        [[ -n "$_rf_dir" ]] || _rf_dir="/"
        _rf_base="${_rf_path##*/}"
    else
        _rf_dir="."
        _rf_base="$_rf_path"
    fi
    realpath_dir _rf_dir_real "$_rf_dir"
    _rf_out="${_rf_dir_real%/}/${_rf_base}"
}

if [[ -n "${HERDR_PLUGIN_ROOT:-}" ]]; then
    if [[ "$HERDR_PLUGIN_ROOT" == /* ]]; then
        PLUGIN_ROOT="$HERDR_PLUGIN_ROOT"
    else
        realpath_dir PLUGIN_ROOT "$HERDR_PLUGIN_ROOT"
    fi
else
    _src="${BASH_SOURCE[0]}"
    _src_dir="${_src%/*}"
    [[ "$_src_dir" == "$_src" ]] && _src_dir="."
    realpath_dir PLUGIN_ROOT "${_src_dir}/.."
fi

STATE_DIR="${HERDR_PLUGIN_STATE_DIR:-${XDG_STATE_HOME:-${HOME:-}/.local/state}/herdr/plugins/${PLUGIN_ID}}"
if [[ "$STATE_DIR" != /* ]]; then
    realpath_dir _cur_pwd "$PWD"
    STATE_DIR="${_cur_pwd%/}/${STATE_DIR}"
fi
SOCKET_SCOPE="${HERDR_SOCKET_PATH:-${XDG_CONFIG_HOME:-${HOME:-}/.config}/herdr/herdr.sock}"

require_json_parser() {
    if command -v jq >/dev/null 2>&1; then
        JSON_TOOL="jq"
    elif command -v python3 >/dev/null 2>&1; then
        JSON_TOOL="python3"
    else
        echo "frn: requires jq or python3 on PATH" >&2
        exit 1
    fi
}

# Strictly parse a single complete JSON object and extract dotted string fields.
# Usage: json_extract_fields <json> <path1> <var1> [<path2> <var2> ...]
json_extract_fields() {
    local _jef_json="$1"
    shift
    local -a _jef_paths=() _jef_vars=()
    while [[ $# -ge 2 ]]; do
        _jef_paths+=("$1")
        _jef_vars+=("$2")
        local -n _jef_clr="$2"
        _jef_clr=""
        unset -n _jef_clr
        shift 2
    done
    [[ -n "$_jef_json" ]] || return 1

    local _jef_raw=""
    if [[ "$JSON_TOOL" == "jq" ]]; then
        local _jef_paths_str="" _jef_p=""
        for _jef_p in "${_jef_paths[@]}"; do
            _jef_paths_str+="${_jef_p}"$'\n'
        done
        if ! _jef_raw="$(printf '%s' "$_jef_json" | jq -s -j --arg paths "$_jef_paths_str" '
            if length != 1 then error("expected single JSON document") else .[0] end
            | if type != "object" then error("expected JSON object") else . end
            | . as $doc
            | ($paths | split("\n") | .[:-1])
            | map(
                split(".") as $ks
                | ($doc | try getpath($ks) catch null)
                | if type == "string" then
                    if contains("\u0000") then error("nul byte") else . end
                  else ""
                  end
                | "\(. | utf8bytelength):\(.)"
              )
            | join("") + "."
        ' 2>/dev/null)"; then
            return 1
        fi
    else
        if ! _jef_raw="$(printf '%s' "$_jef_json" | python3 -c '
import json, sys
try:
    doc = json.loads(sys.stdin.read())
except Exception:
    sys.exit(1)
if not isinstance(doc, dict):
    sys.exit(1)
out = []
for path in sys.argv[1:]:
    v = doc
    for k in path.split("."):
        v = v.get(k) if isinstance(v, dict) else None
    if isinstance(v, str):
        if "\x00" in v:
            sys.exit(1)
        s = v
    else:
        s = ""
    n = len(s.encode("utf-8"))
    out.append(f"{n}:{s}")
sys.stdout.write("".join(out) + ".")
' "${_jef_paths[@]}" 2>/dev/null)"; then
            return 1
        fi
    fi

    [[ "$_jef_raw" == *. ]] || return 1
    local LC_ALL=C
    _jef_raw="${_jef_raw%.}"
    local _jef_idx=0 _jef_len="" _jef_val=""
    for _jef_idx in "${!_jef_vars[@]}"; do
        [[ "$_jef_raw" == *:* ]] || return 1
        _jef_len="${_jef_raw%%:*}"
        [[ "$_jef_len" =~ ^[0-9]+$ ]] || return 1
        _jef_raw="${_jef_raw#*:}"
        [[ ${#_jef_raw} -ge $_jef_len ]] || return 1
        _jef_val="${_jef_raw:0:_jef_len}"
        _jef_raw="${_jef_raw:_jef_len}"
        local -n _jef_dst="${_jef_vars[$_jef_idx]}"
        _jef_dst="$_jef_val"
        unset -n _jef_dst
    done
    [[ -z "$_jef_raw" ]]
}

parse_plugin_pane_fields() {
    json_extract_fields "$1" \
        "result.plugin_pane.plugin_id" "$2" \
        "result.plugin_pane.entrypoint" "$3" \
        "result.plugin_pane.pane.pane_id" "$4" \
        "result.plugin_pane.pane.terminal_id" "$5" \
        "result.plugin_pane.pane.workspace_id" "$6" \
        "result.plugin_pane.pane.tab_id" "$7"
}

contains_ufffd() {
    local LC_ALL=C
    [[ "$1" == *$'\xef\xbf\xbd'* ]]
}

verify_ufffd_cwd() {
    local _vu_pane_id="$1" _vu_cand="$2"
    [[ -n "$_vu_pane_id" && -n "$_vu_cand" ]] || return 1
    local _vu_pinfo=""
    _vu_pinfo="$(herdr_cmd pane process-info --pane "$_vu_pane_id" 2>/dev/null)" || return 1
    [[ -n "$_vu_pinfo" ]] || return 1

    if [[ "$JSON_TOOL" == "python3" ]]; then
        printf '%s' "$_vu_pinfo" | python3 -c '
import json, os, sys
try:
    cand_bytes = os.fsencode(sys.argv[1])
    doc = json.loads(sys.stdin.read())
except Exception:
    sys.exit(1)
if not isinstance(doc, dict):
    sys.exit(1)
res = doc.get("result")
pinfo = res.get("process_info") if isinstance(res, dict) else None
procs = pinfo.get("foreground_processes") if isinstance(pinfo, dict) else None
if not isinstance(procs, list) or not procs:
    sys.exit(1)
pids = []
for pr in procs:
    if not isinstance(pr, dict):
        sys.exit(1)
    pid = pr.get("pid")
    if isinstance(pid, bool) or not isinstance(pid, int) or pid <= 0:
        sys.exit(1)
    pids.append(pid)
matched = False
for pid in pids:
    try:
        raw = os.readlink(f"/proc/{pid}/cwd".encode("ascii"))
    except OSError:
        sys.exit(1)
    if raw == cand_bytes:
        matched = True
        continue
    try:
        raw.decode("utf-8", errors="strict")
    except UnicodeDecodeError:
        sys.exit(1)
sys.exit(0 if matched else 1)
' "$_vu_cand" 2>/dev/null
        return $?
    else
        local _vu_pids=""
        if ! _vu_pids="$(printf '%s' "$_vu_pinfo" | jq -s -r '
            if length != 1 then error("expected single JSON document") else .[0] end
            | if type != "object"
                or (.result | type != "object")
                or (.result.process_info | type != "object")
                or (.result.process_info.foreground_processes | type != "array")
                or (.result.process_info.foreground_processes | length == 0)
              then error("invalid process_info")
              else .result.process_info.foreground_processes
              end
            | map(
                if type != "object" then error("non-object process")
                elif (.pid | type == "number") and (.pid > 0) and (.pid == (.pid | floor)) then (.pid | tostring)
                else error("invalid pid")
                end
              )
            | join("\n")
        ' 2>/dev/null)"; then
            return 1
        fi
        [[ -n "$_vu_pids" ]] || return 1
        local LC_ALL=C
        local _vu_pid="" _vu_raw="" _vu_lossy="" _vu_matched=0 _vu_pyrc=0
        while IFS= read -r _vu_pid; do
            [[ "$_vu_pid" =~ ^[1-9][0-9]*$ ]] || return 1
            if command -v readlink >/dev/null 2>&1; then
                if ! _vu_raw="$(readlink -- "/proc/${_vu_pid}/cwd" 2>/dev/null && printf '.')"; then
                    return 1
                fi
                _vu_raw="${_vu_raw%.}"
                _vu_raw="${_vu_raw%$'\n'}"
                if [[ "$_vu_raw" == "$_vu_cand" ]]; then
                    _vu_matched=1
                else
                    if ! _vu_lossy="$(printf '%s' "$_vu_raw" | jq -Rs -j '. + "."' 2>/dev/null)"; then
                        return 1
                    fi
                    _vu_lossy="${_vu_lossy%.}"
                    if [[ "$_vu_lossy" != "$_vu_raw" ]]; then
                        return 1
                    fi
                fi
            elif command -v python3 >/dev/null 2>&1; then
                _vu_pyrc=0
                python3 -c 'import os,sys
try: raw=os.readlink(f"/proc/{sys.argv[1]}/cwd".encode("ascii"))
except OSError: sys.exit(2)
if raw==os.fsencode(sys.argv[2]): sys.exit(0)
try: raw.decode("utf-8", errors="strict")
except UnicodeDecodeError: sys.exit(2)
sys.exit(1)' "$_vu_pid" "$_vu_cand" 2>/dev/null || _vu_pyrc=$?
                if [[ $_vu_pyrc -eq 0 ]]; then
                    _vu_matched=1
                elif [[ $_vu_pyrc -ne 1 ]]; then
                    return 1
                fi
            else
                return 1
            fi
        done <<< "$_vu_pids"
        [[ $_vu_matched -eq 1 ]]
    fi
}

scope_key() {
    local -n _sk_out="$1"
    local _sk_in="$2" _sk_i _sk_ord _sk_len
    local -i _sk_h1=1469598103934665603 _sk_h2=2166136261
    local LC_ALL=C
    _sk_len="${#_sk_in}"
    for ((_sk_i = 0; _sk_i < _sk_len; _sk_i++)); do
        printf -v _sk_ord '%d' "'${_sk_in:_sk_i:1}"
        (( _sk_h1 = (_sk_h1 ^ _sk_ord) * 1099511628211 )) || true
        (( _sk_h2 = ((_sk_h2 * 33) ^ _sk_ord) + 17 )) || true
    done
    printf -v _sk_out '%016x%016x' "$_sk_h1" "$_sk_h2"
}

state_file_path() {
    local -n _sfp_out="$1"
    local _sfp_ws="$2" _sfp_tab="$3" _sfp_key=""
    scope_key _sfp_key "${SOCKET_SCOPE}"$'\x1f'"${_sfp_ws}"$'\x1f'"${_sfp_tab}"
    _sfp_out="${STATE_DIR}/split-${_sfp_key}.json"
}

lock_file_path() {
    local -n _lfp_out="$1"
    local _lfp_ws="$2" _lfp_tab="$3" _lfp_key=""
    scope_key _lfp_key "${SOCKET_SCOPE}"$'\x1f'"${_lfp_ws}"$'\x1f'"${_lfp_tab}"
    _lfp_out="${STATE_DIR}/split-${_lfp_key}.lock"
}

prepare_state_dir() {
    if [[ "$JSON_TOOL" == "python3" ]]; then
        if ! python3 - "$STATE_DIR" <<'PY' 2>/dev/null
import os, stat, sys, tempfile
state_dir = sys.argv[1]
if os.path.islink(state_dir):
    sys.exit(1)
existed = os.path.exists(state_dir)
if not existed:
    os.makedirs(state_dir, mode=0o700, exist_ok=True)
if os.path.islink(state_dir) or not os.path.isdir(state_dir):
    sys.exit(1)
if not os.access(state_dir, os.W_OK | os.X_OK):
    sys.exit(1)
try:
    cur_mode = stat.S_IMODE(os.stat(state_dir).st_mode)
    if cur_mode & 0o077:
        os.chmod(state_dir, cur_mode & 0o700)
except OSError:
    pass
fd, probe = tempfile.mkstemp(prefix=".probe.", dir=state_dir)
try:
    os.fchmod(fd, 0o600)
finally:
    os.close(fd)
    try:
        os.unlink(probe)
    except OSError:
        pass
PY
        then
            echo "frn: state storage unavailable or not writable at ${STATE_DIR}" >&2
            return 1
        fi
    else
        if [[ -L "$STATE_DIR" ]]; then
            echo "frn: refusing symlink state directory at ${STATE_DIR}" >&2
            return 1
        fi
        if [[ ! -e "$STATE_DIR" ]]; then
            if ! mkdir -p -m 0700 -- "$STATE_DIR" 2>/dev/null; then
                echo "frn: state storage unavailable at ${STATE_DIR}" >&2
                return 1
            fi
        fi
        if [[ -L "$STATE_DIR" || ! -d "$STATE_DIR" ]]; then
            echo "frn: state storage unavailable at ${STATE_DIR}" >&2
            return 1
        fi
        if [[ ! -w "$STATE_DIR" || ! -x "$STATE_DIR" ]]; then
            echo "frn: state storage not writable at ${STATE_DIR}" >&2
            return 1
        fi
        chmod go-rwx -- "$STATE_DIR" 2>/dev/null || true
        local _probe=""
        if ! _probe="$(umask 077 && mktemp -- "${STATE_DIR}/.probe.XXXXXX" 2>/dev/null)"; then
            echo "frn: state storage not writable at ${STATE_DIR}" >&2
            return 1
        fi
        rm -f -- "$_probe" 2>/dev/null || true
    fi
    return 0
}

release_tab_lock() {
    if [[ $LOCK_HELD -eq 1 ]]; then
        exec 9>&-
        LOCK_HELD=0
        LOCK_SCOPE_KEY=""
    fi
}

acquire_tab_lock() {
    local _atl_ws="$1" _atl_tab="$2"
    local _atl_scope="${_atl_ws}"$'\x1f'"${_atl_tab}"
    if [[ $LOCK_HELD -eq 1 && "$LOCK_SCOPE_KEY" == "$_atl_scope" ]]; then
        return 0
    fi
    if [[ $LOCK_HELD -eq 1 ]]; then
        release_tab_lock
    fi

    prepare_state_dir || return 1

    local _atl_locker=""
    if command -v flock >/dev/null 2>&1; then
        _atl_locker="flock"
    elif command -v python3 >/dev/null 2>&1; then
        _atl_locker="python3"
    else
        echo "frn: requires flock (util-linux) or python3 on PATH for split locking" >&2
        return 1
    fi

    local _atl_lock=""
    lock_file_path _atl_lock "$_atl_ws" "$_atl_tab"

    local _atl_umask=""
    _atl_umask="$(umask)"
    umask 077
    if [[ -L "$_atl_lock" ]]; then
        umask "$_atl_umask"
        echo "frn: refusing symlink lock file: ${_atl_lock}" >&2
        return 1
    fi
    if [[ -e "$_atl_lock" && ! -f "$_atl_lock" ]]; then
        umask "$_atl_umask"
        echo "frn: refusing non-regular lock file: ${_atl_lock}" >&2
        return 1
    fi
    if ! { exec 9>>"$_atl_lock"; } 2>/dev/null; then
        umask "$_atl_umask"
        echo "frn: state storage unavailable at ${STATE_DIR}" >&2
        return 1
    fi
    umask "$_atl_umask"

    if [[ "$_atl_locker" == "flock" ]]; then
        if [[ -L "$_atl_lock" || ! -f "$_atl_lock" ]]; then
            exec 9>&-
            echo "frn: refusing non-regular lock file: ${_atl_lock}" >&2
            return 1
        fi
        if ! flock -x -w 5 9; then
            exec 9>&-
            echo "frn: timed out waiting for tab split lock (another action is busy)" >&2
            return 1
        fi
        chmod 0600 -- "$_atl_lock" 2>/dev/null || true
    else
        local _atl_pyrc=0
        python3 - <<'PY' 2>/dev/null || _atl_pyrc=$?
import errno, fcntl, os, stat, sys, time
try:
    st = os.fstat(9)
except OSError:
    sys.exit(2)
if not stat.S_ISREG(st.st_mode):
    sys.exit(3)
deadline = time.monotonic() + 5.0
while True:
    try:
        fcntl.flock(9, fcntl.LOCK_EX | fcntl.LOCK_NB)
        break
    except OSError as exc:
        if exc.errno not in (errno.EAGAIN, errno.EACCES, errno.EINTR):
            sys.exit(2)
        if time.monotonic() >= deadline:
            sys.exit(1)
        time.sleep(0.02)
try:
    os.fchmod(9, 0o600)
except OSError:
    pass
sys.exit(0)
PY
        if [[ $_atl_pyrc -ne 0 ]]; then
            exec 9>&-
            if [[ $_atl_pyrc -eq 3 ]]; then
                echo "frn: refusing non-regular lock file: ${_atl_lock}" >&2
            elif [[ $_atl_pyrc -eq 1 ]]; then
                echo "frn: timed out waiting for tab split lock (another action is busy)" >&2
            else
                echo "frn: failed to acquire tab split lock at ${_atl_lock}" >&2
            fi
            return 1
        fi
    fi

    if [[ ! -d "$STATE_DIR" || ! -w "$STATE_DIR" || ! -x "$STATE_DIR" ]]; then
        exec 9>&-
        echo "frn: state storage not writable at ${STATE_DIR}" >&2
        return 1
    fi

    LOCK_HELD=1
    LOCK_SCOPE_KEY="$_atl_scope"
    return 0
}

write_split_state() {
    local _ws="$1" _tab="$2" _pane="$3" _term="$4" _sfile=""
    state_file_path _sfile "$_ws" "$_tab"
    if [[ "$JSON_TOOL" == "python3" ]]; then
        python3 - "$STATE_DIR" "$_sfile" "$SOCKET_SCOPE" "$_ws" "$_tab" "$_pane" "$_term" "$PLUGIN_ID" <<'PY' 2>/dev/null
import json, os, stat, sys, tempfile
state_dir, state_file, sock, ws, tab, pane, term, plugin = sys.argv[1:9]
if not os.path.exists(state_dir):
    os.makedirs(state_dir, mode=0o700, exist_ok=True)
if os.path.islink(state_dir) or not os.path.isdir(state_dir) or not os.access(state_dir, os.W_OK | os.X_OK):
    sys.exit(1)
try:
    cur_mode = stat.S_IMODE(os.stat(state_dir).st_mode)
    if cur_mode & 0o077:
        os.chmod(state_dir, cur_mode & 0o700)
except OSError:
    pass
payload = {
    "socket": sock,
    "workspace_id": ws,
    "tab_id": tab,
    "pane_id": pane,
    "terminal_id": term,
    "plugin_id": plugin,
    "entrypoint": "split",
}
tmp_path = None
try:
    fd, tmp_path = tempfile.mkstemp(prefix=".split.tmp.", dir=state_dir)
    os.fchmod(fd, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as fh:
        json.dump(payload, fh, separators=(",", ":"))
        fh.write("\n")
    os.replace(tmp_path, state_file)
    tmp_path = None
finally:
    if tmp_path:
        try:
            os.unlink(tmp_path)
        except OSError:
            pass
PY
    else
        if [[ ! -e "$STATE_DIR" ]]; then
            mkdir -p -m 0700 -- "$STATE_DIR" 2>/dev/null || return 1
        fi
        [[ ! -L "$STATE_DIR" && -d "$STATE_DIR" && -w "$STATE_DIR" && -x "$STATE_DIR" ]] || return 1
        chmod go-rwx -- "$STATE_DIR" 2>/dev/null || true
        local _tmp=""
        _tmp="$(umask 077 && mktemp -- "${STATE_DIR}/.split.tmp.XXXXXX" 2>/dev/null)" || return 1
        if jq -n \
            --arg socket "$SOCKET_SCOPE" \
            --arg ws "$_ws" \
            --arg tab "$_tab" \
            --arg pane "$_pane" \
            --arg term "$_term" \
            --arg plugin "$PLUGIN_ID" \
            '{socket:$socket,workspace_id:$ws,tab_id:$tab,pane_id:$pane,terminal_id:$term,plugin_id:$plugin,entrypoint:"split"}' \
            > "$_tmp" 2>/dev/null; then
            if ! mv -fT -- "$_tmp" "$_sfile" 2>/dev/null; then
                rm -f -- "$_tmp" 2>/dev/null || true
                return 1
            fi
        else
            rm -f -- "$_tmp" 2>/dev/null || true
            return 1
        fi
    fi
}

read_split_state() {
    local -n _rss_pane="$1"
    local -n _rss_term="$2"
    local _rss_file="$3" _rss_ws="$4" _rss_tab="$5"
    _rss_pane=""
    _rss_term=""
    if [[ ! -e "$_rss_file" && ! -L "$_rss_file" ]]; then
        return 1
    fi
    if [[ -L "$_rss_file" || ! -f "$_rss_file" ]]; then
        return 2
    fi

    local _rss_raw=""
    if [[ "$JSON_TOOL" == "jq" ]]; then
        if ! _rss_raw="$(jq -s -j \
            --arg sock "$SOCKET_SCOPE" \
            --arg ws "$_rss_ws" \
            --arg tab "$_rss_tab" \
            --arg plugin "$PLUGIN_ID" \
            'if length != 1 then error("expected single JSON document") else .[0] end
             | if type == "object"
                 and .socket == $sock
                 and .workspace_id == $ws
                 and .tab_id == $tab
                 and .plugin_id == $plugin
                 and .entrypoint == "split"
                 and (.pane_id | type == "string" and length > 0 and (contains("\u0000") | not))
                 and (.terminal_id | type == "string" and length > 0 and (contains("\u0000") | not))
               then "\(.pane_id | utf8bytelength):\(.pane_id)\(.terminal_id | utf8bytelength):\(.terminal_id)."
               else error("invalid state record")
               end' "$_rss_file" 2>/dev/null)"; then
            return 2
        fi
    else
        local _rss_pyrc=0
        _rss_raw="$(python3 - "$_rss_file" "$SOCKET_SCOPE" "$_rss_ws" "$_rss_tab" "$PLUGIN_ID" <<'PY' 2>/dev/null
import errno, json, os, stat, sys
sfile, sock, ws, tab, plugin = sys.argv[1:6]
flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
try:
    fd = os.open(sfile, flags)
except OSError as exc:
    if exc.errno == errno.ENOENT:
        sys.exit(1)
    sys.exit(2)
try:
    st = os.fstat(fd)
    if not stat.S_ISREG(st.st_mode):
        os.close(fd)
        sys.exit(2)
    with os.fdopen(fd, "r", encoding="utf-8") as fh:
        d = json.loads(fh.read())
    if (isinstance(d, dict)
        and d.get("socket") == sock
        and d.get("workspace_id") == ws
        and d.get("tab_id") == tab
        and d.get("plugin_id") == plugin
        and d.get("entrypoint") == "split"
        and isinstance(d.get("pane_id"), str) and d["pane_id"] and "\x00" not in d["pane_id"]
        and isinstance(d.get("terminal_id"), str) and d["terminal_id"] and "\x00" not in d["terminal_id"]):
        p, t = d["pane_id"], d["terminal_id"]
        sys.stdout.write(f"{len(p.encode('utf-8'))}:{p}{len(t.encode('utf-8'))}:{t}.")
        sys.exit(0)
except Exception:
    pass
sys.exit(2)
PY
        )" || _rss_pyrc=$?
        if [[ $_rss_pyrc -ne 0 ]]; then
            if [[ $_rss_pyrc -eq 1 ]]; then
                return 1
            fi
            return 2
        fi
    fi

    [[ "$_rss_raw" == *. ]] || return 2
    local LC_ALL=C
    _rss_raw="${_rss_raw%.}"
    local _rss_len=""
    [[ "$_rss_raw" == *:* ]] || return 2
    _rss_len="${_rss_raw%%:*}"
    [[ "$_rss_len" =~ ^[0-9]+$ ]] || return 2
    _rss_raw="${_rss_raw#*:}"
    [[ ${#_rss_raw} -ge $_rss_len ]] || return 2
    _rss_pane="${_rss_raw:0:_rss_len}"
    _rss_raw="${_rss_raw:_rss_len}"

    [[ "$_rss_raw" == *:* ]] || return 2
    _rss_len="${_rss_raw%%:*}"
    [[ "$_rss_len" =~ ^[0-9]+$ ]] || return 2
    _rss_raw="${_rss_raw#*:}"
    [[ ${#_rss_raw} -ge $_rss_len ]] || return 2
    _rss_term="${_rss_raw:0:_rss_len}"
    _rss_raw="${_rss_raw:_rss_len}"

    [[ -z "$_rss_raw" && -n "$_rss_pane" && -n "$_rss_term" ]] || return 2
    return 0
}

remove_split_state() {
    local _rm_file="$1"
    [[ -e "$_rm_file" || -L "$_rm_file" ]] || return 0
    if [[ "$JSON_TOOL" == "python3" ]]; then
        python3 -c 'import os,sys
try: os.unlink(sys.argv[1])
except FileNotFoundError: pass' "$_rm_file"
    else
        rm -f -- "$_rm_file"
    fi
}

check_pane_in_list() {
    local _cp_json="$1" _cp_ws="$2" _cp_tab="$3" _cp_pane="$4" _cp_term="$5"
    if [[ "$JSON_TOOL" == "jq" ]]; then
        local _cp_out=""
        if ! _cp_out="$(printf '%s' "$_cp_json" | jq -s -r \
            --arg p "$_cp_pane" --arg t "$_cp_term" --arg w "$_cp_ws" --arg tab "$_cp_tab" \
            'if length != 1 then error("expected single JSON document") else .[0] end
             | if type != "object"
                 or (.result | type != "object")
                 or (.result.panes | type != "array")
                 or (all(.result.panes[]; type == "object") | not)
               then error("invalid panes list")
               else .
               end
             | if any(.result.panes[]; .pane_id == $p and .terminal_id == $t and .workspace_id == $w and .tab_id == $tab)
               then "found"
               else "missing"
               end' 2>/dev/null)"; then
            return 2
        fi
        if [[ "$_cp_out" == "found" ]]; then
            return 0
        elif [[ "$_cp_out" == "missing" ]]; then
            return 1
        fi
        return 2
    else
        local _rc=0
        printf '%s' "$_cp_json" | python3 -c 'import json,sys
try:
 doc=json.loads(sys.stdin.read())
 if not isinstance(doc,dict): sys.exit(2)
 res=doc.get("result")
 if not isinstance(res,dict): sys.exit(2)
 panes=res.get("panes")
 if not isinstance(panes,list) or not all(isinstance(x,dict) for x in panes): sys.exit(2)
except Exception:
 sys.exit(2)
p,t,w,tab=sys.argv[1:5]
for item in panes:
 if (item.get("pane_id")==p
     and item.get("terminal_id")==t
     and item.get("workspace_id")==w
     and item.get("tab_id")==tab):
  sys.exit(0)
sys.exit(1)' "$_cp_pane" "$_cp_term" "$_cp_ws" "$_cp_tab" 2>/dev/null || _rc=$?
        return "$_rc"
    fi
}

resolve_target_pane_in_tab() {
    local -n _rt_out="$1"
    local _rt_json="$2" _rt_ws="$3" _rt_tab="$4" _rt_pref="$5"
    _rt_out=""
    [[ -n "$_rt_json" && -n "$_rt_ws" && -n "$_rt_tab" ]] || return 2

    local _rt_raw="" _rt_rc=0
    if [[ "$JSON_TOOL" == "jq" ]]; then
        if ! _rt_raw="$(printf '%s' "$_rt_json" | jq -s -j \
            --arg w "$_rt_ws" --arg tab "$_rt_tab" --arg pref "$_rt_pref" \
            'if length != 1 then error("expected single JSON document") else .[0] end
             | if type != "object"
                 or (.result | type != "object")
                 or (.result.panes | type != "array")
                 or (all(.result.panes[]; type == "object") | not)
               then error("invalid panes list")
               else .result.panes
               end
             | map(select(
                 .workspace_id == $w
                 and .tab_id == $tab
                 and (.pane_id | type == "string" and length > 0 and (contains("\u0000") | not))
               ))
             | (
                 (if ($pref | length) > 0 then map(select(.pane_id == $pref)) else [] end)
                 + map(select(.focused == true))
                 + .
               )
             | if length == 0 then "none"
               else "found:\(.[0].pane_id | utf8bytelength):\(.[0].pane_id)."
               end' 2>/dev/null)"; then
            return 2
        fi
        if [[ "$_rt_raw" == "none" ]]; then
            return 1
        fi
    else
        _rt_raw="$(printf '%s' "$_rt_json" | python3 -c 'import json,sys
try:
 doc=json.loads(sys.stdin.read())
 if not isinstance(doc,dict): sys.exit(2)
 res=doc.get("result")
 if not isinstance(res,dict): sys.exit(2)
 panes=res.get("panes")
 if not isinstance(panes,list) or not all(isinstance(x,dict) for x in panes): sys.exit(2)
except Exception:
 sys.exit(2)
w,tab,pref=sys.argv[1:4]
matches=[]
for item in panes:
 pid=item.get("pane_id")
 if (item.get("workspace_id")==w
     and item.get("tab_id")==tab
     and isinstance(pid,str) and pid and "\x00" not in pid):
  matches.append(item)
if not matches:
 sys.exit(1)
chosen=None
if pref:
 for item in matches:
  if item["pane_id"]==pref:
   chosen=item["pane_id"]
   break
if chosen is None:
 for item in matches:
  if item.get("focused") is True:
   chosen=item["pane_id"]
   break
if chosen is None:
 chosen=matches[0]["pane_id"]
n=len(chosen.encode("utf-8"))
sys.stdout.write(f"found:{n}:{chosen}.")
sys.exit(0)' "$_rt_ws" "$_rt_tab" "$_rt_pref" 2>/dev/null)" || _rt_rc=$?
        if [[ $_rt_rc -ne 0 ]]; then
            return "$_rt_rc"
        fi
    fi

    [[ "$_rt_raw" == found:* && "$_rt_raw" == *. ]] || return 2
    local LC_ALL=C
    _rt_raw="${_rt_raw#found:}"
    _rt_raw="${_rt_raw%.}"
    local _rt_len=""
    [[ "$_rt_raw" == *:* ]] || return 2
    _rt_len="${_rt_raw%%:*}"
    [[ "$_rt_len" =~ ^[0-9]+$ ]] || return 2
    _rt_raw="${_rt_raw#*:}"
    [[ ${#_rt_raw} -eq $_rt_len && $_rt_len -gt 0 ]] || return 2
    _rt_out="$_rt_raw"
    return 0
}

check_fg_is_plugin_frn() {
    local _fg_json="$1" _fg_expected="$2"
    if [[ "$JSON_TOOL" == "python3" ]]; then
        printf '%s' "$_fg_json" | python3 -c 'import json,os,sys
expected=sys.argv[1]
try:
 doc=json.loads(sys.stdin.read())
 if not isinstance(doc,dict): sys.exit(1)
 res=doc.get("result")
 if not isinstance(res,dict): sys.exit(1)
 pinfo=res.get("process_info")
 if not isinstance(pinfo,dict): sys.exit(1)
 procs=pinfo.get("foreground_processes")
 if not isinstance(procs,list) or not procs: sys.exit(1)
except Exception:
 sys.exit(1)
for pr in procs:
 if not isinstance(pr,dict): sys.exit(1)
 argv=pr.get("argv")
 if argv is not None and not isinstance(argv,list): sys.exit(1)
 exe=argv[0] if isinstance(argv,list) and argv and isinstance(argv[0],str) else pr.get("argv0")
 if not isinstance(exe,str) or "\x00" in exe or not exe.startswith("/") or os.path.realpath(exe)!=expected:
  sys.exit(1)
sys.exit(0)' "$_fg_expected" 2>/dev/null
        return $?
    else
        local _fg_raw=""
        if ! _fg_raw="$(printf '%s' "$_fg_json" | jq -s -j '
            if length != 1 then error("expected single JSON document") else .[0] end
            | if type != "object"
                or (.result | type != "object")
                or (.result.process_info | type != "object")
                or (.result.process_info.foreground_processes | type != "array")
                or (.result.process_info.foreground_processes | length == 0)
              then error("invalid process_info")
              else .result.process_info.foreground_processes
              end
            | map(
                if type != "object" then error("non-object process")
                elif (.argv != null and (.argv | type != "array")) then error("invalid argv")
                elif (.argv | type == "array") and (.argv | length > 0) and (.argv[0] | type == "string") then .argv[0]
                elif (.argv0 | type == "string") then .argv0
                else error("missing executable")
                end
                | if contains("\u0000") or (startswith("/") | not) then error("invalid executable") else . end
              )
            | map("\(. | utf8bytelength):\(.)")
            | join("") + "."
        ' 2>/dev/null)"; then
            return 1
        fi
        [[ "$_fg_raw" == *. ]] || return 1
        local LC_ALL=C
        _fg_raw="${_fg_raw%.}"
        local _fg_len="" _fg_exe="" _fg_real="" _fg_count=0
        while [[ -n "$_fg_raw" ]]; do
            [[ "$_fg_raw" == *:* ]] || return 1
            _fg_len="${_fg_raw%%:*}"
            [[ "$_fg_len" =~ ^[0-9]+$ ]] || return 1
            _fg_raw="${_fg_raw#*:}"
            [[ ${#_fg_raw} -ge $_fg_len ]] || return 1
            _fg_exe="${_fg_raw:0:_fg_len}"
            _fg_raw="${_fg_raw:_fg_len}"
            [[ "$_fg_exe" == /* ]] || return 1
            realpath_file _fg_real "$_fg_exe" || return 1
            [[ "$_fg_real" == "$_fg_expected" ]] || return 1
            _fg_count=$((_fg_count + 1))
        done
        [[ $_fg_count -ge 1 ]]
    fi
}

sleep_25ms() {
    if command -v sleep >/dev/null 2>&1; then
        sleep 0.025
    elif command -v python3 >/dev/null 2>&1; then
        python3 -c 'import time; time.sleep(0.025)'
    fi
}

wait_for_split_ready() {
    local _wr_ws="$1" _wr_tab="$2" _wr_pane="$3" _wr_term="$4"
    local _wr_bin="${PLUGIN_ROOT}/bin/frn" _wr_expected=""
    if [[ ! -f "$_wr_bin" || ! -x "$_wr_bin" ]]; then
        return 0
    fi
    realpath_file _wr_expected "$_wr_bin" || return 0

    local _wr_max_ticks=40
    if [[ "$JSON_TOOL" == "python3" ]]; then
        _wr_max_ticks=24
    fi
    local _wr_i=0 _wr_pinfo="" _wr_vis="" _wr_plist="" _wr_lrc=0
    for ((_wr_i = 0; _wr_i < _wr_max_ticks; _wr_i++)); do
        if _wr_pinfo="$(herdr_cmd pane process-info --pane "$_wr_pane" 2>/dev/null)" \
            && check_fg_is_plugin_frn "$_wr_pinfo" "$_wr_expected"; then
            if _wr_vis="$(herdr_cmd pane read "$_wr_pane" --source visible --raw 2>/dev/null)"; then
                if [[ "$_wr_vis" == *[![:space:]]* ]]; then
                    return 0
                fi
            else
                sleep_25ms
                sleep_25ms
                return 0
            fi
        elif [[ $_wr_i -ge 2 && -n "$_wr_ws" && -n "$_wr_tab" ]]; then
            if _wr_plist="$(herdr_cmd pane list --workspace "$_wr_ws" 2>/dev/null)"; then
                _wr_lrc=0
                check_pane_in_list "$_wr_plist" "$_wr_ws" "$_wr_tab" "$_wr_pane" "$_wr_term" || _wr_lrc=$?
                if [[ $_wr_lrc -eq 1 ]]; then
                    local _wr_sfile=""
                    state_file_path _wr_sfile "$_wr_ws" "$_wr_tab"
                    remove_split_state "$_wr_sfile"
                    return 0
                fi
            fi
        fi
        sleep_25ms
    done
    return 0
}

resolve_cwd() {
    local -n _rc_out="$1"
    local _rc_mode="$2"
    local _rc_ctx="${HERDR_PLUGIN_CONTEXT_JSON:-}"
    local _rc_pane_id="" _rc_pane_json="" _rc_fg_cwd="" _rc_pane_cwd="" _rc_ctx_pane_cwd="" _rc_wt_cwd="" _rc_ws_cwd="" _rc_cand=""

    if [[ -n "$_rc_ctx" ]]; then
        if ! json_extract_fields "$_rc_ctx" \
            "focused_pane_id" _rc_pane_id \
            "focused_pane_cwd" _rc_ctx_pane_cwd \
            "worktree.checkout_path" _rc_wt_cwd \
            "workspace_cwd" _rc_ws_cwd; then
            echo "frn: invalid Herdr plugin context JSON" >&2
            return 1
        fi
    fi

    if [[ -z "$_rc_pane_id" && "$_rc_mode" != "launch" ]]; then
        _rc_pane_id="${HERDR_PANE_ID:-}"
    fi

    if [[ -n "$_rc_pane_id" ]]; then
        _rc_pane_json="$(herdr_cmd pane get "$_rc_pane_id" 2>/dev/null || true)"
        json_extract_fields "$_rc_pane_json" \
            "result.pane.foreground_cwd" _rc_fg_cwd \
            "result.pane.cwd" _rc_pane_cwd || true
    fi

    local -a _rc_cands=("$_rc_fg_cwd" "$_rc_pane_cwd" "$_rc_ctx_pane_cwd" "$_rc_wt_cwd" "$_rc_ws_cwd")
    local -a _rc_is_pane=(1 1 1 0 0)
    local _rc_i=0
    for _rc_i in "${!_rc_cands[@]}"; do
        _rc_cand="${_rc_cands[$_rc_i]}"
        [[ -n "$_rc_cand" ]] || continue
        if contains_ufffd "$_rc_cand"; then
            if [[ "${_rc_is_pane[$_rc_i]}" == "1" ]] && verify_ufffd_cwd "$_rc_pane_id" "$_rc_cand" && [[ -d "$_rc_cand" ]]; then
                _rc_out="$_rc_cand"
                return 0
            fi
            echo "frn: refusing ambiguous directory containing U+FFFD replacement character; non-UTF-8 paths cannot be verified through Herdr JSON" >&2
            return 1
        fi
        if [[ -d "$_rc_cand" ]]; then
            if [[ "$_rc_cand" == /* ]]; then
                _rc_out="$_rc_cand"
            else
                realpath_dir _rc_out "$_rc_cand"
            fi
            return 0
        fi
    done

    echo "frn: could not determine target directory from Herdr context" >&2
    return 1
}

_open_split_under_lock() {
    local _osl_ctx="$1" _osl_ws="$2" _osl_tab="$3"
    if [[ -z "$_osl_ws" || -z "$_osl_tab" || $LOCK_HELD -ne 1 || "$LOCK_SCOPE_KEY" != "${_osl_ws}"$'\x1f'"${_osl_tab}" ]]; then
        echo "frn: split open requires an active lock for workspace_id and tab_id" >&2
        exit 1
    fi

    local _osl_cwd="" _osl_pref_pane="" _osl_target_pane="" _osl_panes_json="" _osl_t_rc=0

    if [[ -n "$_osl_ctx" ]]; then
        if ! json_extract_fields "$_osl_ctx" "focused_pane_id" _osl_pref_pane; then
            echo "frn: invalid Herdr plugin context JSON" >&2
            exit 1
        fi
    fi
    [[ -n "$_osl_pref_pane" ]] || _osl_pref_pane="${HERDR_PANE_ID:-}"

    if ! _osl_panes_json="$(herdr_cmd pane list --workspace "$_osl_ws" 2>/dev/null)"; then
        echo "frn: failed to list panes for workspace ${_osl_ws}" >&2
        exit 1
    fi
    resolve_target_pane_in_tab _osl_target_pane "$_osl_panes_json" "$_osl_ws" "$_osl_tab" "$_osl_pref_pane" || _osl_t_rc=$?
    if [[ $_osl_t_rc -eq 1 ]]; then
        echo "frn: tab ${_osl_tab} has no surviving target pane; retry in the active tab" >&2
        exit 1
    elif [[ $_osl_t_rc -ne 0 || -z "$_osl_target_pane" ]]; then
        echo "frn: unexpected pane list response for workspace ${_osl_ws}" >&2
        exit 1
    fi

    resolve_cwd _osl_cwd action

    local -a _osl_args=(
        plugin pane open
        --plugin "$PLUGIN_ID"
        --entrypoint split
        --placement split
        --cwd "$_osl_cwd"
        --env "FRN_HERDR_CWD_SET=1"
        --focus
        --direction right
        --target-pane "$_osl_target_pane"
    )

    local _osl_json=""
    _osl_json="$(herdr_cmd "${_osl_args[@]}")"
    printf '%s\n' "$_osl_json"

    local _o_plugin="" _o_entry="" _o_pane="" _o_term="" _o_ws="" _o_tab=""
    if ! parse_plugin_pane_fields "$_osl_json" _o_plugin _o_entry _o_pane _o_term _o_ws _o_tab; then
        echo "frn: unexpected plugin pane open response" >&2
        exit 1
    fi

    if [[ "$_o_plugin" != "$PLUGIN_ID" || "$_o_entry" != "split" || -z "$_o_pane" || -z "$_o_term" ]]; then
        echo "frn: unexpected plugin pane open response" >&2
        exit 1
    fi

    if [[ "$_o_ws" != "$_osl_ws" || "$_o_tab" != "$_osl_tab" ]]; then
        echo "frn: opened split pane ${_o_pane} in unexpected scope (${_o_ws:-unknown}/${_o_tab:-unknown}, expected ${_osl_ws}/${_osl_tab}); close manually with Ctrl-Q" >&2
        exit 1
    fi

    if ! write_split_state "$_osl_ws" "$_osl_tab" "$_o_pane" "$_o_term"; then
        echo "frn: opened split pane ${_o_pane} but failed to record toggle state in ${STATE_DIR}; close it manually with Ctrl-Q" >&2
        exit 1
    fi
    wait_for_split_ready "$_osl_ws" "$_osl_tab" "$_o_pane" "$_o_term"
}

open_pane() {
    local _op_mode="$1" _op_ctx="${HERDR_PLUGIN_CONTEXT_JSON:-}"
    require_json_parser

    if [[ "$_op_mode" != "split" ]]; then
        local _op_cwd=""
        resolve_cwd _op_cwd action
        exec "$HERDR_BIN" plugin pane open --plugin "$PLUGIN_ID" --entrypoint "$_op_mode" --placement "$_op_mode" --cwd "$_op_cwd" --env "FRN_HERDR_CWD_SET=1" --focus
    fi

    local _op_target_pane="" _op_ws="" _op_tab=""
    if [[ -n "$_op_ctx" ]]; then
        if ! json_extract_fields "$_op_ctx" \
            "focused_pane_id" _op_target_pane \
            "workspace_id" _op_ws \
            "tab_id" _op_tab; then
            echo "frn: invalid Herdr plugin context JSON" >&2
            exit 1
        fi
    fi
    [[ -n "$_op_target_pane" ]] || _op_target_pane="${HERDR_PANE_ID:-}"
    [[ -n "$_op_ws" ]] || _op_ws="${HERDR_WORKSPACE_ID:-}"
    [[ -n "$_op_tab" ]] || _op_tab="${HERDR_TAB_ID:-}"

    if [[ ( -z "$_op_ws" || -z "$_op_tab" ) && -n "$_op_target_pane" ]]; then
        local _op_pjson="" _op_pws="" _op_ptab=""
        _op_pjson="$(herdr_cmd pane get "$_op_target_pane" 2>/dev/null || true)"
        if [[ -n "$_op_pjson" ]] && json_extract_fields "$_op_pjson" \
            "result.pane.workspace_id" _op_pws \
            "result.pane.tab_id" _op_ptab; then
            if [[ -n "$_op_ws" && -n "$_op_pws" && "$_op_ws" != "$_op_pws" ]]; then
                echo "frn: workspace_id mismatch for pane ${_op_target_pane}" >&2
                exit 1
            fi
            if [[ -n "$_op_tab" && -n "$_op_ptab" && "$_op_tab" != "$_op_ptab" ]]; then
                echo "frn: tab_id mismatch for pane ${_op_target_pane}" >&2
                exit 1
            fi
            [[ -n "$_op_ws" ]] || _op_ws="$_op_pws"
            [[ -n "$_op_tab" ]] || _op_tab="$_op_ptab"
        fi
    fi

    if [[ -z "$_op_ws" || -z "$_op_tab" ]]; then
        echo "frn: open requires workspace_id and tab_id in Herdr context" >&2
        exit 1
    fi

    acquire_tab_lock "$_op_ws" "$_op_tab" || exit 1
    _open_split_under_lock "$_op_ctx" "$_op_ws" "$_op_tab"
}

toggle_split() {
    local _tg_ctx="${HERDR_PLUGIN_CONTEXT_JSON:-}" _tg_ws="" _tg_tab=""
    require_json_parser
    if [[ -n "$_tg_ctx" ]]; then
        if ! json_extract_fields "$_tg_ctx" \
            "workspace_id" _tg_ws \
            "tab_id" _tg_tab; then
            echo "frn: invalid Herdr plugin context JSON" >&2
            exit 1
        fi
    fi
    [[ -n "$_tg_ws" ]] || _tg_ws="${HERDR_WORKSPACE_ID:-}"
    [[ -n "$_tg_tab" ]] || _tg_tab="${HERDR_TAB_ID:-}"

    if [[ -z "$_tg_ws" || -z "$_tg_tab" ]]; then
        echo "frn: toggle requires workspace_id and tab_id in Herdr context" >&2
        exit 1
    fi

    acquire_tab_lock "$_tg_ws" "$_tg_tab" || exit 1

    local _tg_sfile="" _rec_pane="" _rec_term="" _rss_rc=0
    state_file_path _tg_sfile "$_tg_ws" "$_tg_tab"

    read_split_state _rec_pane _rec_term "$_tg_sfile" "$_tg_ws" "$_tg_tab" || _rss_rc=$?
    if [[ $_rss_rc -eq 1 ]]; then
        _open_split_under_lock "$_tg_ctx" "$_tg_ws" "$_tg_tab"
        return 0
    elif [[ $_rss_rc -ne 0 ]]; then
        echo "frn: corrupt split state at ${_tg_sfile}; remove it and close any open frn split manually with Ctrl-Q" >&2
        exit 1
    fi

    local _panes_json="" _list_rc=0
    if ! _panes_json="$(herdr_cmd pane list --workspace "$_tg_ws" 2>/dev/null)"; then
        echo "frn: failed to list panes for workspace ${_tg_ws}" >&2
        exit 1
    fi
    check_pane_in_list "$_panes_json" "$_tg_ws" "$_tg_tab" "$_rec_pane" "$_rec_term" || _list_rc=$?
    if [[ $_list_rc -eq 1 ]]; then
        remove_split_state "$_tg_sfile"
        _open_split_under_lock "$_tg_ctx" "$_tg_ws" "$_tg_tab"
        return 0
    elif [[ $_list_rc -ne 0 ]]; then
        echo "frn: unexpected pane list response for workspace ${_tg_ws}" >&2
        exit 1
    fi

    local _frn_bin="${PLUGIN_ROOT}/bin/frn" _expected_real=""
    if [[ ! -f "$_frn_bin" || ! -x "$_frn_bin" ]]; then
        echo "frn: executable not found at ${_frn_bin}; refusing toggle" >&2
        exit 1
    fi
    realpath_file _expected_real "$_frn_bin"

    local _pinfo_json=""
    if ! _pinfo_json="$(herdr_cmd pane process-info --pane "$_rec_pane" 2>/dev/null)"; then
        echo "frn: failed to inspect foreground process for ${_rec_pane}; refusing toggle" >&2
        exit 1
    fi
    if ! check_fg_is_plugin_frn "$_pinfo_json" "$_expected_real"; then
        echo "frn: pane ${_rec_pane} is not running ${_frn_bin}; refusing to send Ctrl+q" >&2
        exit 1
    fi

    local _focus_json="" _focus_rc=0
    _focus_json="$(herdr_cmd plugin pane focus "$_rec_pane" 2>&1)" || _focus_rc=$?
    if [[ $_focus_rc -ne 0 ]]; then
        if [[ "$_focus_json" == *"plugin_pane_not_found"* ]]; then
            remove_split_state "$_tg_sfile"
        fi
        echo "frn: plugin pane focus failed for ${_rec_pane}; refusing to send Ctrl+q" >&2
        exit 1
    fi

    local _f_plugin="" _f_entry="" _f_pane="" _f_term="" _f_ws="" _f_tab=""
    if ! parse_plugin_pane_fields "$_focus_json" _f_plugin _f_entry _f_pane _f_term _f_ws _f_tab \
        || [[ "$_f_plugin" != "$PLUGIN_ID" \
        || "$_f_entry" != "split" \
        || "$_f_pane" != "$_rec_pane" \
        || "$_f_term" != "$_rec_term" \
        || "$_f_ws" != "$_tg_ws" \
        || "$_f_tab" != "$_tg_tab" ]]; then
        echo "frn: plugin pane ownership mismatch for ${_rec_pane}; refusing to send Ctrl+q" >&2
        exit 1
    fi

    if ! herdr_cmd pane send-keys "$_rec_pane" Ctrl+q; then
        echo "frn: failed to send Ctrl+q to ${_rec_pane}" >&2
        exit 1
    fi

    # Wait briefly inside the lock so clean closes clear state before queued toggles,
    # while dirty prompts keep the pane and state record intact.
    local _we_max_ticks=16
    if [[ "$JSON_TOOL" == "python3" ]]; then
        _we_max_ticks=10
    fi
    local _we_i=0 _we_plist="" _we_lrc=0
    for ((_we_i = 0; _we_i < _we_max_ticks; _we_i++)); do
        sleep_25ms
        if _we_plist="$(herdr_cmd pane list --workspace "$_tg_ws" 2>/dev/null)"; then
            _we_lrc=0
            check_pane_in_list "$_we_plist" "$_tg_ws" "$_tg_tab" "$_rec_pane" "$_rec_term" || _we_lrc=$?
            if [[ $_we_lrc -eq 1 ]]; then
                remove_split_state "$_tg_sfile"
                return 0
            fi
        fi
    done
    return 0
}

case "$ACTION" in
    launch)
        frn_bin="${PLUGIN_ROOT}/bin/frn"
        if [[ ! -f "$frn_bin" || ! -x "$frn_bin" ]]; then
            echo "frn: binary not found at ${frn_bin}; run: bash \"${PLUGIN_ROOT}/contrib/herdr-install.sh\"" >&2
            exit 1
        fi
        if [[ "${FRN_HERDR_CWD_SET:-0}" != "1" ]]; then
            realpath_dir pwd_real "$PWD"
            realpath_dir plugin_real "$PLUGIN_ROOT"
            if [[ "$pwd_real" == "$plugin_real" ]]; then
                require_json_parser
                resolve_cwd target_cwd launch
                if [[ "$target_cwd" != /* ]]; then
                    target_cwd="./${target_cwd}"
                fi
                cd -- "$target_cwd"
            fi
        fi
        exec "$frn_bin"
        ;;
    open) open_pane split ;;
    overlay) open_pane overlay ;;
    toggle) toggle_split ;;
    *) echo "frn: unknown action '${ACTION}' (expected: launch | open | overlay | toggle)" >&2; exit 2 ;;
esac
