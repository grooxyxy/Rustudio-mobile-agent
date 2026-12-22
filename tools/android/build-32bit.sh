#!/bin/sh
set -eu
repo=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
api=${ANDROID_API:-26}
profile=${PROFILE:-release}
out=${OUT_DIR:-$repo/target/android-32bit}
ndk=${ANDROID_NDK_HOME:-${ANDROID_NDK_ROOT:-${ANDROID_NDK_LATEST_HOME:-}}}
[ -n "$ndk" ] && [ -d "$ndk" ] || { echo "set ANDROID_NDK_HOME to an Android NDK (r25 or newer)" >&2; exit 1; }
case "$(uname -s)" in
    Darwin) host=darwin-x86_64 ;;
    *) host=linux-x86_64 ;;
esac
bin="$ndk/toolchains/llvm/prebuilt/$host/bin"
[ -x "$bin/llvm-ar" ] || { echo "no NDK toolchain at $bin" >&2; exit 1; }
[ "$#" -gt 0 ] || set -- armeabi-v7a x86
cd "$repo"
libs=""
for abi in "$@"; do
    case "$abi" in
        armeabi-v7a) triple=armv7-linux-androideabi; clang=armv7a-linux-androideabi ;;
        x86) triple=i686-linux-android; clang=i686-linux-android ;;
        *) echo "unknown ABI $abi (armeabi-v7a or x86)" >&2; exit 1 ;;
    esac
    upper=$(printf '%s' "$triple" | tr 'a-z-' 'A-Z_')
    lower=$(printf '%s' "$triple" | tr '-' '_')
    if command -v rustup >/dev/null 2>&1; then
        rustup target add "$triple"
    fi
    flag=""
    [ "$profile" = release ] && flag="--release"
    extra_rf=""
    if [ "$triple" = "armv7-linux-androideabi" ]; then
        extra_rf="-C target-feature=+vfp3,+neon"
    fi
    env \
        "CARGO_TARGET_${upper}_RUSTFLAGS=$extra_rf" \
        "CC_$lower=$bin/${clang}${api}-clang" \
        "CXX_$lower=$bin/${clang}${api}-clang++" \
        "AR_$lower=$bin/llvm-ar" \
        "CARGO_TARGET_${upper}_LINKER=$bin/${clang}${api}-clang" \
        cargo build -p rustudio-android --target "$triple" --locked $flag
    mkdir -p "$out/$abi"
    cp "target/$triple/$profile/librustudio_android.so" "$out/$abi/librustudio_android.so"
    libs="$libs $abi=$out/$abi/librustudio_android.so"
    echo "built $out/$abi/librustudio_android.so"
done
if [ -n "${APK:-}" ]; then
    merged="${APK%.apk}-multiabi-unsigned.apk"
    python3 "$repo/tools/android/add_abi_libs.py" "$APK" "$merged" $libs
    echo "wrote $merged: run zipalign -p -f 4 and apksigner sign on it before installing"
fi
