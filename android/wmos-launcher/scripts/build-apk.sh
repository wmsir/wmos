#!/usr/bin/env bash
# Builds a real, signed, zero-dependency Android APK (dist/WMOS-Launcher.apk)
# directly using Android SDK build-tools (aapt2, javac, d8, zipalign, apksigner).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APP_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
REPO_ROOT="$(cd "${APP_DIR}/../.." && pwd)"
OUT_APK="${1:-${REPO_ROOT}/dist/WMOS-Launcher.apk}"

SDK_ROOT="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-/usr/local/lib/android/sdk}}"
if [[ ! -d "${SDK_ROOT}" ]]; then
    echo "ERROR: Android SDK not found at ${SDK_ROOT}" >&2
    exit 1
fi

BUILD_TOOLS="$(ls -1d "${SDK_ROOT}"/build-tools/* 2>/dev/null | sort -V | tail -n 1)"
PLATFORM_DIR="$(ls -1d "${SDK_ROOT}"/platforms/android-* 2>/dev/null | sort -V | tail -n 1)"
ANDROID_JAR="${PLATFORM_DIR}/android.jar"

if [[ -z "${BUILD_TOOLS}" || ! -f "${ANDROID_JAR}" ]]; then
    echo "ERROR: Missing Android build-tools or android.jar under ${SDK_ROOT}" >&2
    exit 1
fi

echo "Building WMOS-Launcher.apk using ${BUILD_TOOLS} + $(basename "${PLATFORM_DIR}")"

WORK="$(mktemp -d)"
trap 'rm -rf "${WORK}"' EXIT

mkdir -p "${WORK}/res_flat" "${WORK}/gen" "${WORK}/classes" "${WORK}/dex" "$(dirname "${OUT_APK}")"

# 1. Compile resources with aapt2
"${BUILD_TOOLS}/aapt2" compile --dir "${APP_DIR}/res" -o "${WORK}/res.zip"

# 2. Link resources + AndroidManifest.xml into base unsigned APK + R.java
"${BUILD_TOOLS}/aapt2" link \
    -o "${WORK}/base.apk" \
    -I "${ANDROID_JAR}" \
    --manifest "${APP_DIR}/AndroidManifest.xml" \
    --java "${WORK}/gen" \
    "${WORK}/res.zip"

# 3. Compile Java sources targeting Java 11 bytecode for d8
javac -source 11 -target 11 \
    -classpath "${ANDROID_JAR}" \
    -d "${WORK}/classes" \
    "${WORK}/gen/com/wmos/launcher/R.java" \
    "${APP_DIR}/src/com/wmos/launcher/MainActivity.java"

# 4. Translate Java bytecode to Android Dalvik Executable (classes.dex)
"${BUILD_TOOLS}/d8" \
    --min-api 26 \
    --lib "${ANDROID_JAR}" \
    --output "${WORK}/dex" \
    $(find "${WORK}/classes" -name "*.class")

# 5. Package classes.dex into APK, zipalign, and sign with APK Signature Scheme v2/v3
cp "${WORK}/base.apk" "${WORK}/unaligned.apk"
(cd "${WORK}/dex" && zip -q -u "${WORK}/unaligned.apk" classes.dex)
"${BUILD_TOOLS}/zipalign" -f 4 "${WORK}/unaligned.apk" "${WORK}/aligned.apk"

KEYSTORE="${WORK}/wmos-debug.jks"
keytool -genkeypair -noprompt \
    -alias wmosdebug \
    -dname "CN=WMOS, OU=Mobile, O=WMOS, L=Beijing, S=BJ, C=CN" \
    -keystore "${KEYSTORE}" \
    -storepass android123 \
    -keypass android123 \
    -keyalg RSA -keysize 2048 -validity 10000 >/dev/null 2>&1

"${BUILD_TOOLS}/apksigner" sign \
    --ks "${KEYSTORE}" \
    --ks-key-alias wmosdebug \
    --ks-pass pass:android123 \
    --key-pass pass:android123 \
    --out "${OUT_APK}" \
    "${WORK}/aligned.apk"

"${BUILD_TOOLS}/apksigner" verify --verbose "${OUT_APK}"
ls -lh "${OUT_APK}"
