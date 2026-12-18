#!/usr/bin/env bash
# Herdr [[build]] installer for frn (downloads and SHA-256 verifies the Linux x86_64 release binary).
set -euo pipefail
CDPATH=""

FRN_VERSION="0.1.7"
ASSET="frn-v${FRN_VERSION}-x86_64-linux-gnu.tar.gz"
MEMBER="frn-v${FRN_VERSION}-x86_64-linux-gnu/frn"
BASE_URL="https://github.com/Quigleybits/frn/releases/download/v${FRN_VERSION}"

for tool in uname curl tar gzip sha256sum install mktemp mkdir mv rm dirname; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "frn: required tool not found on PATH: ${tool}" >&2
        exit 1
    fi
done

os="$(uname -s)"
arch="$(uname -m)"
if [[ "$os" != "Linux" || "$arch" != "x86_64" ]]; then
    echo "frn: pre-built plugin binaries are available for Linux x86_64 only (found ${os} ${arch})." >&2
    echo "frn: for an unverified standalone source build outside this plugin, try: cargo install frn --locked" >&2
    exit 1
fi

if [[ -n "${HERDR_PLUGIN_ROOT:-}" ]]; then
    if [[ "$HERDR_PLUGIN_ROOT" == /* ]]; then
        PLUGIN_ROOT="$HERDR_PLUGIN_ROOT"
    else
        pwd_raw="$(pwd -P && printf '.')"
        pwd_raw="${pwd_raw%.}"
        pwd_clean="${pwd_raw%$'\n'}"
        PLUGIN_ROOT="${pwd_clean%/}/${HERDR_PLUGIN_ROOT}"
    fi
else
    script_dir="$(dirname -- "${BASH_SOURCE[0]}")"
    if [[ "$script_dir" != /* ]]; then
        script_dir="./${script_dir}"
    fi
    root_raw="$(cd -- "${script_dir}/.." && pwd -P && printf '.')"
    root_raw="${root_raw%.}"
    PLUGIN_ROOT="${root_raw%$'\n'}"
fi
BIN_DIR="${PLUGIN_ROOT}/bin"

STAGE="$(mktemp -d)"
TMP_BIN=""
cleanup() {
    if [[ -n "$STAGE" && -e "$STAGE" ]]; then
        rm -rf -- "$STAGE"
    fi
    if [[ -n "$TMP_BIN" && -e "$TMP_BIN" ]]; then
        rm -f -- "$TMP_BIN"
    fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

CURL_OPTS=(
    -q
    --proto '=https'
    --proto-redir '=https'
    --tlsv1.2
    --connect-timeout 15
    --max-time 60
    -fsSL
    --retry 3
    --retry-delay 2
)

curl "${CURL_OPTS[@]}" -o "${STAGE}/${ASSET}" "${BASE_URL}/${ASSET}"
curl "${CURL_OPTS[@]}" -o "${STAGE}/SHA256SUMS" "${BASE_URL}/SHA256SUMS"

valid_expected=""
matches=0
while IFS= read -r line || [[ -n "$line" ]]; do
    line="${line%$'\r'}"
    if [[ "$line" =~ ^([^[:space:]]+)[[:space:]]+\*?(.+)$ ]] && [[ "${BASH_REMATCH[2]}" == "$ASSET" ]]; then
        matches=$((matches + 1))
        if [[ "$line" =~ ^([0-9a-f]{64})[[:space:]][[:space:]\*](.+)$ ]] && [[ "${BASH_REMATCH[2]}" == "$ASSET" ]]; then
            valid_expected="${BASH_REMATCH[1]}"
        fi
    fi
done < "${STAGE}/SHA256SUMS"

if [[ $matches -ne 1 || -z "$valid_expected" ]]; then
    echo "frn: could not find unique valid SHA-256 entry for ${ASSET} in SHA256SUMS" >&2
    exit 1
fi
expected="$valid_expected"

sha_out="$(sha256sum < "${STAGE}/${ASSET}")"
actual=""
read -r actual _ <<< "$sha_out"
if [[ ! "$actual" =~ ^[0-9a-f]{64}$ || "$actual" != "$expected" ]]; then
    echo "frn: SHA-256 mismatch for ${ASSET} (expected ${expected}, got ${actual})" >&2
    exit 1
fi

names_out="$(tar --no-recursion --no-wildcards -tzf "${STAGE}/${ASSET}" -- "$MEMBER")"
name_count=0
matched_name=""
while IFS= read -r entry || [[ -n "$entry" ]]; do
    [[ -n "$entry" ]] || continue
    matched_name="$entry"
    name_count=$((name_count + 1))
done <<< "$names_out"
if [[ $name_count -ne 1 || "$matched_name" != "$MEMBER" ]]; then
    echo "frn: unexpected archive member list for ${MEMBER}" >&2
    exit 1
fi

listing_out="$(tar --no-recursion --no-wildcards -tvzf "${STAGE}/${ASSET}" -- "$MEMBER")"
listing_count=0
listing_line=""
while IFS= read -r entry || [[ -n "$entry" ]]; do
    [[ -n "$entry" ]] || continue
    listing_line="$entry"
    listing_count=$((listing_count + 1))
done <<< "$listing_out"
if [[ $listing_count -ne 1 || "$listing_line" != -* || "$listing_line" == *" -> "* || "$listing_line" == *" link to "* || "$listing_line" != *" ${MEMBER}" ]]; then
    echo "frn: unexpected archive entry for ${MEMBER}" >&2
    exit 1
fi

tar --no-recursion --no-wildcards -xOzf "${STAGE}/${ASSET}" -- "$MEMBER" > "${STAGE}/frn"
if [[ ! -f "${STAGE}/frn" || -L "${STAGE}/frn" || ! -s "${STAGE}/frn" ]]; then
    echo "frn: extracted binary is missing or invalid" >&2
    exit 1
fi

mkdir -p -- "$BIN_DIR"
TMP_BIN="$(mktemp -- "${BIN_DIR}/.frn.tmp.XXXXXX")"
install -m 0755 -- "${STAGE}/frn" "$TMP_BIN"

version_out="$("$TMP_BIN" --version)"
if [[ "$version_out" != "frn ${FRN_VERSION}" ]]; then
    echo "frn: unexpected version output: ${version_out}" >&2
    exit 1
fi

mv -fT -- "$TMP_BIN" "${BIN_DIR}/frn"
TMP_BIN=""

if [[ ! -f "${BIN_DIR}/frn" || ! -x "${BIN_DIR}/frn" ]]; then
    echo "frn: installed path is not a regular executable: ${BIN_DIR}/frn" >&2
    exit 1
fi

echo "frn: installed ${version_out} -> ${BIN_DIR}/frn"
