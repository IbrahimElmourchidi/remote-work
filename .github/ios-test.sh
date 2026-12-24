#!/bin/bash
# Drives the app on the simulated iPhone $IPHONE, which shares the Mac's network.
set -euo pipefail
source .github/start-agent.sh
# Built first, so that the film only shows the test.
(cd mobile && flutter build ios --simulator --debug)
xcrun simctl io "$IPHONE" recordVideo --codec h264 --force live/iphone.mp4 &
film=$!
code=0
(cd mobile && flutter test integration_test -d "$IPHONE" \
  --dart-define=AGENT_PIN="$AGENT_PIN" --dart-define=AGENT_PORT="$AGENT_PORT") || code=$?
xcrun simctl io "$IPHONE" screenshot live/last.png || true
kill -INT "$film" && wait "$film" || true
rm -rf "live/Remote Work.app" live/config
exit "$code"
