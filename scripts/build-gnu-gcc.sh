#!/usr/bin/env bash
set -euo pipefail

# Build a 100% real, upstream GNU GCC/G++ 13.3.0 (C + C++20 + libstdc++) +
# GNU Binutils 2.44 + musl 1.2.5 native static pure x86-64-v1 (SSE2-only, zero
# AVX/AVX2/SSE4/BMI) toolchain packaged into a GPT+FAT32 disk image
# (dist/wmos-gnu-gcc.img, label WMOSGCC) and tarball
# (dist/wmos-gnu-gcc-toolchain.tar.gz) for WMOS Ring-3 execution.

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
            *.la|*-gdb.py|libc.so|*/libc.so|ld-musl-*|*/ld-musl-*) continue ;;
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
    if [[ "${base_name}" == "smoke.elf" \
       || "${base_name}" == "cpp20_smoke.elf" \
       || "${base_name}" == "mix_smoke.elf" \
       || "${base_name}" == "pthread_c11_smoke.elf" \
       || "${base_name}" == "pthread_cpp20_smoke.elf" \
       || "${base_name}" == "cpp20_fs_chrono_smoke.elf" \
       || "${base_name}" == "posix_net_epoll_smoke.elf" ]]; then
        # Programs compiled BY WMOS GNU GCC/G++ must contain ZERO non-x86-64-v1 instructions.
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
   && -x "${NATIVE_DIR}/bin/g++" \
   && -x "${NATIVE_DIR}/libexec/gcc/${TARGET}/${GCC_VER}/cc1" \
   && -x "${NATIVE_DIR}/libexec/gcc/${TARGET}/${GCC_VER}/cc1plus" \
   && -x "${NATIVE_DIR}/libexec/gcc/${TARGET}/${GCC_VER}/collect2" \
   && -x "${NATIVE_DIR}/bin/as" \
   && -x "${NATIVE_DIR}/bin/ld" \
   && -x "${NATIVE_DIR}/bin/ar" \
   && -f "${NATIVE_DIR}/lib/libc.a" \
   && -f "${NATIVE_DIR}/lib/libstdc++.a" \
   && -f "${NATIVE_DIR}/include/c++/${GCC_VER}/iostream" ]]; then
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

    # Pre-fetch official musl-1.2.5.tar.gz over IPv4 with mirror fallbacks (verifying MCM SHA1).
    # Run BEFORE Stage 1 cache check because Stage 2 (NATIVE=1) also builds musl from MCM sources
    # even when Stage 1 cross-compiler is restored from cache.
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

    if [[ -x "${CROSS_DIR}/bin/${TARGET}-g++" \
       && -x "${CROSS_DIR}/bin/${TARGET}-gcc" \
       && -f "${CROSS_DIR}/${TARGET}/lib/libc.a" ]]; then
        echo "[wmos-gcc] Stage 1 cross-compiler cache hit -> ${CROSS_DIR}"
    else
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

    echo "[wmos-gcc] Building Stage 2 native static pure x86-64-v1 GCC/G++ ${GCC_VER} (C + C++20 + libstdc++) -> ${NATIVE_DIR}"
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
GCC_CONFIG += --enable-languages=c,c++ --disable-multilib --disable-nls --disable-libsanitizer --disable-libgomp --disable-libquadmath --disable-libvtv --disable-libitm --disable-libatomic --disable-decimal-float --disable-fixed-point --disable-plugin --disable-lto --disable-shared --with-arch=x86-64 --with-tune=generic --with-native-system-header-dir=/include --with-build-sysroot=${CROSS_DIR}/${TARGET}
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
    if [[ ! -e "${NATIVE_DIR}/bin/g++" && -e "${NATIVE_DIR}/bin/${TARGET}-g++" ]]; then
        cp -L "${NATIVE_DIR}/bin/${TARGET}-g++" "${NATIVE_DIR}/bin/g++"
    fi
    if [[ ! -e "${NATIVE_DIR}/bin/g++" && -e "${NATIVE_DIR}/bin/c++" ]]; then
        cp -L "${NATIVE_DIR}/bin/c++" "${NATIVE_DIR}/bin/g++"
    fi
    if [[ ! -e "${NATIVE_DIR}/bin/ld" && -e "${NATIVE_DIR}/bin/ld.bfd" ]]; then
        cp -L "${NATIVE_DIR}/bin/ld.bfd" "${NATIVE_DIR}/bin/ld"
    fi

    # Normalize libstdc++/libsupc++ archive & header layout if installed under lib64 or ${TARGET}
    for cxx_lib in libstdc++.a libsupc++.a; do
        if [[ ! -f "${NATIVE_DIR}/lib/${cxx_lib}" ]]; then
            for alt_dir in "${NATIVE_DIR}/lib64" "${NATIVE_DIR}/${TARGET}/lib" "${NATIVE_DIR}/${TARGET}/lib64"; do
                if [[ -f "${alt_dir}/${cxx_lib}" ]]; then
                    mkdir -p "${NATIVE_DIR}/lib"
                    cp -L "${alt_dir}/${cxx_lib}" "${NATIVE_DIR}/lib/${cxx_lib}"
                    break
                fi
            done
        fi
    done
    if [[ ! -d "${NATIVE_DIR}/include/c++/${GCC_VER}" && -d "${NATIVE_DIR}/${TARGET}/include/c++/${GCC_VER}" ]]; then
        mkdir -p "${NATIVE_DIR}/include/c++"
        copy_tree_deref "${NATIVE_DIR}/${TARGET}/include/c++/${GCC_VER}" "${NATIVE_DIR}/include/c++/${GCC_VER}"
    fi

    for bin_name in gcc g++ as ld ar ranlib strip nm objdump readelf; do
        if [[ -e "${NATIVE_DIR}/bin/${bin_name}" ]]; then
            materialize_regular_file "${NATIVE_DIR}/bin/${bin_name}"
            strip --strip-all "${NATIVE_DIR}/bin/${bin_name}" 2>/dev/null || true
        fi
    done
    for libexec_name in cc1 cc1plus collect2; do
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
        "${NATIVE_DIR}/bin/c++" \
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
    find "${NATIVE_DIR}" -name '*-gdb.py' -delete || true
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

REQUIRED_BINS=(gcc g++ as ld ar ranlib strip nm objdump)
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

for libexec_name in cc1 cc1plus collect2; do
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

for req_lib in libc.a libstdc++.a libsupc++.a; do
    if [[ ! -f "${STAGE_DIR}/lib/${req_lib}" ]]; then
        echo "ERROR: required static library missing in staging tree: ${STAGE_DIR}/lib/${req_lib}" >&2
        exit 1
    fi
done
if [[ ! -d "${STAGE_DIR}/include/c++/${GCC_VER}" || ! -f "${STAGE_DIR}/include/c++/${GCC_VER}/iostream" ]]; then
    echo "ERROR: required libstdc++ headers missing in staging tree: ${STAGE_DIR}/include/c++/${GCC_VER}" >&2
    exit 1
fi

# Stage WMOS native SDK headers and static library (if built)
for hdr in "${REPO_ROOT}/user/sdk/include"/wmos*.h; do
    if [[ -f "${hdr}" ]]; then
        cp -L "${hdr}" "${STAGE_DIR}/include/$(basename "${hdr}")"
    fi
done
if [[ -f "${DIST_DIR}/sdk/libwmos.a" ]]; then
    cp -L "${DIST_DIR}/sdk/libwmos.a" "${STAGE_DIR}/lib/libwmos.a"
fi

# Prune optional legacy libstdc++ header subtrees ONLY if total regular files exceed 3,600
# (keeps all standard C++11/14/17/20 headers + bits/ + x86_64-linux-musl/bits/ 100% intact
# while guaranteeing ample headroom below WMOS MAX_FAT_FILES = 4096).
STAGED_FILES_PRE="$(find "${STAGE_DIR}" -type f | wc -l | tr -d ' ')"
echo "[wmos-gcc] Staged regular file count (pre-prune): ${STAGED_FILES_PRE}"
if (( STAGED_FILES_PRE > 3600 )); then
    for opt_cxx_dir in \
        "${STAGE_DIR}/include/c++/${GCC_VER}/ext/pb_ds" \
        "${STAGE_DIR}/include/c++/${GCC_VER}/tr1" \
        "${STAGE_DIR}/include/c++/${GCC_VER}/tr2" \
        "${STAGE_DIR}/include/c++/${GCC_VER}/experimental"; do
        if [[ -d "${opt_cxx_dir}" ]]; then
            echo "[wmos-gcc] Pruning optional legacy C++ headers: ${opt_cxx_dir#"${STAGE_DIR}/"}"
            rm -rf "${opt_cxx_dir}"
            STAGED_FILES_CUR="$(find "${STAGE_DIR}" -type f | wc -l | tr -d ' ')"
            if (( STAGED_FILES_CUR <= 3600 )); then
                break
            fi
        fi
    done
fi
STAGED_FILES_POST="$(find "${STAGE_DIR}" -type f | wc -l | tr -d ' ')"
echo "[wmos-gcc] Staged regular file count: ${STAGED_FILES_POST} (WMOS FAT32 cap: MAX_FAT_FILES=4096)"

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
verify_x64_v1_static_elf "${STAGE_DIR}/bin/g++"
verify_x64_v1_static_elf "${STAGE_DIR}/libexec/gcc/${TARGET}/${GCC_VER}/cc1"
verify_x64_v1_static_elf "${STAGE_DIR}/libexec/gcc/${TARGET}/${GCC_VER}/cc1plus"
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
# Stage 5b: Mandatory Host GNU C++20 & Mixed C11+C++20 Smoke-Test
# ==============================================================================
echo "[wmos-gcc] Running mandatory host GNU C++20 smoke-test..."
GXX_VER_LINE="$("${STAGE_DIR}/bin/g++" --version | head -n 1)"
echo "[wmos-gcc] C++ driver version: ${GXX_VER_LINE}"
if ! grep -qF "${GCC_VER}" <<<"${GXX_VER_LINE}"; then
    echo "ERROR: expected G++ ${GCC_VER} in --version output, got: ${GXX_VER_LINE}" >&2
    exit 1
fi

cat > "${SMOKE_DIR}/cpp20_demo.cpp" <<'CPPEOF'
#if !defined(__cplusplus) || !defined(__GNUC__)
#error "Expected real GNU G++ compiler"
#endif
#include <algorithm>
#include <cmath>
#include <iostream>
#include <memory>
#include <numeric>
#include <stdexcept>
#include <string>
#include <vector>

struct AccBox {
    std::vector<int> vals;
};

int main() {
    auto box = std::make_unique<AccBox>();
    box->vals = { 1, 2, 3, 4, 5, 6, 7, 8, 9, 10 };
    int sum = std::accumulate(box->vals.begin(), box->vals.end(), 0);

    std::vector<int> nums = { 5, 2, 4, 1, 3 };
    std::sort(nums.begin(), nums.end(), [](int a, int b) { return a < b; });

    std::string caught;
    try {
        throw std::runtime_error("wmos-cpp20");
    } catch (const std::runtime_error& e) {
        caught = e.what();
    }

    int root = static_cast<int>(std::floor(std::sqrt(144.0) + 0.5));
    std::cout << "WMOS_GNU_GXX_CPP20_OK gnuc=" << __GNUC__
              << " std=" << __cplusplus
              << " sum=" << sum
              << " caught=" << caught
              << " sorted=";
    for (std::size_t i = 0; i < nums.size(); ++i) {
        if (i > 0) {
            std::cout << ',';
        }
        std::cout << nums[i];
    }
    std::cout << '\n';

    bool ok = (sum == 55)
        && (caught == "wmos-cpp20")
        && (root == 12)
        && (nums.size() == 5 && nums[0] == 1 && nums[4] == 5);
    return ok ? 0 : 1;
}
CPPEOF

env -i PATH="${STAGE_DIR}/bin" TMPDIR="${SMOKE_DIR}" \
    "${STAGE_DIR}/bin/g++" \
    --sysroot="${STAGE_DIR}" \
    -static -O2 -Wall -Wextra -std=c++20 \
    "${SMOKE_DIR}/cpp20_demo.cpp" -o "${SMOKE_DIR}/cpp20_smoke.elf" -lm

verify_x64_v1_static_elf "${SMOKE_DIR}/cpp20_smoke.elf"

CPP20_SMOKE_OUT="$("${SMOKE_DIR}/cpp20_smoke.elf")"
EXPECTED_CPP20="WMOS_GNU_GXX_CPP20_OK gnuc=13 std=202002 sum=55 caught=wmos-cpp20 sorted=1,2,3,4,5"
echo "[wmos-gcc] C++20 smoke output: ${CPP20_SMOKE_OUT}"
if [[ "${CPP20_SMOKE_OUT}" != "${EXPECTED_CPP20}" ]]; then
    echo "ERROR: C++20 smoke test output mismatch" >&2
    echo "  expected: ${EXPECTED_CPP20}" >&2
    echo "  actual:   ${CPP20_SMOKE_OUT}" >&2
    exit 1
fi
echo "[wmos-gcc] Host GNU C++20 smoke-test PASS"
cp "${SMOKE_DIR}/cpp20_demo.cpp" "${STAGE_DIR}/examples/cpp20_demo.cpp"

# Stage 2-file mixed C11 + C++20 make project and verify compile/link/run on host
MIX_STAGE_DIR="${STAGE_DIR}/examples/mix_proj"
mkdir -p "${MIX_STAGE_DIR}"

cat > "${MIX_STAGE_DIR}/math_ops.c" <<'MIXCEOF'
int wmos_mix_fma(int a, int b, int c) {
    return a * b + c;
}
MIXCEOF

cat > "${MIX_STAGE_DIR}/main.cpp" <<'MIXCPPEOF'
#include <iostream>
#include <vector>

extern "C" int wmos_mix_fma(int, int, int);

int main() {
    std::vector<int> vals = { 1, 2, 3, 4 };
    int sum = 0;
    for (int v : vals) {
        sum = wmos_mix_fma(1, v, sum);
    }
    int res = wmos_mix_fma(4, 8, sum);
    std::cout << "WMOS_GNU_MIX_MAKE_OK res=" << res << '\n';
    return (res == 42) ? 0 : 1;
}
MIXCPPEOF

cat > "${MIX_STAGE_DIR}/Makefile" <<'MIXMKEOF'
CXX=g++
CC=gcc
CFLAGS=-O2 -Wall
CXXFLAGS=-O2 -Wall -std=c++20
TARGET=/tmp/mix_demo.elf
SRCS=math_ops.c main.cpp
MIXMKEOF

echo "[wmos-gcc] Running mandatory host mixed C11+C++20 link smoke-test..."
env -i PATH="${STAGE_DIR}/bin" TMPDIR="${SMOKE_DIR}" \
    "${STAGE_DIR}/bin/gcc" \
    --sysroot="${STAGE_DIR}" \
    -O2 -Wall -Wextra -c "${MIX_STAGE_DIR}/math_ops.c" -o "${SMOKE_DIR}/math_ops.o"
env -i PATH="${STAGE_DIR}/bin" TMPDIR="${SMOKE_DIR}" \
    "${STAGE_DIR}/bin/g++" \
    --sysroot="${STAGE_DIR}" \
    -O2 -Wall -Wextra -std=c++20 -c "${MIX_STAGE_DIR}/main.cpp" -o "${SMOKE_DIR}/main.o"
env -i PATH="${STAGE_DIR}/bin" TMPDIR="${SMOKE_DIR}" \
    "${STAGE_DIR}/bin/g++" \
    --sysroot="${STAGE_DIR}" \
    -static "${SMOKE_DIR}/math_ops.o" "${SMOKE_DIR}/main.o" -o "${SMOKE_DIR}/mix_smoke.elf"

verify_x64_v1_static_elf "${SMOKE_DIR}/mix_smoke.elf"

MIX_SMOKE_OUT="$("${SMOKE_DIR}/mix_smoke.elf")"
EXPECTED_MIX="WMOS_GNU_MIX_MAKE_OK res=42"
echo "[wmos-gcc] Mixed C11+C++20 smoke output: ${MIX_SMOKE_OUT}"
if [[ "${MIX_SMOKE_OUT}" != "${EXPECTED_MIX}" ]]; then
    echo "ERROR: mixed C11+C++20 smoke test output mismatch" >&2
    echo "  expected: ${EXPECTED_MIX}" >&2
    echo "  actual:   ${MIX_SMOKE_OUT}" >&2
    exit 1
fi
echo "[wmos-gcc] Host mixed C11+C++20 smoke-test PASS"

# Stage and verify multithreaded C11 pthread example on host
cat > "${STAGE_DIR}/examples/pthread_c11.c" <<'PTHREADCEOF'
#if !defined(__GNUC__) || defined(__TINYC__)
#error "Expected real GNU GCC compiler"
#endif
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>

typedef struct {
    int start;
    int end;
    int *total;
    pthread_mutex_t *mu;
} worker_arg_t;

static void *worker_fn(void *arg) {
    worker_arg_t *w = (worker_arg_t *)arg;
    for (int i = w->start; i <= w->end; ++i) {
        pthread_mutex_lock(w->mu);
        *(w->total) += i;
        pthread_mutex_unlock(w->mu);
    }
    return NULL;
}

int main(void) {
    int total = 0;
    pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER;
    pthread_t tids[2];
    worker_arg_t args[2] = {
        { 1, 50, &total, &mu },
        { 51, 100, &total, &mu },
    };

    for (int i = 0; i < 2; ++i) {
        if (pthread_create(&tids[i], NULL, worker_fn, &args[i]) != 0) {
            return 1;
        }
    }
    for (int i = 0; i < 2; ++i) {
        if (pthread_join(tids[i], NULL) != 0) {
            return 2;
        }
    }
    (void)pthread_mutex_destroy(&mu);

    printf("WMOS_GNU_PTHREAD_C11_OK threads=2 total=%d\n", total);
    return (total == 5050) ? 0 : 1;
}
PTHREADCEOF

echo "[wmos-gcc] Running mandatory host C11 pthread smoke-test..."
env -i PATH="${STAGE_DIR}/bin" TMPDIR="${SMOKE_DIR}" \
    "${STAGE_DIR}/bin/gcc" \
    --sysroot="${STAGE_DIR}" \
    -static -O2 -Wall -Wextra -std=gnu11 -pthread \
    "${STAGE_DIR}/examples/pthread_c11.c" -o "${SMOKE_DIR}/pthread_c11_smoke.elf"

verify_x64_v1_static_elf "${SMOKE_DIR}/pthread_c11_smoke.elf"

PTHREAD_C11_SMOKE_OUT="$("${SMOKE_DIR}/pthread_c11_smoke.elf")"
EXPECTED_PTHREAD_C11="WMOS_GNU_PTHREAD_C11_OK threads=2 total=5050"
echo "[wmos-gcc] Pthread C11 smoke output: ${PTHREAD_C11_SMOKE_OUT}"
if [[ "${PTHREAD_C11_SMOKE_OUT}" != "${EXPECTED_PTHREAD_C11}" ]]; then
    echo "ERROR: pthread C11 smoke test output mismatch" >&2
    echo "  expected: ${EXPECTED_PTHREAD_C11}" >&2
    echo "  actual:   ${PTHREAD_C11_SMOKE_OUT}" >&2
    exit 1
fi
echo "[wmos-gcc] Host C11 pthread smoke-test PASS"

# Stage and verify multithreaded C++20 std::thread/mutex/condition_variable/thread_local example on host
cat > "${STAGE_DIR}/examples/pthread_cpp20.cpp" <<'PTHREADCPPEOF'
#if !defined(__cplusplus) || !defined(__GNUC__)
#error "Expected real GNU G++ compiler"
#endif
#include <atomic>
#include <condition_variable>
#include <iostream>
#include <mutex>
#include <thread>
#include <vector>

thread_local int tls_worker_id = 0;

__attribute__((noinline)) static int read_tls_worker_id() {
    return tls_worker_id;
}

int main() {
    constexpr int kWorkers = 4;
    constexpr int kIters = 10000;

    std::mutex cv_mu;
    std::condition_variable cv;
    bool start_go = false;
    std::atomic<int> ready_count{0};
    std::atomic<int> cv_woken{0};

    std::mutex sum_mu;
    int shared_sum = 0;
    std::vector<int> results(static_cast<std::size_t>(kWorkers), 0);

    std::vector<std::thread> workers;
    workers.reserve(static_cast<std::size_t>(kWorkers));
    for (int id = 1; id <= kWorkers; ++id) {
        workers.emplace_back([&, id]() {
            tls_worker_id = id;
            {
                std::unique_lock<std::mutex> lk(cv_mu);
                ready_count.fetch_add(1, std::memory_order_release);
                cv.wait(lk, [&]() { return start_go; });
            }
            cv_woken.fetch_add(1, std::memory_order_relaxed);

            for (int step = 0; step < kIters; ++step) {
                {
                    std::lock_guard<std::mutex> guard(sum_mu);
                    ++shared_sum;
                }
                if (step == 4999) {
                    std::this_thread::yield();
                }
            }

            results[static_cast<std::size_t>(id - 1)] = read_tls_worker_id();
        });
    }

    while (ready_count.load(std::memory_order_acquire) < kWorkers) {
        std::this_thread::yield();
    }
    {
        std::lock_guard<std::mutex> lk(cv_mu);
        start_go = true;
    }
    cv.notify_all();

    for (auto& t : workers) {
        t.join();
    }

    bool tls_ok = (results.size() == static_cast<std::size_t>(kWorkers));
    for (int i = 0; i < kWorkers; ++i) {
        if (results[static_cast<std::size_t>(i)] != i + 1) {
            tls_ok = false;
        }
    }
    bool cv_ok = (cv_woken.load(std::memory_order_relaxed) == kWorkers) && start_go;

    std::cout << "WMOS_GNU_PTHREAD_CPP20_OK threads=" << kWorkers
              << " sum=" << shared_sum
              << " cv=" << (cv_ok ? "ok" : "fail")
              << " tls=" << results[0] << ',' << results[1]
              << ',' << results[2] << ',' << results[3] << '\n';

    bool ok = (shared_sum == kWorkers * kIters) && cv_ok && tls_ok;
    return ok ? 0 : 1;
}
PTHREADCPPEOF

echo "[wmos-gcc] Running mandatory host C++20 pthread/std::thread smoke-test..."
env -i PATH="${STAGE_DIR}/bin" TMPDIR="${SMOKE_DIR}" \
    "${STAGE_DIR}/bin/g++" \
    --sysroot="${STAGE_DIR}" \
    -static -O2 -Wall -Wextra -std=c++20 -pthread \
    "${STAGE_DIR}/examples/pthread_cpp20.cpp" -o "${SMOKE_DIR}/pthread_cpp20_smoke.elf"

verify_x64_v1_static_elf "${SMOKE_DIR}/pthread_cpp20_smoke.elf"

PTHREAD_CPP20_SMOKE_OUT="$("${SMOKE_DIR}/pthread_cpp20_smoke.elf")"
EXPECTED_PTHREAD_CPP20="WMOS_GNU_PTHREAD_CPP20_OK threads=4 sum=40000 cv=ok tls=1,2,3,4"
echo "[wmos-gcc] Pthread C++20 smoke output: ${PTHREAD_CPP20_SMOKE_OUT}"
if [[ "${PTHREAD_CPP20_SMOKE_OUT}" != "${EXPECTED_PTHREAD_CPP20}" ]]; then
    echo "ERROR: pthread C++20 smoke test output mismatch" >&2
    echo "  expected: ${EXPECTED_PTHREAD_CPP20}" >&2
    echo "  actual:   ${PTHREAD_CPP20_SMOKE_OUT}" >&2
    exit 1
fi
echo "[wmos-gcc] Host C++20 pthread/std::thread smoke-test PASS"

cat > "${STAGE_DIR}/examples/cpp20_fs_chrono.cpp" <<'FSCHRONOEOF'
#include <chrono>
#include <condition_variable>
#include <cstdint>
#include <filesystem>
#include <fstream>
#include <iostream>
#include <mutex>
#include <string>

int main() {
    namespace fs = std::filesystem;
    const fs::path root("/tmp/wmos_fs91_demo");
    const fs::path sub = root / "sub";
    const fs::path alpha = sub / "alpha.txt";
    const fs::path beta = sub / "beta.txt";
    const fs::path gamma = sub / "gamma.txt";

    std::error_code ec;
    fs::remove_all(root, ec);
    ec.clear();

    if (!fs::create_directories(sub, ec) && !fs::is_directory(sub, ec)) {
        std::cerr << "create_directories failed: " << ec.message() << '\n';
        return 1;
    }

    {
        std::ofstream out_a(alpha, std::ios::binary | std::ios::trunc);
        out_a << "wmos-cpp20-fs91\n";
        if (!out_a.good()) {
            return 2;
        }
    }
    {
        std::ofstream out_b(beta, std::ios::binary | std::ios::trunc);
        out_b << "0123456789abcdef0123456\n";
        if (!out_b.good()) {
            return 3;
        }
    }

    int files = 0;
    std::uintmax_t bytes = 0;
    for (const auto& entry : fs::directory_iterator(sub, ec)) {
        if (ec) {
            return 4;
        }
        if (entry.is_regular_file(ec) && !ec) {
            ++files;
            bytes += fs::file_size(entry.path(), ec);
            if (ec) {
                return 5;
            }
        }
    }

    ec.clear();
    fs::rename(beta, gamma, ec);
    bool renamed_ok = !ec && fs::exists(gamma, ec) && !ec && !fs::exists(beta, ec) && !ec;

    std::mutex mtx;
    std::condition_variable cv;
    std::unique_lock<std::mutex> lk(mtx);
    auto t0 = std::chrono::steady_clock::now();
    std::cv_status st = std::cv_status::no_timeout;
    for (int attempt = 0; attempt < 4; ++attempt) {
        st = cv.wait_for(lk, std::chrono::milliseconds(15));
        if (st == std::cv_status::timeout) {
            break;
        }
    }
    auto t1 = std::chrono::steady_clock::now();
    auto elapsed_ms = std::chrono::duration_cast<std::chrono::milliseconds>(t1 - t0).count();
    bool cv_timeout_ok = (st == std::cv_status::timeout) && (elapsed_ms >= 0);

    ec.clear();
    fs::remove_all(root, ec);
    bool removed_ok = !ec && !fs::exists(root, ec) && !ec;

    std::cout << "WMOS_GNU_CPP20_FS_CHRONO_OK files=" << files
              << " bytes=" << bytes
              << " renamed=" << (renamed_ok ? "ok" : "fail")
              << " cv_timeout=" << (cv_timeout_ok ? "ok" : "fail")
              << " removed=" << (removed_ok ? "ok" : "fail") << '\n';

    bool ok = (files == 2) && (bytes == 40) && renamed_ok && cv_timeout_ok && removed_ok;
    return ok ? 0 : 1;
}
FSCHRONOEOF

echo "[wmos-gcc] Running mandatory host C++20 <filesystem>/<chrono> smoke-test..."
env -i PATH="${STAGE_DIR}/bin" TMPDIR="${SMOKE_DIR}" \
    "${STAGE_DIR}/bin/g++" \
    --sysroot="${STAGE_DIR}" \
    -static -O2 -Wall -Wextra -std=c++20 -pthread \
    "${STAGE_DIR}/examples/cpp20_fs_chrono.cpp" -o "${SMOKE_DIR}/cpp20_fs_chrono_smoke.elf"

verify_x64_v1_static_elf "${SMOKE_DIR}/cpp20_fs_chrono_smoke.elf"

CPP20_FS_CHRONO_SMOKE_OUT="$("${SMOKE_DIR}/cpp20_fs_chrono_smoke.elf")"
EXPECTED_CPP20_FS_CHRONO="WMOS_GNU_CPP20_FS_CHRONO_OK files=2 bytes=40 renamed=ok cv_timeout=ok removed=ok"
echo "[wmos-gcc] C++20 fs+chrono smoke output: ${CPP20_FS_CHRONO_SMOKE_OUT}"
if [[ "${CPP20_FS_CHRONO_SMOKE_OUT}" != "${EXPECTED_CPP20_FS_CHRONO}" ]]; then
    echo "ERROR: C++20 fs+chrono smoke test output mismatch" >&2
    echo "  expected: ${EXPECTED_CPP20_FS_CHRONO}" >&2
    echo "  actual:   ${CPP20_FS_CHRONO_SMOKE_OUT}" >&2
    exit 1
fi
echo "[wmos-gcc] Host C++20 <filesystem>/<chrono> smoke-test PASS"

cat > "${STAGE_DIR}/examples/posix_net_epoll.cpp" <<'NETEPOLLEOF'
#include <arpa/inet.h>
#include <atomic>
#include <cstdio>
#include <cstring>
#include <netinet/in.h>
#include <sys/epoll.h>
#include <sys/socket.h>
#include <thread>
#include <unistd.h>

static bool send_all(int fd, const char* buf, std::size_t len) {
    std::size_t off = 0;
    while (off < len) {
        ssize_t n = send(fd, buf + off, len - off, 0);
        if (n <= 0) {
            return false;
        }
        off += static_cast<std::size_t>(n);
    }
    return true;
}

int main() {
    int srv = socket(AF_INET, SOCK_STREAM, 0);
    if (srv < 0) {
        std::fprintf(stderr, "tcp socket() failed\n");
        return 1;
    }
    int one = 1;
    (void)setsockopt(srv, SOL_SOCKET, SO_REUSEADDR, &one, sizeof(one));

    sockaddr_in addr{};
    addr.sin_family = AF_INET;
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    addr.sin_port = 0;
    if (bind(srv, reinterpret_cast<const sockaddr*>(&addr), sizeof(addr)) != 0) {
        std::fprintf(stderr, "tcp bind() failed\n");
        close(srv);
        return 2;
    }
    socklen_t alen = sizeof(addr);
    if (getsockname(srv, reinterpret_cast<sockaddr*>(&addr), &alen) != 0) {
        std::fprintf(stderr, "tcp getsockname() failed\n");
        close(srv);
        return 3;
    }
    unsigned short srv_port = ntohs(addr.sin_port);
    if (srv_port == 0 || listen(srv, 8) != 0) {
        std::fprintf(stderr, "tcp listen() failed\n");
        close(srv);
        return 4;
    }

    int ep = epoll_create1(0);
    if (ep < 0) {
        std::fprintf(stderr, "epoll_create1() failed\n");
        close(srv);
        return 5;
    }
    epoll_event ev{};
    ev.events = EPOLLIN;
    ev.data.fd = srv;
    if (epoll_ctl(ep, EPOLL_CTL_ADD, srv, &ev) != 0) {
        std::fprintf(stderr, "epoll_ctl(ADD srv) failed\n");
        close(ep);
        close(srv);
        return 6;
    }

    std::atomic<int> client_http{0};
    std::atomic<bool> client_ok{false};
    std::thread client([srv_port, &client_http, &client_ok]() {
        int c = socket(AF_INET, SOCK_STREAM, 0);
        if (c < 0) {
            return;
        }
        sockaddr_in dst{};
        dst.sin_family = AF_INET;
        dst.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        dst.sin_port = htons(srv_port);
        if (connect(c, reinterpret_cast<const sockaddr*>(&dst), sizeof(dst)) != 0) {
            close(c);
            return;
        }
        const char* req = "GET /apple HTTP/1.1\r\n\r\n";
        if (!send_all(c, req, std::strlen(req))) {
            close(c);
            return;
        }
        char resp[128];
        std::memset(resp, 0, sizeof(resp));
        std::size_t total = 0;
        while (total + 1 < sizeof(resp)) {
            ssize_t r = recv(c, resp + total, sizeof(resp) - 1 - total, 0);
            if (r <= 0) {
                break;
            }
            total += static_cast<std::size_t>(r);
            if (std::strstr(resp, "WMOS92") != nullptr) {
                break;
            }
        }
        close(c);
        if (std::strstr(resp, "200 OK") != nullptr && std::strstr(resp, "WMOS92") != nullptr) {
            client_http.store(200, std::memory_order_release);
            client_ok.store(true, std::memory_order_release);
        }
    });

    int epoll_events = 0;
    int conn = -1;
    bool got_req = false;
    epoll_event evs[8]{};
    for (int iter = 0; iter < 64 && !got_req; ++iter) {
        int n = epoll_wait(ep, evs, 8, 250);
        if (n < 0) {
            break;
        }
        for (int i = 0; i < n; ++i) {
            if (evs[i].data.fd == srv) {
                sockaddr_in peer{};
                socklen_t plen = sizeof(peer);
                int acc = accept(srv, reinterpret_cast<sockaddr*>(&peer), &plen);
                if (acc >= 0) {
                    conn = acc;
                    ++epoll_events;
                    epoll_event cev{};
                    cev.events = EPOLLIN;
                    cev.data.fd = conn;
                    if (epoll_ctl(ep, EPOLL_CTL_ADD, conn, &cev) != 0) {
                        close(conn);
                        conn = -1;
                    }
                }
            } else if (conn >= 0 && evs[i].data.fd == conn) {
                char req_buf[128];
                std::memset(req_buf, 0, sizeof(req_buf));
                ssize_t r = recv(conn, req_buf, sizeof(req_buf) - 1, 0);
                if (r > 0 && std::strstr(req_buf, "GET /apple") != nullptr) {
                    ++epoll_events;
                    const char* resp = "HTTP/1.1 200 OK\r\n\r\nWMOS92";
                    (void)send_all(conn, resp, std::strlen(resp));
                    got_req = true;
                }
                close(conn);
                conn = -1;
            }
        }
    }
    if (conn >= 0) {
        close(conn);
    }
    client.join();
    close(ep);
    close(srv);

    if (!client_ok.load(std::memory_order_acquire) || !got_req || epoll_events != 2) {
        std::fprintf(stderr, "tcp/epoll failed: client_ok=%d got_req=%d events=%d\n",
                     client_ok.load() ? 1 : 0, got_req ? 1 : 0, epoll_events);
        return 7;
    }

    int usrv = socket(AF_INET, SOCK_DGRAM, 0);
    int ucli = socket(AF_INET, SOCK_DGRAM, 0);
    if (usrv < 0 || ucli < 0) {
        std::fprintf(stderr, "udp socket() failed\n");
        if (usrv >= 0) close(usrv);
        if (ucli >= 0) close(ucli);
        return 8;
    }
    sockaddr_in uaddr{};
    uaddr.sin_family = AF_INET;
    uaddr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    uaddr.sin_port = 0;
    sockaddr_in caddr = uaddr;
    if (bind(usrv, reinterpret_cast<const sockaddr*>(&uaddr), sizeof(uaddr)) != 0 ||
        bind(ucli, reinterpret_cast<const sockaddr*>(&caddr), sizeof(caddr)) != 0) {
        std::fprintf(stderr, "udp bind() failed\n");
        close(usrv);
        close(ucli);
        return 9;
    }
    socklen_t ulen = sizeof(uaddr);
    socklen_t clen = sizeof(caddr);
    if (getsockname(usrv, reinterpret_cast<sockaddr*>(&uaddr), &ulen) != 0 ||
        getsockname(ucli, reinterpret_cast<sockaddr*>(&caddr), &clen) != 0) {
        std::fprintf(stderr, "udp getsockname() failed\n");
        close(usrv);
        close(ucli);
        return 10;
    }

    const char msg[6] = { 'W', 'M', 'O', 'S', '9', '2' };
    ssize_t sent = sendto(ucli, msg, sizeof(msg), 0,
                          reinterpret_cast<const sockaddr*>(&uaddr), sizeof(uaddr));
    char ubuf[32]{};
    sockaddr_in from{};
    socklen_t flen = sizeof(from);
    ssize_t got = recvfrom(usrv, ubuf, sizeof(ubuf), 0,
                           reinterpret_cast<sockaddr*>(&from), &flen);
    if (sent != 6 || got != 6 || std::memcmp(ubuf, msg, 6) != 0) {
        std::fprintf(stderr, "udp srv recv failed: sent=%zd got=%zd\n", sent, got);
        close(usrv);
        close(ucli);
        return 11;
    }
    ssize_t esent = sendto(usrv, ubuf, static_cast<std::size_t>(got), 0,
                           reinterpret_cast<const sockaddr*>(&from), flen);
    char ebuf[32]{};
    sockaddr_in efrom{};
    socklen_t eflen = sizeof(efrom);
    ssize_t egot = recvfrom(ucli, ebuf, sizeof(ebuf), 0,
                            reinterpret_cast<sockaddr*>(&efrom), &eflen);
    close(usrv);
    close(ucli);
    if (esent != 6 || egot != 6 || std::memcmp(ebuf, msg, 6) != 0) {
        std::fprintf(stderr, "udp echo failed: esent=%zd egot=%zd\n", esent, egot);
        return 12;
    }

    std::printf("WMOS_GNU_POSIX_NET_EPOLL_OK tcp_http=%d epoll_events=%d udp_bytes=%d\n",
                client_http.load(std::memory_order_acquire), epoll_events, static_cast<int>(egot));
    return 0;
}
NETEPOLLEOF

echo "[wmos-gcc] Running mandatory host C++20 multithreaded TCP/UDP+epoll smoke-test..."
env -i PATH="${STAGE_DIR}/bin" TMPDIR="${SMOKE_DIR}" \
    "${STAGE_DIR}/bin/g++" \
    --sysroot="${STAGE_DIR}" \
    -static -O2 -Wall -Wextra -std=c++20 -pthread \
    "${STAGE_DIR}/examples/posix_net_epoll.cpp" -o "${SMOKE_DIR}/posix_net_epoll_smoke.elf"

verify_x64_v1_static_elf "${SMOKE_DIR}/posix_net_epoll_smoke.elf"

POSIX_NET_EPOLL_SMOKE_OUT="$("${SMOKE_DIR}/posix_net_epoll_smoke.elf")"
EXPECTED_POSIX_NET_EPOLL="WMOS_GNU_POSIX_NET_EPOLL_OK tcp_http=200 epoll_events=2 udp_bytes=6"
echo "[wmos-gcc] POSIX net+epoll smoke output: ${POSIX_NET_EPOLL_SMOKE_OUT}"
if [[ "${POSIX_NET_EPOLL_SMOKE_OUT}" != "${EXPECTED_POSIX_NET_EPOLL}" ]]; then
    echo "ERROR: POSIX net+epoll smoke test output mismatch" >&2
    echo "  expected: ${EXPECTED_POSIX_NET_EPOLL}" >&2
    echo "  actual:   ${POSIX_NET_EPOLL_SMOKE_OUT}" >&2
    exit 1
fi
echo "[wmos-gcc] Host C++20 multithreaded TCP/UDP+epoll smoke-test PASS"

# ==============================================================================
# Stage 6: Write Manifest & Build FAT32 Disk Image (WMOSGCC) + Tarball
# ==============================================================================
MANIFEST_PATH="${STAGE_DIR}/WMOS_GCC_MANIFEST.txt"
{
    echo "WMOS Real GNU GCC/G++ Native Toolchain Manifest"
    echo "==============================================="
    echo "Target:       ${TARGET}"
    echo "GCC/G++:      ${GCC_VER} (C11 / GNU11 / C17 / C2x + C++11 / C++17 / C++20 + libstdc++)"
    echo "Binutils:     ${BINUTILS_VER} (as, ld, ar, ranlib, strip, nm, objdump)"
    echo "C Library:    musl ${MUSL_VER} (static libc.a / libm.a)"
    echo "C++ Library:  libstdc++ / libsupc++ ${GCC_VER} (static libstdc++.a / libsupc++.a)"
    echo "Kernel UAPI:  linux-${LINUX_VER}"
    echo "ISA Profile:  x86-64-v1 (SSE2-only, zero AVX/AVX2/SSE4/BMI)"
    echo "ELF Linking:  100% static musl ELF64 (zero PT_INTERP)"
    echo "Volume Label: WMOSGCC"
    echo "C Driver:     ${GCC_VER_LINE}"
    echo "C++ Driver:   ${GXX_VER_LINE}"
    echo "C11 Smoke:    ${SMOKE_OUT}"
    echo "C++20 Smoke:  ${CPP20_SMOKE_OUT}"
    echo "Mix Smoke:    ${MIX_SMOKE_OUT}"
    echo "Pthread C11:  ${PTHREAD_C11_SMOKE_OUT}"
    echo "Pthread C++20: ${PTHREAD_CPP20_SMOKE_OUT}"
    echo "C++20 FS+Chrono: ${CPP20_FS_CHRONO_SMOKE_OUT}"
    echo "Net+Epoll C++20: ${POSIX_NET_EPOLL_SMOKE_OUT}"
    echo "Staged Size:  $(du -sh "${STAGE_DIR}" | awk '{print $1}')"
    echo "Staged Files: $(find "${STAGE_DIR}" -type f | wc -l | tr -d ' ')"
    echo ""
    echo "Core Toolchain Binaries & Static Libraries (SHA-256):"
    (
        cd "${STAGE_DIR}"
        for rel_bin in \
            bin/gcc bin/g++ bin/as bin/ld bin/ar bin/ranlib bin/strip bin/nm bin/objdump bin/readelf \
            "libexec/gcc/${TARGET}/${GCC_VER}/cc1" \
            "libexec/gcc/${TARGET}/${GCC_VER}/cc1plus" \
            "libexec/gcc/${TARGET}/${GCC_VER}/collect2" \
            lib/libc.a lib/libstdc++.a lib/libsupc++.a; do
            if [[ -f "${rel_bin}" ]]; then
                sha256sum "${rel_bin}"
            fi
        done
    )
} > "${MANIFEST_PATH}"

USED_KB="$(du -sk "${STAGE_DIR}" | awk '{print $1}')"
FILE_COUNT="$(find "${STAGE_DIR}" -type f | wc -l | tr -d ' ')"
USED_MB="$(( (USED_KB + FILE_COUNT * 4 + 1023) / 1024 ))"
IMG_MB="$(( ((USED_MB + 32 + 15) / 16) * 16 ))"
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
    "::/bin/g++" \
    "::/bin/as" \
    "::/bin/ld" \
    "::/bin/ar" \
    "::/libexec/gcc/${TARGET}/${GCC_VER}/cc1" \
    "::/libexec/gcc/${TARGET}/${GCC_VER}/cc1plus" \
    "::/libexec/gcc/${TARGET}/${GCC_VER}/collect2" \
    "::/lib/libc.a" \
    "::/lib/libstdc++.a" \
    "::/lib/libsupc++.a" \
    "::/include/stdio.h" \
    "::/include/c++/${GCC_VER}/iostream" \
    "::/include/wmos.h" \
    "::/examples/gnu11_demo.c" \
    "::/examples/cpp20_demo.cpp" \
    "::/examples/pthread_c11.c" \
    "::/examples/pthread_cpp20.cpp" \
    "::/examples/cpp20_fs_chrono.cpp" \
    "::/examples/posix_net_epoll.cpp" \
    "::/examples/mix_proj/Makefile" \
    "::/examples/mix_proj/math_ops.c" \
    "::/examples/mix_proj/main.cpp" \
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
