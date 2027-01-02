#!/bin/zsh
# Reaches the installed Plugin Host in the system's Audio Unit process, where Logic runs it, and
# swaps its effect there. That process may run in Apple's AUHostingService sandbox, which refuses a
# listening port. Run from the repo's root after bundle.sh.
set -e
T=$(mktemp -d)
RUSE=${RUSE_MCP:-target/release/ruse-mcp}
clang -fobjc-arc -framework AudioToolbox -framework Foundation "$(dirname "$0")/hosted.m" -o "$T/hosted"

# The system lists a component that was just installed only once it has scanned the folder.
for try in {1..12}; do
  auval -a 2>/dev/null | grep -q "aufx Phst Symb" && break
  (( try < 12 )) || { echo "the system doesn't list Plugin Host"; exit 1 }
  sleep 3
done

coproc "$T/hosted"
HOST=$!
trap 'kill $HOST 2>/dev/null; rm -rf "$T"' EXIT
read -t 60 -p line || { echo "Plugin Host did not open"; exit 1 }
echo "$line"
[[ $line == "opened 0" ]]
sleep 1
"$RUSE" call live_instances '{}' | tee "$T/list"
grep -q AUHostingService "$T/list" || { echo "no live control in the Audio Unit process"; tail -5 "$HOME/Library/Application Support/RUSE/live-control.log" 2>/dev/null; exit 1 }
ls "$HOME/Library/Application Support/RUSE/instances"
for unit in "aufx nbeq appl" "aufx dely appl" "aufx nbeq appl"; do
  for req in "{\"op\":\"load\",\"unit\":\"$unit\"" '{"op":"show"' '{"op":"loaded"'; do
    SECONDS=0
    "$RUSE" call live_host "$req,\"instance\":\"plugin-host\"}" > "$T/reply" || { cat "$T/reply"; exit 1 }
    echo "$req} answered in ${SECONDS}s"
    (( SECONDS < 10 ))
  done
done
