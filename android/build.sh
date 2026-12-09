#!/bin/bash
# Builds uDash.apk with the Ubuntu Android tools (aapt, dx, zipalign, apksigner) — no Gradle needed.
set -euo pipefail
cd "$(dirname "$0")"
PANEL=${1:-../src/web_index.html}
JAR=/usr/lib/android-sdk/platforms/android-23/android.jar
KS=${KEYSTORE:-udash-release.jks}
rm -rf build && mkdir -p build/gen build/classes build/apk assets
python3 prepare_assets.py "$PANEL" assets/index.html
cp android-ble.js assets/android-ble.js
aapt package -f -m -J build/gen -M AndroidManifest.xml -S res -I "$JAR" --min-sdk-version 23 --target-sdk-version 34
javac -nowarn -Xlint:-options -source 8 -target 8 -encoding UTF-8 -bootclasspath "$JAR" -d build/classes \
  $(find src build/gen -name '*.java')
dalvik-exchange --dex --min-sdk-version=23 --output=build/apk/classes.dex build/classes
aapt package -f -M AndroidManifest.xml -S res -A assets -I "$JAR" --min-sdk-version 23 --target-sdk-version 34 \
  -0 arsc -F build/uDash.unsigned.apk build/apk
zipalign -f -p 4 build/uDash.unsigned.apk build/uDash.aligned.apk
if [ ! -f "$KS" ]; then
  keytool -genkeypair -keystore "$KS" -alias udash -keyalg RSA -keysize 2048 -validity 10000 \
    -storepass "${KS_PASS:-udash123}" -keypass "${KS_PASS:-udash123}" -dname "CN=uDash, O=uDash, C=PL" >/dev/null 2>&1
fi
apksigner sign --ks "$KS" --ks-key-alias udash --ks-pass pass:"${KS_PASS:-udash123}" --key-pass pass:"${KS_PASS:-udash123}" \
  --min-sdk-version 23 --out build/uDash.apk build/uDash.aligned.apk
apksigner verify --print-certs build/uDash.apk | head -3
ls -la build/uDash.apk
