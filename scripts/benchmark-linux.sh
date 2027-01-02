#!/usr/bin/env bash
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
if [[ -z "${OXIDE_BENCH_X11:-}" ]]; then
    command -v xvfb-run >/dev/null
    exec xvfb-run -a -s '-screen 0 1510x980x24 -nolisten tcp' env -u WAYLAND_DISPLAY -u WAYLAND_SOCKET \
        XDG_SESSION_TYPE=x11 OXIDE_BENCH_X11=1 bash "$0" "$@"
fi
cd "$root"
if ! command -v cargo >/dev/null && [[ -x "${HOME}/.cargo/bin/cargo" ]]; then
    export PATH="${HOME}/.cargo/bin:$PATH"
fi
for tool in xdotool timeout git rg awk; do
    command -v "$tool" >/dev/null || { echo "Missing benchmark dependency $tool" >&2; exit 2; }
done
target=${CARGO_TARGET_DIR:-target}
if [[ "$target" != /* ]]; then target="$root/$target"; fi
if [[ "${OXIDE_BENCH_SKIP_BUILD:-}" != 1 ]]; then
    cargo build --locked --release --bin oxide --bin oxide-mock-agent
fi
binary=${OXIDE_BIN:-"$target/release/oxide"}
fixture="$target/release/oxide-mock-agent"
[[ -x "$binary" && -x "$fixture" ]] || { echo 'Build both release binaries first.' >&2; exit 2; }

scratch=$(mktemp -d)
pid=
window=
cleanup() {
    if [[ -n "$pid" ]]; then
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
    fi
    rm -rf -- "$scratch"
}
trap cleanup EXIT
trap 'exit 130' INT TERM
export HISTFILE=/dev/null
export LC_ALL=C.UTF-8
idle=${OXIDE_BENCH_IDLE_SECONDS:-20}
project="$scratch/project"
large="$scratch/large"
mkdir "$project" "$large"
git -C "$project" init -q -b main
for i in $(seq -w 1 120); do
    printf 'fn work() -> u32 { 42 }\n// benchmark-marker %s\n' "$i" > "$project/file-$i.rs"
done
git -C "$project" add -- .
git -C "$project" -c user.name='Oxide Benchmark' -c user.email=fixture@example.invalid commit -qm 'Fixture'
for d in $(seq -w 1 40); do
    mkdir "$large/group-$d"
    for i in $(seq -w 1 300); do
        printf 'large-workspace-benchmark\n' > "$large/group-$d/file-$i.txt"
    done
done

printf 'OS %s\n' "$(. /etc/os-release; printf '%s' "$PRETTY_NAME")"
printf 'Kernel %s\n' "$(uname -r)"
printf 'CPU %s\n' "$(awk -F': ' '/model name/{print $2; exit}' /proc/cpuinfo)"
printf 'Renderer %s\n' "$(glxinfo -B 2>/dev/null | awk -F': ' '/OpenGL renderer/{print $2; exit}' || true)"
printf 'Executable %s bytes\n' "$(stat -c '%s' "$binary")"
printf 'Idle sample %s seconds\n' "$idle"

start() {
    local state=$1
    shift
    mkdir -p "$state"
    # Keep idle and editor samples separate from the terminal workload below.
    if [[ ! -e "$state/preferences.json" ]]; then
        printf '{"terminal_on_startup":false,"check_for_app_updates":false}\n' > "$state/preferences.json"
    fi
    local begin end
    begin=$(date +%s%N)
    OXIDE_STATE_DIR="$state" "$binary" "$@" >"$scratch/oxide.log" 2>&1 &
    pid=$!
    window=
    for _ in $(seq 1 400); do
        window=$(xdotool search --all --onlyvisible --pid "$pid" --name Oxide | head -n1) || true
        [[ -z "$window" ]] || break
        sleep .02
    done
    if [[ -z "$window" ]]; then
        cat "$scratch/oxide.log" >&2
        echo 'Could not find the Oxide window' >&2
        exit 1
    fi
    end=$(date +%s%N)
    startup=$(((end - begin) / 1000000))
    xdotool windowfocus "$window"
}

stop() {
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
    pid=
    sleep .16
}

pss_rss() {
    if [[ -r "/proc/$1/smaps_rollup" ]]; then
        awk '/^Pss:/{pss=$2} /^Rss:/{rss=$2} END{print pss+0,rss+0}' "/proc/$1/smaps_rollup" 2>/dev/null || echo '0 0'
    else
        echo '0 0'
    fi
}

sample() {
    local tag=$1 ide_pss ide_rss external_pss=0 external_rss=0 descendants=0 child child_pss child_rss
    read -r ide_pss ide_rss < <(pss_rss "$pid")
    local queue=("$pid")
    for ((index=0;index<${#queue[@]};index++)); do
        while read -r child; do
            [[ -n "$child" ]] || continue
            queue+=("$child")
            read -r child_pss child_rss < <(pss_rss "$child")
            external_pss=$((external_pss + child_pss))
            external_rss=$((external_rss + child_rss))
            descendants=$((descendants + 1))
        done < <(pgrep -P "${queue[index]}" || true)
    done
    printf '%-23s ide_pss=%s KiB ide_rss=%s KiB external_pss=%s KiB external_rss=%s KiB subprocesses=%d\n' \
        "$tag" "$ide_pss" "$ide_rss" "$external_pss" "$external_rss" "$descendants"
}

ticks() {
    local raw
    raw=$(<"/proc/$pid/stat")
    raw=${raw##*) }
    awk '{print $12+$13}' <<< "$raw"
}

idle_sample() {
    local name=$1 initial end before after hz
    hz=$(getconf CLK_TCK)
    before=$(date +%s%N)
    initial=$(ticks)
    sleep "$idle"
    end=$(ticks)
    after=$(date +%s%N)
    awk -v label="$name" -v ticks="$((end - initial))" -v h="$hz" -v ns="$((after - before))" \
        'BEGIN { printf "%-23s cpu_percent=%.3f\n", label "-idle", (100e9*ticks)/(h*ns) }'
    sample "$name"
}

press() { xdotool key --clearmodifiers "$@"; }
type_text() { xdotool type --clearmodifiers --delay 0 -- "$1"; }
click() { xdotool mousemove --window "$window" "$1" "$2" click 1; }
until_path() {
    local file=$1
    for _ in $(seq 1 80); do
        [[ -s "$file" ]] && return 0
        sleep .10
    done
    echo "Timed out waiting for ${file##*/}" >&2
    return 1
}

start "$scratch/empty"
sleep .55
stop
warm=()
for _ in 1 2 3; do
    start "$scratch/empty"
    warm+=("$startup")
    sleep .45
    if [[ "${#warm[@]}" == 3 ]]; then idle_sample empty; fi
    stop
done
printf 'Warm window ready %s ms (median of %s ms)\n' "$(printf '%s\n' "${warm[@]}" | sort -n | sed -n '2p')" "${warm[*]}"

start "$scratch/project-state" "$project"
sleep .85
idle_sample workspace
for i in $(seq -w 1 12); do
    press ctrl+p
    sleep .15
    type_text "file-0$i.rs"
    sleep .15
    press Return
    sleep .13
    press ctrl+w
done
sleep .55
sample repeated-open-close

press ctrl+grave
sleep .45
type_text "seq 1 20000; printf done > terminal-marker"
press Return
until_path "$project/terminal-marker"
sleep .55
sample terminal-20000-lines
for i in $(seq 1 4); do
    press ctrl+shift+grave
    sleep .16
    type_text "printf done > terminal-tab-$i; exit"
    press Return
    until_path "$project/terminal-tab-$i"
done
sample terminal-repeated-tabs
stop

start "$scratch/large-state" "$large"
sleep .8
sample large-12000-files
press ctrl+p
sleep .65
type_text 'group-40/file-299.txt'
sleep .4
press Return
sleep .5
sample large-quick-open
press ctrl+shift+f
sleep .35
type_text 'large-workspace-benchmark'
sleep .65
sample large-search
stop

state="$scratch/agent-state"
mkdir -p "$state"
printf '{"trusted":["%s"],"terminal_on_startup":false,"check_for_app_updates":false}\n' "$project" > "$state/preferences.json"
cat > "$state/config.toml" <<SETTINGS
[[agents]]
id = "codex"
name = "Benchmark fixture"
executable = "$fixture"
[[agents]]
id = "claude"
name = "Second fixture"
executable = "$fixture"
SETTINGS
start "$state" "$project"
sleep .55
for i in $(seq 1 5); do
    press ctrl+shift+a
    sleep .1
    type_text "flood $i"
    press Return
    for _ in $(seq 1 60); do
        if [[ -s "$state/conversations.json" ]] &&
            rg -q "stream-end-$i" "$state/conversations.json"; then break; fi
        sleep .1
    done
    if [[ ! -s "$state/conversations.json" ]] ||
        ! rg -q "stream-end-$i" "$state/conversations.json"; then
        echo "Mock turn $i did not reach the transcript cache" >&2
        exit 1
    fi
    if [[ "$i" == 1 ]]; then sample agent-first-stream; fi
done
sample agent-repeated-stream
click 1000 58
sleep .24
click 973 116
sleep .20
click 1210 58
sleep .4
press ctrl+shift+a
sleep .1
type_text "second-profile-check"
press Return
for _ in $(seq 1 60); do
    if rg -q 'second-profile-check' "$state/conversations.json"; then break; fi
    sleep .1
done
rg -q 'second-profile-check' "$state/conversations.json"
rg -q '"agent":"claude"' "$state/conversations.json"
for _ in $(seq 1 4); do
    click 1000 58
    sleep .15
    click 973 88
    sleep .14
    click 1000 58
    sleep .15
    click 973 116
    sleep .14
done
sample agent-profile-switches
stop
start "$state" "$project"
sleep .5
click 965 116
for _ in $(seq 1 60); do
    if rg -q 'Replay reply' "$state/conversations.json"; then break; fi
    sleep .1
done
rg -q 'Replay reply' "$state/conversations.json"
sample agent-history-restore
stop
