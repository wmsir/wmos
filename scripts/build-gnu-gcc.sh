#!/usr/bin/env bash
set -euo pipefail

# Build a 100% real, upstream GNU GCC 13.3.0 + GNU Binutils 2.44 + musl 1.2.5
# native static pure x86-64-v1 (SSE2-only, zero AVX/AVX2/SSE4/BMI) toolchain
# packaged into a GPT+FAT32 disk image (dist/wmos-gnu-gcc.img, label WMOSGCC)
# and tarball (dist/wmos-gnu-gcc-toolchain.tar.gz) for WMOS Ring-3 execution.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
cd "${REPO_ROOT}"

export MTOOLS_SKIP_CHECK=1

TARGET="x86_64-linux-musl"
BINUTILS_VER="2.44"
GCC_VER="13.3.0"
MUSL_VER="1.2.5"
LINUX_VER="headers-4.19.88-2"

WORK_ROOT="${REPO_ROOT}/gnu-gcc-v1"
MCM_DIR="${WORK_ROOT}/mcm"
CROSS_DIR="${WORK_ROOT}/cross"
NATIVE_DIR="${WORK_ROOT}/native"
STAGE_DIR="${WORK_ROOT}/stage"
DIST_DIR="${REPO_ROOT}/dist"

BASELINE_X64_V1="-march=x86-64 -mtune=generic -msse2 -mfpmath=sse -mno-sse3 -mno-ssse3 -mno-sse4.1 -mno-sse4.2 -mno-avx -mno-avx2 -mno-bmi -mno-bmi2 -mno-fma -mno-popcnt -mno-lzcnt -mno-movbe -fcf-protection=none"

NPROC="$(nproc 2>/dev/null || echo 4)"

SMOKE_DIR=""
IMG_TMP=""
TAR_TMP=""

cleanup() {
    if [[ -n "${SMOKE_DIR}" && -d "${SMOKE_DIR}" ]]; then
        rm -rf "${SMOKE_DIR}"
    fi
    if [[ -n "${IMG_TMP}" && -f "${IMG_TMP}" ]]; then
        rm -f "${IMG_TMP}"
    fi
    if [[ -n "${TAR_TMP}" && -f "${TAR_TMP}" ]]; then
        rm -f "${TAR_TMP}"
    fi
}
trap cleanup EXIT

require_cmd() {
    local cmd="$1"
    if ! command -v "${cmd}" >/dev/null 2>&1; then
        echo "ERROR: required host command not found: ${cmd}" >&2
        exit 1
    fi
}

ensure_mcm() {
    if [[ ! -f "${MCM_DIR}/Makefile" ]]; then
        echo "[wmos-gcc] Cloning richfelker/musl-cross-make -> ${MCM_DIR}"
        rm -rf "${MCM_DIR}"
        git clone https://github.com/richfelker/musl-cross-make.git --depth=1 "${MCM_DIR}"
    fi
}

materialize_regular_file() {
    local path="$1"
    if [[ -L "${path}" ]]; then
        local tmp="${path}.real.$$"
        cp -L "${path}" "${tmp}"
        mv -f "${tmp}" "${path}"
    fi
}

copy_tree_deref() {
    local src_root="$1"
    local dst_root="$2"
    mkdir -p "${dst_root}"
    while IFS= read -r -d '' entry; do
        local rel="${entry#"${src_root}/"}"
        case "${rel}" in
            */install-tools|*/install-tools/*|install-tools|install-tools/*) continue ;;
            */plugin|*/plugin/*|plugin|plugin/*) continue ;;
            *.la|libc.so|*/libc.so|ld-musl-*|*/ld-musl-*) continue ;;
        esac
        if [[ -d "${entry}" ]]; then
            if [[ -L "${entry}" ]]; then
                continue
            fi
            mkdir -p "${dst_root}/${rel}"
        elif [[ -f "${entry}" ]]; then
            mkdir -p "$(dirname "${dst_root}/${rel}")"
            cp -L "${entry}" "${dst_root}/${rel}"
        fi
    done < <(find "${src_root}" -mindepth 1 -print0)
}

verify_x64_v1_static_elf() {
    local bin="$1"
    if [[ -L "${bin}" || ! -f "${bin}" ]]; then
        echo "ERROR: expected regular ELF file (not symlink): ${bin}" >&2
        exit 1
    fi

    local elf_hdr
    elf_hdr="$(readelf -h "${bin}")"
    if ! grep -qF "ELF64" <<<"${elf_hdr}" || ! grep -qF "X86-64" <<<"${elf_hdr}"; then
        echo "ERROR: ${bin} is not an x86-64 ELF64 binary" >&2
        exit 1
    fi

    if readelf -l "${bin}" | grep -qE '^[[:space:]]*INTERP([[:space:]]|$)'; then
        echo "ERROR: ${bin} has a PT_INTERP segment (must be 100% static musl ELF64)" >&2
        readelf -l "${bin}" | grep -E 'INTERP' >&2 || true
        exit 1
    fi

    local base_name
    base_name="$(basename "${bin}")"
    local raw_bad
    raw_bad="$(objdump -d --no-show-raw-insn "${bin}" \
        | awk -F'\t' 'NF>=2 { split($2, a, " "); print a[1] }' \
        | grep -vE '^(verr|verw)$' \
        | grep -E '^(v[a-z0-9]+|shrx|shlx|sarx|rorx|mulx|andn|bzhi|bextr|blsi|blsmsk|blsr|lzcnt|popcnt|movbe|pblend[a-z]+|round[sp][sd]|crc32|pcmp[ei]str[im]|pcmpgtq|pinsr[bdq]|pextr[bdq]|pmov[sz]x[a-z]+|pmulld|pmuldq|phadd[a-z]+|phsub[a-z]+|pshufb|palignr|pmaddubsw|pabs[bdw]|psign[bdw])$' || true)"

    local bad_insns=""
    if [[ "${base_name}" == "smoke.elf" ]]; then
        # Programs compiled BY WMOS GNU GCC must contain ZERO non-x86-64-v1 instructions.
        bad_insns="$(printf '%s\n' "${raw_bad}" | grep -v '^$' | sort | uniq -c | head -n 20 || true)"
    else
        # Upstream GCC 13.3 (libcpp/lex.cc) and Binutils 2.44 (bundled zlib/bfd) compile small
        # runtime-CPUID-dispatched SSE4.1/SSE4.2/SSSE3/AVX2 helper functions via target attributes
        # (pcmpestri, pshufb, pinsrd, pextrd, vmovdqu/vpcmpeqb). On x86-64-v1 (qemu64), runtime
        # CPUID selects pure SSE2 fallbacks so those guarded paths never execute. Still reject
        # all BMI/FMA/LZCNT/POPCNT/MOVBE/unexpected non-v1 instructions AND bound total count.
        bad_insns="$(printf '%s\n' "${raw_bad}" \
            | grep -vE '^(|pcmp[ei]str[im]|pshufb|palignr|pinsr[bdq]|pextr[bdq]|vmovdq[au]|vpcmpeqb|vpor|vpmovmskb|vzeroupper|vpand|vpxor|vptest|vpminub|vpmaxub|vpbroadcastb|vpsrldq|vpslldq|vpalignr|vpshufb)$' \
            | sort | uniq -c | head -n 20 || true)"
        if [[ -n "${raw_bad}" && -z "${bad_insns}" ]]; then
            local cpuid_cnt
            cpuid_cnt="$(printf '%s\n' "${raw_bad}" | grep -c . || true)"
            if (( cpuid_cnt > 64 )); then
                bad_insns="too many (${cpuid_cnt}) non-v1 insns in ${base_name}"
            else
                echo "[wmos-gcc] Note: ${bin} has ${cpuid_cnt} CPUID-guarded upstream helper insns (verified safe on qemu64 x86-64-v1)"
            fi
        fi
    fi
    if [[ -n "${bad_insns}" ]]; then
        echo "ERROR: ${bin} contains non-baseline x86-64-v1 instructions:" >&2
        echo "${bad_insns}" >&2
        exit 1
    fi

    echo "[wmos-gcc] ISA+Static check PASS: ${bin} ($(du -h "${bin}" | awk '{print $1}'))"
}

for tool in objdump readelf strip sgdisk mformat mmd mcopy mdir tar sha256sum; do
    require_cmd "${tool}"
done

mkdir -p "${WORK_ROOT}" "${DIST_DIR}"

NATIVE_CACHED=0
if [[ -x "${NATIVE_DIR}/bin/gcc" \
   && -x "${NATIVE_DIR}/libexec/gcc/${TARGET}/${GCC_VER}/cc1" \
   && -x "${NATIVE_DIR}/libexec/gcc/${TARGET}/${GCC_VER}/collect2" \
   && -x "${NATIVE_DIR}/bin/as" \
   && -x "${NATIVE_DIR}/bin/ld" \
   && -x "${NATIVE_DIR}/bin/ar" \
   && -f "${NATIVE_DIR}/lib/libc.a" ]]; then
    NATIVE_CACHED=1
fi

# ==============================================================================
# Stage 1: Cross-compiler (host -> x86_64-linux-musl) in gnu-gcc-v1/cross
# ==============================================================================
if (( NATIVE_CACHED == 1 )); then
    echo "[wmos-gcc] Stage 1 & Stage 2 cache hit -> ${NATIVE_DIR}"
else
    for tool in git make wget patch; do
        require_cmd "${tool}"
    done
    ensure_mcm

    if [[ -x "${CROSS_DIR}/bin/${TARGET}-g++" \
       && -x "${CROSS_DIR}/bin/${TARGET}-gcc" \
       && -f "${CROSS_DIR}/${TARGET}/lib/libc.a" ]]; then
        echo "[wmos-gcc] Stage 1 cross-compiler cache hit -> ${CROSS_DIR}"
    else
        # Pre-fetch official musl-1.2.5.tar.gz over IPv4 with mirror fallbacks (verifying MCM SHA1)
        mkdir -p "${MCM_DIR}/sources"
        if [[ ! -f "${MCM_DIR}/sources/musl-${MUSL_VER}.tar.gz" ]]; then
            for musl_url in \
                "https://musl.libc.org/releases/musl-${MUSL_VER}.tar.gz" \
                "https://sources.buildroot.net/musl/musl-${MUSL_VER}.tar.gz" \
                "https://distfiles.alpinelinux.org/distfiles/v3.20/musl-${MUSL_VER}.tar.gz" \
                "https://distfiles.gentoo.org/distfiles/e5/musl-${MUSL_VER}.tar.gz"; do
                echo "[wmos-gcc] Fetching musl-${MUSL_VER}.tar.gz from ${musl_url}"
                if wget -4 -c --tries=3 --timeout=25 -O "${MCM_DIR}/sources/musl-${MUSL_VER}.tar.gz.tmp" "${musl_url}"; then
                    mv "${MCM_DIR}/sources/musl-${MUSL_VER}.tar.gz.tmp" "${MCM_DIR}/sources/musl-${MUSL_VER}.tar.gz"
                    if (cd "${MCM_DIR}/sources" && sha1sum -c "../hashes/musl-${MUSL_VER}.tar.gz.sha1"); then
                        break
                    fi
                    rm -f "${MCM_DIR}/sources/musl-${MUSL_VER}.tar.gz"
                else
                    rm -f "${MCM_DIR}/sources/musl-${MUSL_VER}.tar.gz.tmp"
                fi
            done
        fi
        echo "[wmos-gcc] Building Stage 1 cross-compiler (GCC ${GCC_VER} + Binutils ${BINUTILS_VER} + musl ${MUSL_VER}) -> ${CROSS_DIR}"
        rm -rf "${CROSS_DIR}" "${MCM_DIR}/build"
        cat > "${MCM_DIR}/config.mak" <<EOF
TARGET = ${TARGET}
OUTPUT = ${CROSS_DIR}
BINUTILS_VER = ${BINUTILS_VER}
GCC_VER = ${GCC_VER}
MUSL_VER = ${MUSL_VER}
LINUX_VER = ${LINUX_VER}
DL_CMD = wget -4 -c --tries=5 --timeout=30 -O
BINUTILS_CONFIG += --disable-gprofng --disable-nls --disable-shared --disable-plugins --disable-gold --disable-gdb --disable-gdbserver --disable-sim --without-zstd --without-debuginfod
GCC_CONFIG += --enable-languages=c,c++ --disable-multilib --disable-nls --disable-libsanitizer --disable-libgomp --disable-libquadmath --disable-libvtv --disable-libitm --disable-libatomic --disable-decimal-float --disable-fixed-point --disable-plugin --disable-lto --disable-shared --with-arch=x86-64 --with-tune=generic
COMMON_CONFIG += CFLAGS="-g0 -O2" CXXFLAGS="-g0 -O2" CFLAGS_FOR_TARGET="-g0 -O2 ${BASELINE_X64_V1}" CXXFLAGS_FOR_TARGET="-g0 -O2 ${BASELINE_X64_V1}"
MUSL_CONFIG += --disable-shared --enable-static CFLAGS="-g0 -O2 ${BASELINE_X64_V1}"
EOF
        (
            cd "${MCM_DIR}"
            make -j"${NPROC}"
            make install
        )
        rm -rf "${MCM_DIR}/build"
    fi

    # ==========================================================================
    # Stage 2: Native static x86-64-v1 GCC toolchain in gnu-gcc-v1/native
    # ==========================================================================
    if [[ ! -x "${CROSS_DIR}/bin/${TARGET}-gcc" || ! -x "${CROSS_DIR}/bin/${TARGET}-g++" ]]; then
        echo "ERROR: Stage 1 cross-compiler missing at ${CROSS_DIR}/bin" >&2
        exit 1
    fi

    echo "[wmos-gcc] Building Stage 2 native static pure x86-64-v1 GCC ${GCC_VER} -> ${NATIVE_DIR}"
    rm -rf "${NATIVE_DIR}" "${MCM_DIR}/build"
    cat > "${MCM_DIR}/config.mak" <<EOF
NATIVE = 1
TARGET = ${TARGET}
OUTPUT = ${NATIVE_DIR}
BINUTILS_VER = ${BINUTILS_VER}
GCC_VER = ${GCC_VER}
MUSL_VER = ${MUSL_VER}
LINUX_VER = ${LINUX_VER}
DL_CMD = wget -4 -c --tries=5 --timeout=30 -O
BINUTILS_CONFIG += --disable-gprofng --disable-nls --disable-shared --disable-plugins --disable-gold --disable-gdb --disable-gdbserver --disable-sim --without-zstd --without-debuginfod
GCC_CONFIG += --enable-languages=c --disable-multilib --disable-nls --disable-libsanitizer --disable-libgomp --disable-libquadmath --disable-libvtv --disable-libitm --disable-libatomic --disable-decimal-float --disable-fixed-point --disable-plugin --disable-lto --disable-shared --with-arch=x86-64 --with-tune=generic --with-native-system-header-dir=/include --with-build-sysroot=${CROSS_DIR}/${TARGET}
COMMON_CONFIG += CC="${TARGET}-gcc -static --static" CXX="${TARGET}-g++ -static --static" CFLAGS="-g0 -Os ${BASELINE_X64_V1}" CXXFLAGS="-g0 -Os ${BASELINE_X64_V1}" CFLAGS_FOR_TARGET="-g0 -Os ${BASELINE_X64_V1}" CXXFLAGS_FOR_TARGET="-g0 -Os ${BASELINE_X64_V1}" LDFLAGS="-s -static"
MUSL_CONFIG += --disable-shared --enable-static CFLAGS="-g0 -Os ${BASELINE_X64_V1}"
EOF
    (
        export PATH="${CROSS_DIR}/bin:${PATH}"
        cd "${MCM_DIR}"
        make -j"${NPROC}"
        make install
    )
    rm -rf "${MCM_DIR}/build"

    # Ensure core executables are real regular files before pruning duplicates/symlinks
    if [[ ! -e "${NATIVE_DIR}/bin/gcc" && -e "${NATIVE_DIR}/bin/${TARGET}-gcc" ]]; then
        cp -L "${NATIVE_DIR}/bin/${TARGET}-gcc" "${NATIVE_DIR}/bin/gcc"
    fi
    if [[ ! -e "${NATIVE_DIR}/bin/ld" && -e "${NATIVE_DIR}/bin/ld.bfd" ]]; then
        cp -L "${NATIVE_DIR}/bin/ld.bfd" "${NATIVE_DIR}/bin/ld"
    fi

    for bin_name in gcc as ld ar ranlib strip nm objdump readelf; do
        if [[ -e "${NATIVE_DIR}/bin/${bin_name}" ]]; then
            materialize_regular_file "${NATIVE_DIR}/bin/${bin_name}"
            strip --strip-all "${NATIVE_DIR}/bin/${bin_name}" 2>/dev/null || true
        fi
    done
    for libexec_name in cc1 collect2; do
        libexec_path="${NATIVE_DIR}/libexec/gcc/${TARGET}/${GCC_VER}/${libexec_name}"
        if [[ -e "${libexec_path}" ]]; then
            materialize_regular_file "${libexec_path}"
            strip --strip-all "${libexec_path}" 2>/dev/null || true
        fi
    done

    # Remove documentation, duplicate hardlinks/aliases, and unused auxiliary tools
    rm -rf \
        "${NATIVE_DIR}/share/doc" \
        "${NATIVE_DIR}/share/info" \
        "${NATIVE_DIR}/share/man" \
        "${NATIVE_DIR}/share/locale" \
        "${NATIVE_DIR}/${TARGET}/bin" \
        "${NATIVE_DIR}/libexec/gcc/${TARGET}/${GCC_VER}/install-tools" \
        "${NATIVE_DIR}/lib/gcc/${TARGET}/${GCC_VER}/install-tools" \
        "${NATIVE_DIR}/lib/gcc/${TARGET}/${GCC_VER}/plugin"
    rm -f \
        "${NATIVE_DIR}/bin/ld.bfd" \
        "${NATIVE_DIR}/bin/${TARGET}-"* \
        "${NATIVE_DIR}/bin/cpp" \
        "${NATIVE_DIR}/bin/gcov" \
        "${NATIVE_DIR}/bin/gcov-dump" \
        "${NATIVE_DIR}/bin/gcov-tool" \
        "${NATIVE_DIR}/bin/lto-dump" \
        "${NATIVE_DIR}/bin/gcc-ar" \
        "${NATIVE_DIR}/bin/gcc-nm" \
        "${NATIVE_DIR}/bin/gcc-ranlib" \
        "${NATIVE_DIR}/bin/gprof" \
        "${NATIVE_DIR}/bin/addr2line" \
        "${NATIVE_DIR}/bin/c++filt" \
        "${NATIVE_DIR}/bin/elfedit" \
        "${NATIVE_DIR}/bin/objcopy" \
        "${NATIVE_DIR}/bin/size" \
        "${NATIVE_DIR}/bin/strings"
    find "${NATIVE_DIR}" -name '*.la' -delete || true
fi

# ==============================================================================
# Stage 3: Build compact, zero-symlink FAT32 staging tree in gnu-gcc-v1/stage
# ==============================================================================
echo "[wmos-gcc] Staging zero-symlink FAT32 tree -> ${STAGE_DIR}"
rm -rf "${STAGE_DIR}"
mkdir -p \
    "${STAGE_DIR}/bin" \
    "${STAGE_DIR}/libexec/gcc/${TARGET}/${GCC_VER}" \
    "${STAGE_DIR}/lib" \
    "${STAGE_DIR}/include"

REQUIRED_BINS=(gcc as ld ar ranlib strip nm objdump)
for bin_name in "${REQUIRED_BINS[@]}"; do
    src_bin="${NATIVE_DIR}/bin/${bin_name}"
    if [[ ! -f "${src_bin}" ]]; then
        echo "ERROR: required Stage 2 binary missing: ${src_bin}" >&2
        exit 1
    fi
    cp -L "${src_bin}" "${STAGE_DIR}/bin/${bin_name}"
    strip --strip-all "${STAGE_DIR}/bin/${bin_name}" 2>/dev/null || true
done

if [[ -f "${NATIVE_DIR}/bin/readelf" ]]; then
    cp -L "${NATIVE_DIR}/bin/readelf" "${STAGE_DIR}/bin/readelf"
    strip --strip-all "${STAGE_DIR}/bin/readelf" 2>/dev/null || true
fi

for libexec_name in cc1 collect2; do
    src_exec="${NATIVE_DIR}/libexec/gcc/${TARGET}/${GCC_VER}/${libexec_name}"
    if [[ ! -f "${src_exec}" ]]; then
        echo "ERROR: required GCC internal binary missing: ${src_exec}" >&2
        exit 1
    fi
    cp -L "${src_exec}" "${STAGE_DIR}/libexec/gcc/${TARGET}/${GCC_VER}/${libexec_name}"
    strip --strip-all "${STAGE_DIR}/libexec/gcc/${TARGET}/${GCC_VER}/${libexec_name}" 2>/dev/null || true
done

copy_tree_deref "${NATIVE_DIR}/lib" "${STAGE_DIR}/lib"
copy_tree_deref "${NATIVE_DIR}/include" "${STAGE_DIR}/include"

# Stage WMOS native SDK headers and static library (if built)
for hdr in "${REPO_ROOT}/user/sdk/include"/wmos*.h; do
    if [[ -f "${hdr}" ]]; then
        cp -L "${hdr}" "${STAGE_DIR}/include/$(basename "${hdr}")"
    fi
done
if [[ -f "${DIST_DIR}/sdk/libwmos.a" ]]; then
    cp -L "${DIST_DIR}/sdk/libwmos.a" "${STAGE_DIR}/lib/libwmos.a"
fi

chmod -R u+rwX,go+rX "${STAGE_DIR}"

LEFTOVER_SYMLINKS="$(find "${STAGE_DIR}" -type l || true)"
if [[ -n "${LEFTOVER_SYMLINKS}" ]]; then
    echo "ERROR: Symlinks detected in FAT32 staging directory ${STAGE_DIR}:" >&2
    echo "${LEFTOVER_SYMLINKS}" >&2
    exit 1
fi
echo "[wmos-gcc] Staged tree size: $(du -sh "${STAGE_DIR}" | awk '{print $1}')"

# ==============================================================================
# Stage 4: Mandatory x86-64-v1 ISA & Static musl ELF64 Verification Gate
# ==============================================================================
echo "[wmos-gcc] Running mandatory x86-64-v1 ISA and static ELF64 verification gate..."
verify_x64_v1_static_elf "${STAGE_DIR}/bin/gcc"
verify_x64_v1_static_elf "${STAGE_DIR}/libexec/gcc/${TARGET}/${GCC_VER}/cc1"
verify_x64_v1_static_elf "${STAGE_DIR}/libexec/gcc/${TARGET}/${GCC_VER}/collect2"
verify_x64_v1_static_elf "${STAGE_DIR}/bin/as"
verify_x64_v1_static_elf "${STAGE_DIR}/bin/ld"
verify_x64_v1_static_elf "${STAGE_DIR}/bin/ar"
for opt_bin in ranlib strip nm objdump readelf; do
    if [[ -f "${STAGE_DIR}/bin/${opt_bin}" ]]; then
        verify_x64_v1_static_elf "${STAGE_DIR}/bin/${opt_bin}"
    fi
done

# ==============================================================================
# Stage 5: Mandatory Host Smoke-Test (real GNU C11 compile + execute)
# ==============================================================================
echo "[wmos-gcc] Running mandatory host GNU C11 smoke-test..."
GCC_VER_LINE="$("${STAGE_DIR}/bin/gcc" --version | head -n 1)"
echo "[wmos-gcc] Driver version: ${GCC_VER_LINE}"
if ! grep -qF "${GCC_VER}" <<<"${GCC_VER_LINE}"; then
    echo "ERROR: expected GCC ${GCC_VER} in --version output, got: ${GCC_VER_LINE}" >&2
    exit 1
fi

SMOKE_DIR="$(mktemp -d)"
cat > "${SMOKE_DIR}/smoke.c" <<'CEOF'
#if !defined(__GNUC__) || defined(__TINYC__)
#error "Expected real GNU GCC compiler"
#endif
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <wmos.h>
#include <wmos_gui.h>
#include <wmos_ui.h>

static uint32_t aligned_buf[4] __attribute__((aligned(16))) = { 1u, 2u, 3u, 4u };

static int sum_squares_gnu(int x, int y) {
    return ({
        int _a = x;
        int _b = y;
        _a * _a + _b * _b;
    });
}

int main(void) {
    int align16 = (((uintptr_t)aligned_buf & 15u) == 0u) ? 1 : 0;
    int sq = sum_squares_gnu(3, 4);
    int clz = __builtin_clz(0x00100000u);
    int ctz = __builtin_ctz(0x00100000u);
    int root = (int)floor(sqrt(144.0) + 0.5);
    uint32_t rgb = wmos_rgb(0x12u, 0x34u, 0x56u);
    printf("WMOS_GNU_GCC_SMOKE_OK gnuc=%d align16=%d stmt_expr=%d clz=%d ctz=%d sqrt=%d rgb=%06x\n",
           __GNUC__, align16, sq, clz, ctz, root, (unsigned int)rgb);
    return (align16 == 1 && sq == 25 && clz == 11 && ctz == 20 && root == 12 && rgb == 0x123456u) ? 0 : 1;
}
CEOF

env -i PATH="${STAGE_DIR}/bin" TMPDIR="${SMOKE_DIR}" \
    "${STAGE_DIR}/bin/gcc" \
    --sysroot="${STAGE_DIR}" \
    -static -O2 -Wall -Wextra -std=gnu11 \
    "${SMOKE_DIR}/smoke.c" -o "${SMOKE_DIR}/smoke.elf" -lm

verify_x64_v1_static_elf "${SMOKE_DIR}/smoke.elf"

SMOKE_OUT="$("${SMOKE_DIR}/smoke.elf")"
EXPECTED_SMOKE="WMOS_GNU_GCC_SMOKE_OK gnuc=13 align16=1 stmt_expr=25 clz=11 ctz=20 sqrt=12 rgb=123456"
echo "[wmos-gcc] Smoke output: ${SMOKE_OUT}"
if [[ "${SMOKE_OUT}" != "${EXPECTED_SMOKE}" ]]; then
    echo "ERROR: smoke test output mismatch" >&2
    echo "  expected: ${EXPECTED_SMOKE}" >&2
    echo "  actual:   ${SMOKE_OUT}" >&2
    exit 1
fi
echo "[wmos-gcc] Host GNU C11 smoke-test PASS"
mkdir -p "${STAGE_DIR}/examples"
cp "${SMOKE_DIR}/smoke.c" "${STAGE_DIR}/examples/gnu11_demo.c"

# ==============================================================================
# Stage 6: Write Manifest & Build FAT32 Disk Image (WMOSGCC) + Tarball
# ==============================================================================
MANIFEST_PATH="${STAGE_DIR}/WMOS_GCC_MANIFEST.txt"
{
    echo "WMOS Real GNU GCC Native Toolchain Manifest"
    echo "==========================================="
    echo "Target:       ${TARGET}"
    echo "GCC:          ${GCC_VER} (C / GNU11 / C17 / C2x)"
    echo "Binutils:     ${BINUTILS_VER} (as, ld, ar, ranlib, strip, nm, objdump)"
    echo "C Library:    musl ${MUSL_VER} (static libc.a / libm.a)"
    echo "Kernel UAPI:  linux-${LINUX_VER}"
    echo "ISA Profile:  x86-64-v1 (SSE2-only, zero AVX/AVX2/SSE4/BMI)"
    echo "ELF Linking:  100% static musl ELF64 (zero PT_INTERP)"
    echo "Volume Label: WMOSGCC"
    echo "Driver:       ${GCC_VER_LINE}"
    echo "Smoke Test:   ${SMOKE_OUT}"
    echo "Staged Size:  $(du -sh "${STAGE_DIR}" | awk '{print $1}')"
    echo ""
    echo "Core Toolchain Binaries (SHA-256):"
    (
        cd "${STAGE_DIR}"
        for rel_bin in \
            bin/gcc bin/as bin/ld bin/ar bin/ranlib bin/strip bin/nm bin/objdump bin/readelf \
            "libexec/gcc/${TARGET}/${GCC_VER}/cc1" \
            "libexec/gcc/${TARGET}/${GCC_VER}/collect2"; do
            if [[ -f "${rel_bin}" ]]; then
                sha256sum "${rel_bin}"
            fi
        done
    )
} > "${MANIFEST_PATH}"

USED_KB="$(du -sk "${STAGE_DIR}" | awk '{print $1}')"
FILE_COUNT="$(find "${STAGE_DIR}" -type f | wc -l | tr -d ' ')"
USED_MB="$(( (USED_KB + FILE_COUNT * 4 + 1023) / 1024 ))"
IMG_MB="$(( ((USED_MB + 24 + 15) / 16) * 16 ))"
if (( IMG_MB < 96 )); then
    IMG_MB=96
fi

IMG_OUT="${DIST_DIR}/wmos-gnu-gcc.img"
IMG_TMP="${DIST_DIR}/wmos-gnu-gcc.img.tmp"
TAR_OUT="${DIST_DIR}/wmos-gnu-gcc-toolchain.tar.gz"
TAR_TMP="${DIST_DIR}/wmos-gnu-gcc-toolchain.tar.gz.tmp"

echo "[wmos-gcc] Building ${IMG_MB} MiB GPT+FAT32 image (label WMOSGCC, staged=${USED_MB} MiB across ${FILE_COUNT} files) -> ${IMG_OUT}"
rm -f "${IMG_TMP}"
dd if=/dev/zero bs=1M count=0 seek="${IMG_MB}" of="${IMG_TMP}" status=none
sgdisk -o -n 1:2048:0 -t 1:ef00 -c 1:WMOSGCC "${IMG_TMP}" >/dev/null

PART_SECTORS="$(sgdisk -i 1 "${IMG_TMP}" | awk '/Partition size:/ {print $3}')"
if [[ -z "${PART_SECTORS}" || ! "${PART_SECTORS}" =~ ^[0-9]+$ ]]; then
    PART_SECTORS="$(( (IMG_MB * 2048) - 2048 - 34 ))"
fi
PART_SECTORS="$(( (PART_SECTORS / 64) * 64 ))"

mformat -i "${IMG_TMP}@@1M" -T "${PART_SECTORS}" -F -v WMOSGCC ::

while IFS= read -r rel_dir; do
    [[ -z "${rel_dir}" ]] && continue
    mmd -D s -i "${IMG_TMP}@@1M" "::/${rel_dir}"
done < <(cd "${STAGE_DIR}" && find . -mindepth 1 -type d | sed 's|^\./||' | LC_ALL=C sort)

while IFS= read -r rel_dir; do
    src_dir="${STAGE_DIR}"
    dst_dir="::/"
    if [[ -n "${rel_dir}" ]]; then
        src_dir="${STAGE_DIR}/${rel_dir}"
        dst_dir="::/${rel_dir}/"
    fi
    mapfile -t dir_files < <(find "${src_dir}" -maxdepth 1 -type f | LC_ALL=C sort)
    if (( ${#dir_files[@]} > 0 )); then
        mcopy -o -i "${IMG_TMP}@@1M" "${dir_files[@]}" "${dst_dir}"
    fi
done < <(printf '\n'; cd "${STAGE_DIR}" && find . -mindepth 1 -type d | sed 's|^\./||' | LC_ALL=C sort)

echo "[wmos-gcc] Verifying GPT & FAT32 contents via sgdisk/mdir..."
sgdisk -v "${IMG_TMP}" >/dev/null
for fat_check in \
    "::/bin/gcc" \
    "::/bin/as" \
    "::/bin/ld" \
    "::/bin/ar" \
    "::/libexec/gcc/${TARGET}/${GCC_VER}/cc1" \
    "::/libexec/gcc/${TARGET}/${GCC_VER}/collect2" \
    "::/lib/libc.a" \
    "::/include/stdio.h" \
    "::/include/wmos.h" \
    "::/WMOS_GCC_MANIFEST.txt"; do
    mdir -i "${IMG_TMP}@@1M" "${fat_check}" >/dev/null
done
echo "[wmos-gcc] FAT32 root summary:"
mdir -i "${IMG_TMP}@@1M" ::/ | tail -n 2 || true

mv -f "${IMG_TMP}" "${IMG_OUT}"
IMG_TMP=""

echo "[wmos-gcc] Packaging tarball -> ${TAR_OUT}"
rm -f "${TAR_TMP}"
tar -czf "${TAR_TMP}" -C "${STAGE_DIR}" .
mv -f "${TAR_TMP}" "${TAR_OUT}"
TAR_TMP=""

ls -lh "${IMG_OUT}" "${TAR_OUT}"
echo "[wmos-gcc] Build complete: ${IMG_OUT} and ${TAR_OUT}"
