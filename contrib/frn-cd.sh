# frn cd-on-exit helper for bash and zsh.
# Source this file from ~/.bashrc or ~/.zshrc, then run `f [PATH]`.
# When frn quits cleanly with Ctrl-Q, the shell changes to the last tree root.
# If frn fails, the shell stays where it is and f returns frn's exit status.
# If cd fails after a clean frn exit, the shell prints the cd error and f returns its status.
f() {
  local tmpdir tmp dir rc rm_rc rm_out self_pid k v sigcgt sigign have_ih old_int old_term old_hup old_traps old_fns restore
  tmpdir=
  tmp=
  dir=
  rm_rc=0
  rm_out=
  old_int=
  old_term=
  old_hup=
  have_ih=0
  if [ -n "${ZSH_VERSION-}" ]; then
    setopt localtraps
    zmodload -F zsh/system p:sysparams 2>/dev/null || true
    self_pid=${sysparams[pid]:-$(sh -c 'echo $PPID')}
    old_traps=$(builtin trap)
    old_fns=$(functions TRAPINT TRAPTERM TRAPHUP 2>/dev/null || true)
    restore='
      trap - INT TERM HUP
      if [ -n "$old_traps" ]; then eval "$old_traps"; fi
      if [ -n "$old_fns" ]; then eval "$old_fns"; fi
    '
    # Install all signal traps BEFORE `mktemp -d`, shield allocation and removal from process-group signals inside
    # their short-lived command substitutions (`trap '' INT TERM HUP`), and track removal completion via `$rm_out`
    # so cleanup runs at most once and never strands `$tmpdir`.
    trap 'if [ -n "$tmpdir" ] && [ -z "$rm_out" ]; then rm_out=$(trap "" INT TERM HUP; printf 1; command rm -rf -- "$tmpdir" >/dev/null || true); tmpdir=; fi; eval "$restore"; kill -INT "$self_pid"; return 130' INT
    trap 'if [ -n "$tmpdir" ] && [ -z "$rm_out" ]; then rm_out=$(trap "" INT TERM HUP; printf 1; command rm -rf -- "$tmpdir" >/dev/null || true); tmpdir=; fi; eval "$restore"; kill -TERM "$self_pid"; return 143' TERM
    trap 'if [ -n "$tmpdir" ] && [ -z "$rm_out" ]; then rm_out=$(trap "" INT TERM HUP; printf 1; command rm -rf -- "$tmpdir" >/dev/null || true); tmpdir=; fi; eval "$restore"; kill -HUP "$self_pid"; return 129' HUP
    tmpdir=$(trap '' INT TERM HUP; command mktemp -d) || {
      eval "$restore"
      return 1
    }
    tmp="$tmpdir/cwd"
  else
    old_term=$(trap -p TERM)
    # In a Bash subshell, `trap -p` initially prints parent traps even though non-ignored traps are reset.
    # Inspect the subshell's real kernel signal masks for SIGTERM (bit 14 = 16384): if neither caught nor ignored,
    # any printed `old_term` is stale parent cache and must be treated as default. Installing our TERM trap first
    # then forces Bash to flush stale subshell trap strings for INT and HUP before we snapshot them.
    if [ "${BASH_SUBSHELL:-0}" -gt 0 ] && [ -n "$old_term" ] && [ -r "/proc/${BASHPID:-$$}/status" ]; then
      sigcgt=0
      sigign=0
      while IFS=: read -r k v; do
        case "$k" in
          SigCgt) sigcgt=$((16#${v//[[:space:]]/})) ;;
          SigIgn) sigign=$((16#${v//[[:space:]]/})) ;;
        esac
      done < "/proc/${BASHPID:-$$}/status"
      if (( ((sigcgt | sigign) & 16384) == 0 )); then
        old_term=
      fi
    fi
    restore='
      if [ "$have_ih" -eq 1 ]; then
        if [ -n "$old_int" ]; then eval "$old_int"; else trap - INT; fi
        if [ -n "$old_hup" ]; then eval "$old_hup"; else trap - HUP; fi
      fi
      if [ -n "$old_term" ]; then eval "$old_term"; else trap - TERM; fi
    '
    # Install all signal traps BEFORE `mktemp -d`, shield allocation and removal from process-group signals inside
    # their short-lived command substitutions (`trap '' INT TERM HUP`), and track removal completion via `$rm_out`
    # so cleanup runs at most once and never strands `$tmpdir`.
    trap 'if [ -n "$tmpdir" ] && [ -z "$rm_out" ]; then rm_out=$(trap "" INT TERM HUP; printf 1; command rm -rf -- "$tmpdir" >/dev/null || true); tmpdir=; fi; eval "$restore"; kill -TERM "${BASHPID:-$$}"; return 143' TERM
    old_int=$(trap -p INT)
    old_hup=$(trap -p HUP)
    have_ih=1
    trap 'if [ -n "$tmpdir" ] && [ -z "$rm_out" ]; then rm_out=$(trap "" INT TERM HUP; printf 1; command rm -rf -- "$tmpdir" >/dev/null || true); tmpdir=; fi; eval "$restore"; kill -INT "${BASHPID:-$$}"; return 130' INT
    trap 'if [ -n "$tmpdir" ] && [ -z "$rm_out" ]; then rm_out=$(trap "" INT TERM HUP; printf 1; command rm -rf -- "$tmpdir" >/dev/null || true); tmpdir=; fi; eval "$restore"; kill -HUP "${BASHPID:-$$}"; return 129' HUP
    tmpdir=$(trap '' INT TERM HUP; command mktemp -d) || {
      eval "$restore"
      return 1
    }
    tmp="$tmpdir/cwd"
  fi
  # frn runs inside a list, so `set -e` cannot end the shell before the cleanup.
  # Duplicate `--write-cwd` flags in "$@" are rejected by frn itself.
  command frn --write-cwd "$tmp" "$@" || {
    rc=$?
    if [ -n "$tmpdir" ] && [ -z "$rm_out" ]; then
      rm_out=$(trap '' INT TERM HUP; printf 1; command rm -rf -- "$tmpdir" >/dev/null) || :
      tmpdir=
    fi
    eval "$restore"
    return "$rc"
  }
  # The sentinel keeps trailing newlines, which are legal in a folder name and which $(...) would remove.
  # Flags like `--version` or `--help` exit 0 without writing `$tmp`, so only read when the file exists.
  if [ -f "$tmp" ]; then
    dir=$(cat -- "$tmp" && printf x) || {
      if [ -n "$tmpdir" ] && [ -z "$rm_out" ]; then
        rm_out=$(trap '' INT TERM HUP; printf 1; command rm -rf -- "$tmpdir" >/dev/null) || :
        tmpdir=
      fi
      eval "$restore"
      return 1
    }
  fi
  if [ -n "$tmpdir" ] && [ -z "$rm_out" ]; then
    rm_rc=0
    rm_out=$(trap '' INT TERM HUP; printf 1; command rm -rf -- "$tmpdir" >/dev/null) || rm_rc=$?
    tmpdir=
  fi
  eval "$restore"
  if [ "$rm_rc" -ne 0 ]; then
    return "$rm_rc"
  fi
  dir=${dir%x}
  if [ -n "$dir" ]; then
    [ "$dir" = - ] && dir=./-
    cd -- "$dir"
  fi
}
