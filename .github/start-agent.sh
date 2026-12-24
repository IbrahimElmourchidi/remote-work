#!/bin/bash
# Unpacks the agent from package/ and starts it with test settings.
# Sets AGENT_RW, AGENT_PIN and AGENT_PORT for the tests. Sourced by them.
set -euo pipefail
mkdir -p live/config
case "$RUNNER_OS" in
  Linux)   tar xzf package/*.tar.gz -C live; agent=$(echo "$PWD"/live/*/remote-work); AGENT_RW=${agent%/*}/rw ;;
  Windows) 7z x -olive package/*.zip > /dev/null; agent=$(echo "$PWD"/live/*/"Remote Work.exe"); AGENT_RW=$(cygpath -m "${agent%/*}/rw.exe") ;;
  macOS)   ditto -x -k package/*.zip live; agent="$PWD/live/Remote Work.app/Contents/MacOS/remote-work"; AGENT_RW=${agent%/*}/rw ;;
esac
export AGENT_RW AGENT_PIN=246810 AGENT_PORT=47800
export REMOTE_WORK_CONFIG_DIR="$PWD/live/config"
[ "$RUNNER_OS" = Windows ] && REMOTE_WORK_CONFIG_DIR=$(cygpath -m "$REMOTE_WORK_CONFIG_DIR")
echo "{\"device_id\":\"c1c1c1c1c1c1c1c1\",\"name\":\"ci-$RUNNER_OS\",\"port\":$AGENT_PORT,\"fixed_pin\":\"$AGENT_PIN\"}" > live/config/agent.json
RW=$AGENT_RW RUST_LOG=agent=debug nohup "$agent" --headless > live/agent.log 2>&1 &
for _ in $(seq 60); do "$AGENT_RW" status > /dev/null 2>&1 && break; sleep 0.5; done
"$AGENT_RW" status
