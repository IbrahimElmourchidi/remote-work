#!/bin/bash
# The live test needs a window in which something moves.
set -euo pipefail
case "$RUNNER_OS" in
  Linux)
    export DISPLAY=:77
    Xvfb :77 -screen 0 1600x900x24 -nolisten tcp &
    sleep 2
    openbox &
    xterm -geometry 100x30+100+100 -e 'while :; do date +%N; sleep 0.1; done' &
    ;;
  macOS)
    printf '#!/bin/sh\nwhile :; do date; sleep 0.2; done\n' > "$RUNNER_TEMP/tick.command"
    chmod +x "$RUNNER_TEMP/tick.command"
    open "$RUNNER_TEMP/tick.command"
    ;;
  Windows)
    printf '@echo off\r\n:again\r\necho %%time%%\r\nping -n 1 127.0.0.1 > nul\r\ngoto again\r\n' > "$RUNNER_TEMP/tick.cmd"
    powershell -Command "Start-Process cmd.exe -ArgumentList '/c','$(cygpath -w "$RUNNER_TEMP/tick.cmd")'"
    ;;
esac
sleep 3
source .github/start-agent.sh
cd mobile
AGENT_SOUND=0 flutter test test/live_agent_test.dart
