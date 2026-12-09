#!/bin/bash
# Builds uDash.apk without Gradle: aapt, d8/dx, zipalign, apksigner.
# Works with the Android SDK ($ANDROID_HOME, used on GitHub Actions) or the Ubuntu
# packages (android-sdk, google-android-platform-23 jar, dalvik-exchange).
#
# Env:
#   VERSION   app version, e.g. 1.2 (default: from AndroidManifest.xml)
#   KEYSTORE  signing keystore (default udash-release.jks; generated locally if missing)
#   KS_PASS   keystore + key password (default udash123), key alias "udash"
set -euo pipefail
cd "$(dirname "$0")"
PANEL=${1:-../src/web_index.html}
KS=${KEYSTORE:-udash-release.jks}
PASS=${KS_PASS:-udash123}

SDK=${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}
if [ -n "$SDK" ] && [ -d "$SDK/build-tools" ] && [ -d "$SDK/platforms" ]; then
  BT=$(ls -d "$SDK"/build-tools/*/ | sort -V | tail -1)
  JAR=$(ls -d "$SDK"/platforms/android-*/ | sort -V | tail -1)android.jar
  AAPT="$BT/aapt"; ZIPALIGN="$BT/zipalign"; APKSIGNER="$BT/apksigner"
  DEX() { "$BT/d8" --min-api 23 --release --lib "$JAR" --output build/apk $(find build/classes -name '*.class'); }
else
  JAR=/usr/lib/android-sdk/platforms/android-23/android.jar
  AAPT=aapt; ZIPALIGN=zipalign; APKSIGNER=apksigner
  DEX() { dalvik-exchange --dex --min-sdk-version=23 --output=build/apk/classes.dex build/classes; }
fi
echo "android.jar: $JAR"

VER_ARGS=()
if [ -n "${VERSION:-}" ]; then
  V=${VERSION#v}; V=${V#V}
  # versionCode must grow with every release: 1.2.3 -> 10203, 1.10 -> 11000
  IFS=. read -r MA MI PA <<<"$V"
  CODE=$(( ${MA:-0} * 10000 + ${MI:-0} * 100 + ${PA:-0} ))
  VER_ARGS=(--version-name "$V" --version-code "$CODE" --replace-version)
  echo "version: $V (code $CODE)"
fi

rm -rf build assets && mkdir -p build/gen build/classes build/apk assets
python3 prepare_assets.py "$PANEL" assets/index.html
cp android-ble.js assets/android-ble.js
"$AAPT" package -f -m -J build/gen -M AndroidManifest.xml -S res -I "$JAR" --min-sdk-version 23 --target-sdk-version 34
javac -nowarn -Xlint:-options -source 8 -target 8 -encoding UTF-8 -bootclasspath "$JAR" -cp "$JAR" -d build/classes \
  $(find src build/gen -name '*.java')
DEX
"$AAPT" package -f -M AndroidManifest.xml -S res -A assets -I "$JAR" --min-sdk-version 23 --target-sdk-version 34 \
  "${VER_ARGS[@]}" -0 arsc -F build/uDash.unsigned.apk build/apk
"$ZIPALIGN" -f -p 4 build/uDash.unsigned.apk build/uDash.aligned.apk
if [ ! -f "$KS" ]; then
  if [ -n "${CI:-}" ]; then echo "Brak klucza podpisu ($KS) - ustaw sekrety UDASH_KEYSTORE_B64 i UDASH_KEYSTORE_PASS" >&2; exit 1; fi
  keytool -genkeypair -keystore "$KS" -alias udash -keyalg RSA -keysize 2048 -validity 10000 \
    -storepass "$PASS" -keypass "$PASS" -dname "CN=uDash, O=uDash, C=PL" >/dev/null 2>&1
fi
"$APKSIGNER" sign --ks "$KS" --ks-key-alias udash --ks-pass pass:"$PASS" --key-pass pass:"$PASS" \
  --min-sdk-version 23 --out build/uDash.apk build/uDash.aligned.apk
"$APKSIGNER" verify --print-certs build/uDash.apk | head -3
ls -la build/uDash.apk
