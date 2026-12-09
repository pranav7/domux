#!/bin/sh
# Adds a machine to a scratch server and prints what the laptop then holds, so a link can be
# tried against a real host without touching your own server (docs/machines.md, decision 0069).
#
# Usage: scripts/dev/machine-check.sh [host]
#
#   host is an ssh host, localhost by default. The script starts a scratch server with its own
#   DOMUX_SOCKET, DOMUX_STATE_DIR and DOMUX_CONFIG_FILE under mktemp -d, runs
#   domux machine add <host>, prints domux machine list, domux api project.list and domux peek,
#   types echo machine-check into the first pane on the machine and reads it back, then stops the
#   scratch server and removes the directory, also when a step fails. With localhost it also
#   registers the far end's project with domux project add localhost:<path> and renames it.
#
#   With localhost, the far end is a second scratch server: an ssh wrapper runs this build's
#   domux link there with scratch settings of its own, so neither end is your server. The
#   wrapper runs nothing but domux link, so nothing is installed on this machine. Other names
#   for this machine, 127.0.0.1, ::1 and its host name, are refused: use localhost.
#
#   DOMUX_BIN names the binary, target/release/domux by default. DOMUX_SSH names the ssh to
#   run, ssh by default.
set -eu

host=localhost
for arg in "$@"; do
  case $arg in
    -h | --help)
      sed -n '2,19p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    -*)
      printf 'machine-check: unknown argument %s; run it with --help\n' "$arg" >&2
      exit 2
      ;;
    *) host=$arg ;;
  esac
done

# Another name for this machine would reach your own server at the far end, because only
# localhost gets the scratch far end. Host names compare without case, as ssh's do.
lower() { printf '%s' "$1" | tr '[:upper:]' '[:lower:]'; }
case $(lower "$host") in
  127.0.0.1 | ::1 | "$(lower "$(hostname)")" | "$(lower "$(hostname -s)")")
    printf 'machine-check: %s is this machine; run it with localhost, which keeps the far end a scratch server\n' "$host" >&2
    exit 2
    ;;
esac

root=$(cd "$(dirname "$0")/../.." && pwd)
bin=${DOMUX_BIN:-target/release/domux}
case $bin in
  /*) ;;
  *) bin="$root/$bin" ;;
esac
if [ ! -x "$bin" ]; then
  printf 'machine-check: %s is not built; run cargo build --release first\n' "$bin" >&2
  exit 1
fi

scratch=$(mktemp -d)
far="$scratch/far"

# What every domux in this script reads, so none of them reaches your server. Set before the
# trap, so the cleanup it runs never stops your server either.
DOMUX_SOCKET="$scratch/domux.sock"
DOMUX_STATE_DIR="$scratch/state"
DOMUX_CONFIG_FILE="$scratch/domux.toml"
export DOMUX_SOCKET DOMUX_STATE_DIR DOMUX_CONFIG_FILE
unset DOMUX_TAB DOMUX_PANE DOMUX_WORKSPACE

# Stops each scratch server that may be running and removes the directory.
cleanup() {
  "$bin" server stop >/dev/null 2>&1 || true
  if [ -d "$far" ]; then
    DOMUX_SOCKET="$far/domux.sock" DOMUX_STATE_DIR="$far/state" \
      DOMUX_CONFIG_FILE="$far/domux.toml" "$bin" server stop >/dev/null 2>&1 || true
  fi
  rm -rf "$scratch"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

printf '[terminal]\nshell = "/bin/sh"\n' >"$DOMUX_CONFIG_FILE"
mkdir -p "$scratch/laptop"

if [ "$host" = localhost ]; then
  mkdir -p "$far/machine-check"
  printf '[terminal]\nshell = "/bin/sh"\n' >"$far/domux.toml"
  wrapper="$scratch/ssh"
  # The wrapper keeps the options and the host the server gives ssh, and replaces the machine
  # command with this build's domux link against the far scratch server. Anything other than
  # a link, such as the install line, is refused.
  cat >"$wrapper" <<'EOF'
#!/bin/sh
set -eu
n=$#
value=no
found=no
rest=
while [ "$n" -gt 0 ]; do
  arg=$1
  shift
  n=$((n - 1))
  if [ "$found" = yes ]; then
    rest="$rest $arg"
    continue
  fi
  set -- "$@" "$arg"
  if [ "$value" = yes ]; then
    value=no
    continue
  fi
  case $arg in
    -o) value=yes ;;
    -*) ;;
    *) found=yes ;;
  esac
done
case $rest in
  *" link") ;;
  *)
    echo "machine-check: the localhost wrapper runs only domux link, not:$rest" >&2
    exit 1
    ;;
esac
EOF
  printf '%s\n' "exec '${DOMUX_SSH:-ssh}' \"\$@\" \"cd '$far/machine-check' && DOMUX_SOCKET='$far/domux.sock' DOMUX_STATE_DIR='$far/state' DOMUX_CONFIG_FILE='$far/domux.toml' exec '$bin' link\"" >>"$wrapper"
  chmod +x "$wrapper"
  DOMUX_SSH=$wrapper
  export DOMUX_SSH
fi

cd "$scratch/laptop"
"$bin" server start
"$bin" machine add "$host"
if [ "$host" = localhost ]; then
  # A server that domux link started registers nothing (decision 0072), so the far end gets its
  # project from here, through project add with host:path.
  printf '\n$ domux project add %s:%s\n' "$host" "$far/machine-check"
  "$bin" project add "$host:$far/machine-check"
fi
for step in "machine list" "api project.list" "peek"; do
  printf '\n$ domux %s\n' "$step"
  # shellcheck disable=SC2086 # each step is words to split
  "$bin" $step
done

# The value of field $3 in the object whose field $1 is $2, read from the pretty JSON domux api
# prints: one field to a line, in the order of their names, so an object's id comes before its
# project and its machine.
value_where() {
  awk -v key="\"$1\":" -v want="$2" -v field="\"$3\":" '
    function value(line) { sub(/^[^:]*: "/, "", line); sub(/",?$/, "", line); return line }
    $1 == field { last = value($0) }
    $1 == key && value($0) == want { print last; exit }'
}

# The first pane on the machine, in this machine's ids: the focused pane of the first tab of the
# machine's first workspace.
project=$("$bin" api project.list | value_where machine "$host" id)
workspace=$("$bin" api workspace.list | value_where project "$project" id)
pane=$("$bin" api tab.list "{\"workspace\": \"$workspace\"}" | awk '$1 == "\"focused\":" { gsub(/[",]/, "", $2); print $2; exit }')
if [ -z "$pane" ]; then
  printf 'machine-check: %s has no pane this machine can see\n' "$host" >&2
  exit 1
fi

printf '\n$ domux pane send-text (%s on %s)\n' "$pane" "$host"
DOMUX_PANE=$pane "$bin" pane send-text 'echo machine-check
'
tries=0
until DOMUX_PANE=$pane "$bin" pane read | grep -q '^machine-check *$'; do
  tries=$((tries + 1))
  if [ "$tries" -ge 10 ]; then
    printf 'machine-check: %s never printed machine-check; its screen:\n' "$pane" >&2
    DOMUX_PANE=$pane "$bin" pane read >&2
    exit 1
  fi
  sleep 1
done
printf '\n$ domux pane read (%s on %s)\n' "$pane" "$host"
DOMUX_PANE=$pane "$bin" pane read --lines 5

if [ "$host" = localhost ]; then
  # A rename runs on the machine, so the far server's own list shows the new name.
  printf '\n$ domux project rename %s machine-check-renamed\n' "$project"
  "$bin" project rename "$project" machine-check-renamed
  printf '\n$ domux project list (on the far server)\n'
  DOMUX_SOCKET="$far/domux.sock" DOMUX_STATE_DIR="$far/state" \
    DOMUX_CONFIG_FILE="$far/domux.toml" "$bin" project list
fi
