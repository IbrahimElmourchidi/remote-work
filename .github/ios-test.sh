#!/bin/bash
# Drives the app on the simulated iPhone $IPHONE, which shares the Mac's network.
set -euo pipefail
source .github/start-agent.sh
# A picture every few seconds; the film of `simctl` leaves out most of the test.
mkdir -p live/pictures
while :; do
  xcrun simctl io "$IPHONE" screenshot --type=jpeg "live/pictures/$(date +%H%M%S).jpg" > /dev/null 2>&1 || true
  sleep 2
done &
pictures=$!
# Or its question covers the pictures.
xcrun simctl privacy "$IPHONE" grant camera com.utanium.remoteWork || true
code=0
(cd mobile && flutter test integration_test -d "$IPHONE" \
  --dart-define=AGENT_PIN="$AGENT_PIN" --dart-define=AGENT_PORT="$AGENT_PORT") || code=$?
kill "$pictures"
"$AGENT_RW" status || true
rm -rf "live/Remote Work.app" live/config
exit "$code"
