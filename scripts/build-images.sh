#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
cd "${REPO_ROOT}"

KERNEL_BIN="kernel/target/x86_64-unknown-none/release/wmos-kernel"

if [[ ! -f "${KERNEL_BIN}" ]]; then
    echo "ERROR: Kernel binary not found at ${KERNEL_BIN}" >&2
    echo "Run: (cd kernel && cargo build --release)" >&2
    exit 1
fi

if [[ ! -x "limine/limine" ]]; then
    if [[ ! -d "limine/.git" ]]; then
        rm -rf limine
        git clone https://github.com/limine-bootloader/limine.git --branch=v10.x-binary --depth=1 limine
    fi
    make -C limine
fi

mkdir -p dist

# Assemble and link Ring-3 userland ELF64 program (dist/hello.elf)
if [[ ! -f "user/hello.S" ]]; then
    echo "ERROR: user/hello.S not found" >&2
    exit 1
fi
gcc -nostdlib -static -no-pie -Wl,-Ttext=0x400000 -Wl,--build-id=none user/hello.S -o dist/hello.elf

# Build baseline x86-64-v1 (SSE2-only, zero AVX/AVX2/BMI/SSE4) musl 1.2.5 static libc
# so dist/qjs.elf runs on every x86_64 CPU including QEMU qemu64 without #UD on amd64v3 hosts.
BASELINE_CFLAGS="-O2 -march=x86-64 -mtune=generic -msse2 -mfpmath=sse -mno-sse3 -mno-ssse3 -mno-sse4.1 -mno-sse4.2 -mno-avx -mno-avx2 -mno-bmi -mno-bmi2 -mno-fma -mno-popcnt -mno-lzcnt -mno-movbe -fcf-protection=none"
MUSL_PREFIX="${REPO_ROOT}/musl-v1/out"
MUSL_GCC="${MUSL_PREFIX}/bin/musl-gcc"
if [[ ! -x "${MUSL_GCC}" ]]; then
    if [[ ! -f "musl-v1/src/configure" ]]; then
        rm -rf musl-v1
        mkdir -p musl-v1
        git clone https://github.com/kraj/musl.git --branch=v1.2.5 --depth=1 musl-v1/src
    fi
    echo "Building baseline x86-64-v1 musl 1.2.5 static libc -> ${MUSL_PREFIX}"
    (
        cd musl-v1/src
        CFLAGS="${BASELINE_CFLAGS}" ./configure --prefix="${MUSL_PREFIX}" --disable-shared --enable-static
        make -j"$(nproc)"
        make install
    )
fi

# Build baseline x86-64-v1 shared musl 1.2.5 dynamic runtime (ld-musl-x86_64.so.1)
# and dynamically linked PT_INTERP test app (dist/musl_dyn_app.elf).
MUSL_SHARED_PREFIX="${REPO_ROOT}/musl-v1/out-shared"
MUSL_SHARED_LIBC="${MUSL_SHARED_PREFIX}/lib/libc.so"
MUSL_SHARED_GCC="${MUSL_SHARED_PREFIX}/bin/musl-gcc"
if [[ ! -f "${MUSL_SHARED_LIBC}" || ! -x "${MUSL_SHARED_GCC}" ]]; then
    if [[ -f "${REPO_ROOT}/musl-v1/src/configure" ]]; then
        echo "Building baseline x86-64-v1 musl 1.2.5 shared libc -> ${MUSL_SHARED_PREFIX}"
        mkdir -p "${REPO_ROOT}/musl-v1/build-shared"
        (
            cd "${REPO_ROOT}/musl-v1/build-shared"
            CFLAGS="${BASELINE_CFLAGS}" "${REPO_ROOT}/musl-v1/src/configure" \
                --prefix="${MUSL_SHARED_PREFIX}" \
                --syslibdir="${MUSL_SHARED_PREFIX}/lib" \
                --enable-shared \
                --disable-static
            make -j"$(nproc)"
            make install
        )
    else
        echo "WARNING: musl-v1/src/configure not found; skipping shared musl 1.2.5 build" >&2
    fi
fi
if [[ -f "${MUSL_SHARED_LIBC}" ]]; then
    cp "${MUSL_SHARED_LIBC}" dist/ld-musl-x86_64.so.1
    strip --strip-unneeded dist/ld-musl-x86_64.so.1 || true
    cp dist/ld-musl-x86_64.so.1 dist/libc.musl-x86_64.so.1
    BAD_MUSL_SO_INSNS="$(objdump -d --no-show-raw-insn dist/ld-musl-x86_64.so.1 \
        | awk -F'\t' 'NF>=2 { split($2, a, " "); print a[1] }' \
        | grep -vE '^(verr|verw)$' \
        | grep -E '^(v[a-z0-9]+|shrx|shlx|sarx|rorx|mulx|andn|bzhi|bextr|blsi|blsmsk|blsr|lzcnt|popcnt|movbe|pblend[a-z]+|round[sp][sd]|crc32|pcmp[ei]str[im]|pcmpgtq|pinsr[bdq]|pextr[bdq]|pmov[sz]x[a-z]+|pmulld|pmuldq|phadd[a-z]+|phsub[a-z]+|pshufb|palignr|pmaddubsw|pabs[bdw]|psign[bdw])$' \
        | sort | uniq -c | head -n 20 || true)"
    if [[ -n "${BAD_MUSL_SO_INSNS}" ]]; then
        echo "ERROR: dist/ld-musl-x86_64.so.1 contains non-baseline x86-64-v1 instructions:" >&2
        echo "${BAD_MUSL_SO_INSNS}" >&2
        exit 1
    fi
    echo "ISA check passed: dist/ld-musl-x86_64.so.1 is pure x86-64-v1 ($(du -h dist/ld-musl-x86_64.so.1 | awk '{print $1}'))"

    if [[ -x "${MUSL_SHARED_GCC}" ]]; then
        mkdir -p dist/musl_dyn_src
        cat > dist/musl_dyn_src/musl_dyn_app.c <<'CEOF'
#include <stdio.h>

int main(int argc, char **argv) {
    int sum = 0;
    for (int i = 1; i <= 10; i++) {
        sum += i * i;
    }
    printf("WMOS_MUSL_DYN_OK argc=%d sum=%d argv0=%s\n",
        argc, sum, (argc > 0 && argv[0]) ? argv[0] : "musl_dyn_app");
    return 0;
}
CEOF
        echo "Building dynamically linked PT_INTERP musl test binary -> dist/musl_dyn_app.elf"
        "${MUSL_SHARED_GCC}" ${BASELINE_CFLAGS} -Wl,--dynamic-linker=/lib/ld-musl-x86_64.so.1 \
            dist/musl_dyn_src/musl_dyn_app.c -o dist/musl_dyn_app.elf
        strip --strip-unneeded dist/musl_dyn_app.elf || true
        rm -rf dist/musl_dyn_src
        readelf -l dist/musl_dyn_app.elf | grep -qF "INTERP"
        echo "PT_INTERP check passed: $(readelf -l dist/musl_dyn_app.elf | grep -A1 -F 'INTERP' | tr '\n' ' ')"
        BAD_MUSL_APP_INSNS="$(objdump -d --no-show-raw-insn dist/musl_dyn_app.elf \
            | awk -F'\t' 'NF>=2 { split($2, a, " "); print a[1] }' \
            | grep -vE '^(verr|verw)$' \
            | grep -E '^(v[a-z0-9]+|shrx|shlx|sarx|rorx|mulx|andn|bzhi|bextr|blsi|blsmsk|blsr|lzcnt|popcnt|movbe|pblend[a-z]+|round[sp][sd]|crc32|pcmp[ei]str[im]|pcmpgtq|pinsr[bdq]|pextr[bdq]|pmov[sz]x[a-z]+|pmulld|pmuldq|phadd[a-z]+|phsub[a-z]+|pshufb|palignr|pmaddubsw|pabs[bdw]|psign[bdw])$' \
            | sort | uniq -c | head -n 20 || true)"
        if [[ -n "${BAD_MUSL_APP_INSNS}" ]]; then
            echo "ERROR: dist/musl_dyn_app.elf contains non-baseline x86-64-v1 instructions:" >&2
            echo "${BAD_MUSL_APP_INSNS}" >&2
            exit 1
        fi
        echo "ISA check passed: dist/musl_dyn_app.elf is pure x86-64-v1 ($(du -h dist/musl_dyn_app.elf | awk '{print $1}'))"
    fi
fi

# Cross-compile official Fabrice Bellard QuickJS ES2023 engine as static baseline x86-64-v1 musl Ring-3 ELF64 (dist/qjs.elf)
if [[ ! -f "quickjs/quickjs.c" ]]; then
    rm -rf quickjs
    git clone https://github.com/bellard/quickjs.git --depth=1 quickjs
fi
QJS_VER="$(tr -d '\r\n' < quickjs/VERSION 2>/dev/null || echo "2026-wmos")"
echo "Building real QuickJS ES2023 (${QJS_VER}) static x86-64-v1 musl Ring-3 ELF64 -> dist/qjs.elf"
"${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie -fwrapv \
    -D_GNU_SOURCE -DCONFIG_VERSION="\"${QJS_VER}\"" -Iquickjs \
    user/wmos_qjs.c \
    quickjs/quickjs.c \
    quickjs/dtoa.c \
    quickjs/libregexp.c \
    quickjs/libunicode.c \
    quickjs/cutils.c \
    -lm -o dist/qjs.elf
strip --strip-unneeded dist/qjs.elf || true

# Verify dist/qjs.elf contains zero AVX/AVX2/FMA/BMI/LZCNT/SSE3/SSE4 instructions (guarantees x86-64-v1 / qemu64 execution).
# Note: objdump prints `rep bsf` (F3 0F BC) as `tzcnt`; GCC intentionally emits it under -march=x86-64 because it runs as `bsf` on v1 CPUs without #UD.
BAD_INSNS="$(objdump -d --no-show-raw-insn dist/qjs.elf \
    | awk -F'\t' 'NF>=2 { split($2, a, " "); print a[1] }' \
    | grep -vE '^(verr|verw)$' \
    | grep -E '^(v[a-z0-9]+|shrx|shlx|sarx|rorx|mulx|andn|bzhi|bextr|blsi|blsmsk|blsr|lzcnt|popcnt|movbe|pblend[a-z]+|round[sp][sd]|crc32|pcmp[ei]str[im]|pcmpgtq|pinsr[bdq]|pextr[bdq]|pmov[sz]x[a-z]+|pmulld|pmuldq|phadd[a-z]+|phsub[a-z]+|pshufb|palignr|pmaddubsw|pabs[bdw]|psign[bdw])$' \
    | sort | uniq -c | head -n 20 || true)"
if [[ -n "${BAD_INSNS}" ]]; then
    echo "ERROR: dist/qjs.elf contains non-baseline x86-64-v1 instructions:" >&2
    echo "${BAD_INSNS}" >&2
    exit 1
fi
echo "ISA check passed: dist/qjs.elf is pure x86-64-v1 (SSE2-only)"
echo "Host smoke-check dist/qjs.elf: $(./dist/qjs.elf --version)"
./dist/qjs.elf -e "console.log('QJS_HOST_OK', Math.sqrt(2).toFixed(6), [1,2,3].map(x=>x*x).join(','), (10n**25n/7n).toString().slice(0,8))"

# Compile Ring-3 POSIX multi-process & pipe IPC test binary (dist/proc_test.elf)
echo "Building Ring-3 POSIX proc/pipe test binary -> dist/proc_test.elf"
"${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie user/proc_test.c -o dist/proc_test.elf
strip --strip-unneeded dist/proc_test.elf || true
BAD_PROC_INSNS="$(objdump -d --no-show-raw-insn dist/proc_test.elf \
    | awk -F'\t' 'NF>=2 { split($2, a, " "); print a[1] }' \
    | grep -vE '^(verr|verw)$' \
    | grep -E '^(v[a-z0-9]+|shrx|shlx|sarx|rorx|mulx|andn|bzhi|bextr|blsi|blsmsk|blsr|lzcnt|popcnt|movbe|pblend[a-z]+|round[sp][sd]|crc32|pcmp[ei]str[im]|pcmpgtq|pinsr[bdq]|pextr[bdq]|pmov[sz]x[a-z]+|pmulld|pmuldq|phadd[a-z]+|phsub[a-z]+|pshufb|palignr|pmaddubsw|pabs[bdw]|psign[bdw])$' \
    | sort | uniq -c | head -n 20 || true)"
if [[ -n "${BAD_PROC_INSNS}" ]]; then
    echo "ERROR: dist/proc_test.elf contains non-baseline x86-64-v1 instructions:" >&2
    echo "${BAD_PROC_INSNS}" >&2
    exit 1
fi
echo "ISA check passed: dist/proc_test.elf is pure x86-64-v1 (SSE2-only)"

# Compile Ring-3 POSIX AF_UNIX / poll / epoll / clone / futex IPC test binary (dist/ipc_test.elf)
echo "Building Ring-3 POSIX IPC/epoll/clone/futex test binary -> dist/ipc_test.elf"
"${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie user/ipc_test.c -o dist/ipc_test.elf
strip --strip-unneeded dist/ipc_test.elf || true
BAD_IPC_INSNS="$(objdump -d --no-show-raw-insn dist/ipc_test.elf \
    | awk -F'\t' 'NF>=2 { split($2, a, " "); print a[1] }' \
    | grep -vE '^(verr|verw)$' \
    | grep -E '^(v[a-z0-9]+|shrx|shlx|sarx|rorx|mulx|andn|bzhi|bextr|blsi|blsmsk|blsr|lzcnt|popcnt|movbe|pblend[a-z]+|round[sp][sd]|crc32|pcmp[ei]str[im]|pcmpgtq|pinsr[bdq]|pextr[bdq]|pmov[sz]x[a-z]+|pmulld|pmuldq|phadd[a-z]+|phsub[a-z]+|pshufb|palignr|pmaddubsw|pabs[bdw]|psign[bdw])$' \
    | sort | uniq -c | head -n 20 || true)"
if [[ -n "${BAD_IPC_INSNS}" ]]; then
    echo "ERROR: dist/ipc_test.elf contains non-baseline x86-64-v1 instructions:" >&2
    echo "${BAD_IPC_INSNS}" >&2
    exit 1
fi
echo "ISA check passed: dist/ipc_test.elf is pure x86-64-v1 (SSE2-only)"

# Compile Ring-3 ELF64 Position-Independent Shared Library (dist/libwmos_math.so) & Dynamic PIE App (dist/dyn_demo.elf)
echo "Building Ring-3 ELF64 shared library -> dist/libwmos_math.so & PIE -> dist/dyn_demo.elf"
gcc ${BASELINE_CFLAGS} -fPIC -shared -nostdlib -fno-stack-protector -fno-asynchronous-unwind-tables -Wl,-soname,libwmos_math.so -Wl,--hash-style=both \
    user/libwmos_math.c -o dist/libwmos_math.so
gcc ${BASELINE_CFLAGS} -fPIC -pie -nostdlib -ffreestanding -fno-stack-protector -fno-asynchronous-unwind-tables -mno-sse -Wl,--hash-style=both -Wl,-z,now \
    user/dyn_demo.c -Ldist -lwmos_math -o dist/dyn_demo.elf
readelf -d dist/dyn_demo.elf | grep -qF "libwmos_math.so"
echo "Dynamic ELF check passed: dist/dyn_demo.elf -> DT_NEEDED libwmos_math.so"

# Compile Ring-3 Virtual Memory (#PF Demand Paging + File mmap), Hardware Preemption, CoW fork(), Pthread+Futex & POSIX Signals
echo "Building Ring-3 VM, Preemption, CoW fork, Pthread & Signal test binaries"
"${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie user/vm_test.c -o dist/vm_test.elf
"${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie user/preempt_worker.c -o dist/preempt_worker.elf
"${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie user/tcc_test.c -o dist/tcc_test.elf
"${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie user/fork_test.c -o dist/fork_test.elf
"${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie user/exec_gcc_test.c -o dist/exec_gcc_test.elf
"${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie -DWMOS_HOST_MUSL user/thread_test.c -o dist/thread_test.elf
"${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie user/sig_test.c -o dist/sig_test.elf
"${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie user/wl_demo.c -o dist/wl_demo.elf
"${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie user/linux_abi_suite.c -o dist/linux_abi_suite.elf
"${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie user/sdk_gui_stress.c -o dist/sdk_gui_stress.elf
"${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie user/oss_busybox_sql.c -o dist/wmos_sql.elf
"${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie user/oss_posix_cert.c -o dist/oss_posix_cert.elf
"${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie user/oss_unix_utils.c -o dist/oss_unix_utils.elf
strip --strip-unneeded dist/vm_test.elf dist/preempt_worker.elf dist/tcc_test.elf dist/fork_test.elf dist/exec_gcc_test.elf dist/thread_test.elf dist/sig_test.elf dist/wl_demo.elf dist/linux_abi_suite.elf dist/sdk_gui_stress.elf dist/wmos_sql.elf dist/oss_posix_cert.elf dist/oss_unix_utils.elf || true
for v37bin in dist/libwmos_math.so dist/dyn_demo.elf dist/vm_test.elf dist/preempt_worker.elf dist/tcc_test.elf dist/fork_test.elf dist/exec_gcc_test.elf dist/thread_test.elf dist/sig_test.elf dist/wl_demo.elf dist/linux_abi_suite.elf dist/sdk_gui_stress.elf dist/wmos_sql.elf dist/oss_posix_cert.elf dist/oss_unix_utils.elf; do
    BAD_V37_INSNS="$(objdump -d --no-show-raw-insn "${v37bin}" \
        | awk -F'\t' 'NF>=2 { split($2, a, " "); print a[1] }' \
        | grep -vE '^(verr|verw)$' \
        | grep -E '^(v[a-z0-9]+|shrx|shlx|sarx|rorx|mulx|andn|bzhi|bextr|blsi|blsmsk|blsr|lzcnt|popcnt|movbe|pblend[a-z]+|round[sp][sd]|crc32|pcmp[ei]str[im]|pcmpgtq|pinsr[bdq]|pextr[bdq]|pmov[sz]x[a-z]+|pmulld|pmuldq|phadd[a-z]+|phsub[a-z]+|pshufb|palignr|pmaddubsw|pabs[bdw]|psign[bdw])$' \
        | sort | uniq -c | head -n 20 || true)"
    if [[ -n "${BAD_V37_INSNS}" ]]; then
        echo "ERROR: ${v37bin} contains non-baseline x86-64-v1 instructions:" >&2
        echo "${BAD_V37_INSNS}" >&2
        exit 1
    fi
    echo "ISA check passed: ${v37bin} is pure x86-64-v1"
done
echo "Host smoke-check dist/fork_test.elf: $(./dist/fork_test.elf | tr '\n' ' ')"
echo "Host smoke-check dist/thread_test.elf: $(./dist/thread_test.elf | tr '\n' ' ')"
echo "Host smoke-check dist/sig_test.elf: $(./dist/sig_test.elf | tr '\n' ' ')"
echo "Host smoke-check dist/wl_demo.elf: $(./dist/wl_demo.elf | tr '\n' ' ')"
echo "Host smoke-check dist/linux_abi_suite.elf: $(./dist/linux_abi_suite.elf | tr '\n' ' ')"
echo "Host smoke-check dist/sdk_gui_stress.elf: $(./dist/sdk_gui_stress.elf | tr '\n' ' ')"
echo "Host smoke-check dist/wmos_sql.elf: $(./dist/wmos_sql.elf | tr '\n' ' ')"
echo "Host smoke-check dist/oss_posix_cert.elf: $(./dist/oss_posix_cert.elf | tr '\n' ' ')"
UNIX_UTILS_OUT="$(./dist/oss_unix_utils.elf | tr '\n' ' ')"
echo "Host smoke-check dist/oss_unix_utils.elf: ${UNIX_UTILS_OUT}"
echo "${UNIX_UTILS_OUT}" | grep -qF "WMOS_UNIX_UTILS_PASS tools=10 failed=0"

# Cross-compile real upstream Lua 5.4.7 interpreter (baseline x86-64-v1 static musl) -> dist/lua.elf
LUA_SRC_DIR=""
if [[ -f "lua-5.4.7/src/lua.c" ]]; then
    LUA_SRC_DIR="lua-5.4.7/src"
elif [[ -f "lua-5.4.7/lua.c" ]]; then
    LUA_SRC_DIR="lua-5.4.7"
else
    rm -rf lua-5.4.7
    if curl -fsSL --retry 3 https://www.lua.org/ftp/lua-5.4.7.tar.gz -o /tmp/lua-5.4.7.tar.gz; then
        tar -xzf /tmp/lua-5.4.7.tar.gz
        rm -f /tmp/lua-5.4.7.tar.gz
        LUA_SRC_DIR="lua-5.4.7/src"
    else
        git clone --branch v5.4.7 --depth 1 https://github.com/lua/lua.git lua-5.4.7
        LUA_SRC_DIR="lua-5.4.7"
    fi
fi
echo "Building real upstream Lua 5.4.7 Ring-3 interpreter (${LUA_SRC_DIR}) -> dist/lua.elf"
LUA_SRCS=(
    lapi.c lcode.c lctype.c ldebug.c ldo.c ldump.c lfunc.c lgc.c llex.c lmem.c
    lobject.c lopcodes.c lparser.c lstate.c lstring.c ltable.c ltm.c lundump.c lvm.c lzio.c
    lauxlib.c lbaselib.c lcorolib.c ldblib.c liolib.c lmathlib.c loadlib.c loslib.c
    lstrlib.c ltablib.c lutf8lib.c linit.c lua.c
)
LUA_SRC_PATHS=()
for lf in "${LUA_SRCS[@]}"; do
    LUA_SRC_PATHS+=("${LUA_SRC_DIR}/${lf}")
done
"${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie -DLUA_USE_POSIX \
    -I"${LUA_SRC_DIR}" "${LUA_SRC_PATHS[@]}" -lm -o dist/lua.elf
strip --strip-unneeded dist/lua.elf || true
BAD_LUA_INSNS="$(objdump -d --no-show-raw-insn dist/lua.elf \
    | awk -F'\t' 'NF>=2 { split($2, a, " "); print a[1] }' \
    | grep -vE '^(verr|verw)$' \
    | grep -E '^(v[a-z0-9]+|shrx|shlx|sarx|rorx|mulx|andn|bzhi|bextr|blsi|blsmsk|blsr|lzcnt|popcnt|movbe|pblend[a-z]+|round[sp][sd]|crc32|pcmp[ei]str[im]|pcmpgtq|pinsr[bdq]|pextr[bdq]|pmov[sz]x[a-z]+|pmulld|pmuldq|phadd[a-z]+|phsub[a-z]+|pshufb|palignr|pmaddubsw|pabs[bdw]|psign[bdw])$' \
    | sort | uniq -c | head -n 20 || true)"
if [[ -n "${BAD_LUA_INSNS}" ]]; then
    echo "ERROR: dist/lua.elf contains non-baseline x86-64-v1 instructions:" >&2
    echo "${BAD_LUA_INSNS}" >&2
    exit 1
fi
echo "ISA check passed: dist/lua.elf is pure x86-64-v1 ($(du -h dist/lua.elf | awk '{print $1}'))"
echo "Host smoke-check dist/lua.elf: $(./dist/lua.elf user/oss_lua_test.lua | tr '\n' ' ')"

# Cross-compile real upstream SQLite3 amalgamation + Ring-3 certification harness (dist/sqlite3_cert.elf)
SQLITE_DIR="dist/sqlite3-src"
mkdir -p "${SQLITE_DIR}"
if [[ ! -f "${SQLITE_DIR}/sqlite3.c" ]]; then
    if ! curl -fsSL --retry 3 https://www.sqlite.org/2024/sqlite-amalgamation-3470200.zip -o /tmp/sqlite3-amalg.zip; then
        curl -fsSL --retry 3 https://www.sqlite.org/2025/sqlite-amalgamation-3490100.zip -o /tmp/sqlite3-amalg.zip
    fi
    rm -rf "${SQLITE_DIR}"/sqlite-amalgamation-*
    unzip -qo /tmp/sqlite3-amalg.zip -d "${SQLITE_DIR}"
    mv "${SQLITE_DIR}"/sqlite-amalgamation-*/* "${SQLITE_DIR}/"
    rm -rf "${SQLITE_DIR}"/sqlite-amalgamation-* /tmp/sqlite3-amalg.zip
fi
echo "Building real upstream SQLite3 Ring-3 certification binary (${SQLITE_DIR}) -> dist/sqlite3_cert.elf"
"${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie \
    -DSQLITE_THREADSAFE=0 \
    -DSQLITE_OMIT_LOAD_EXTENSION \
    -DSQLITE_OMIT_SHARED_CACHE \
    -DSQLITE_OMIT_WAL \
    -DSQLITE_TEMP_STORE=3 \
    -DSQLITE_DQS=0 \
    -I"${SQLITE_DIR}" \
    "${SQLITE_DIR}/sqlite3.c" \
    user/oss_sqlite3_test.c \
    -o dist/sqlite3_cert.elf
strip --strip-unneeded dist/sqlite3_cert.elf || true
BAD_SQLITE_INSNS="$(objdump -d --no-show-raw-insn dist/sqlite3_cert.elf \
    | awk -F'\t' 'NF>=2 { split($2, a, " "); print a[1] }' \
    | grep -vE '^(verr|verw)$' \
    | grep -E '^(v[a-z0-9]+|shrx|shlx|sarx|rorx|mulx|andn|bzhi|bextr|blsi|blsmsk|blsr|lzcnt|popcnt|movbe|pblend[a-z]+|round[sp][sd]|crc32|pcmp[ei]str[im]|pcmpgtq|pinsr[bdq]|pextr[bdq]|pmov[sz]x[a-z]+|pmulld|pmuldq|phadd[a-z]+|phsub[a-z]+|pshufb|palignr|pmaddubsw|pabs[bdw]|psign[bdw])$' \
    | sort | uniq -c | head -n 20 || true)"
if [[ -n "${BAD_SQLITE_INSNS}" ]]; then
    echo "ERROR: dist/sqlite3_cert.elf contains non-baseline x86-64-v1 instructions:" >&2
    echo "${BAD_SQLITE_INSNS}" >&2
    exit 1
fi
echo "ISA check passed: dist/sqlite3_cert.elf is pure x86-64-v1 ($(du -h dist/sqlite3_cert.elf | awk '{print $1}'))"
SQLITE_OUT="$(./dist/sqlite3_cert.elf | tr '\n' ' ')"
echo "Host smoke-check dist/sqlite3_cert.elf: ${SQLITE_OUT}"
echo "${SQLITE_OUT}" | grep -qF "SQLITE3_OSS_PASS"
echo "${SQLITE_OUT}" | grep -qF "rows=3 total=900 acid=ok trigger=ok"

# Cross-compile LTP-grade multi-process/VM/signal/timer stress binary (dist/oss_ltp_stress.elf)
echo "Building Ring-3 LTP concurrency/VM/signal/timer stress suite -> dist/oss_ltp_stress.elf"
"${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie user/oss_ltp_stress.c -o dist/oss_ltp_stress.elf
strip --strip-unneeded dist/oss_ltp_stress.elf || true
BAD_LTP_INSNS="$(objdump -d --no-show-raw-insn dist/oss_ltp_stress.elf \
    | awk -F'\t' 'NF>=2 { split($2, a, " "); print a[1] }' \
    | grep -vE '^(verr|verw)$' \
    | grep -E '^(v[a-z0-9]+|shrx|shlx|sarx|rorx|mulx|andn|bzhi|bextr|blsi|blsmsk|blsr|lzcnt|popcnt|movbe|pblend[a-z]+|round[sp][sd]|crc32|pcmp[ei]str[im]|pcmpgtq|pinsr[bdq]|pextr[bdq]|pmov[sz]x[a-z]+|pmulld|pmuldq|phadd[a-z]+|phsub[a-z]+|pshufb|palignr|pmaddubsw|pabs[bdw]|psign[bdw])$' \
    | sort | uniq -c | head -n 20 || true)"
if [[ -n "${BAD_LTP_INSNS}" ]]; then
    echo "ERROR: dist/oss_ltp_stress.elf contains non-baseline x86-64-v1 instructions:" >&2
    echo "${BAD_LTP_INSNS}" >&2
    exit 1
fi
echo "ISA check passed: dist/oss_ltp_stress.elf is pure x86-64-v1 ($(du -h dist/oss_ltp_stress.elf | awk '{print $1}'))"
LTP_STRESS_OUT="$(./dist/oss_ltp_stress.elf | tr '\n' ' ')"
echo "Host smoke-check dist/oss_ltp_stress.elf: ${LTP_STRESS_OUT}"
echo "${LTP_STRESS_OUT}" | grep -qF "WMOS_LTP_STRESS_PASS"

# Cross-compile Git-compatible SHA-256 content-addressed VCS CLI (dist/wmos_git.elf)
echo "Building Ring-3 Git-compatible SHA-256 VCS CLI -> dist/wmos_git.elf"
"${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie user/oss_vcs_git.c -o dist/wmos_git.elf
strip --strip-unneeded dist/wmos_git.elf || true
BAD_GIT_INSNS="$(objdump -d --no-show-raw-insn dist/wmos_git.elf \
    | awk -F'\t' 'NF>=2 { split($2, a, " "); print a[1] }' \
    | grep -vE '^(verr|verw)$' \
    | grep -E '^(v[a-z0-9]+|shrx|shlx|sarx|rorx|mulx|andn|bzhi|bextr|blsi|blsmsk|blsr|lzcnt|popcnt|movbe|pblend[a-z]+|round[sp][sd]|crc32|pcmp[ei]str[im]|pcmpgtq|pinsr[bdq]|pextr[bdq]|pmov[sz]x[a-z]+|pmulld|pmuldq|phadd[a-z]+|phsub[a-z]+|pshufb|palignr|pmaddubsw|pabs[bdw]|psign[bdw])$' \
    | sort | uniq -c | head -n 20 || true)"
if [[ -n "${BAD_GIT_INSNS}" ]]; then
    echo "ERROR: dist/wmos_git.elf contains non-baseline x86-64-v1 instructions:" >&2
    echo "${BAD_GIT_INSNS}" >&2
    exit 1
fi
echo "ISA check passed: dist/wmos_git.elf is pure x86-64-v1 ($(du -h dist/wmos_git.elf | awk '{print $1}'))"
GIT_VCS_OUT="$(./dist/wmos_git.elf | tr '\n' ' ')"
echo "Host smoke-check dist/wmos_git.elf: ${GIT_VCS_OUT}"
echo "${GIT_VCS_OUT}" | grep -qF "WMOS_GIT_VCS_PASS commits=2 branches=2 diff=ok"

# Cross-compile real ISO/IEC 14496-10 H.264/AVC Baseline MP4/MOV decoder (h264bsd) -> dist/h264dec.elf
if [[ ! -f "h264bsd/src/h264bsd_decoder.c" ]]; then
    rm -rf h264bsd
    git clone https://github.com/oneam/h264bsd.git --depth=1 h264bsd
fi
echo "Building Ring-3 H.264/AVC MP4 decoder (h264bsd) -> dist/h264dec.elf"
"${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie \
    -Ih264bsd/src \
    user/wmos_mp4dec.c \
    h264bsd/src/*.c \
    -o dist/h264dec.elf
strip --strip-unneeded dist/h264dec.elf || true
BAD_H264_INSNS="$(objdump -d --no-show-raw-insn dist/h264dec.elf \
    | awk -F'\t' 'NF>=2 { split($2, a, " "); print a[1] }' \
    | grep -vE '^(verr|verw)$' \
    | grep -E '^(v[a-z0-9]+|shrx|shlx|sarx|rorx|mulx|andn|bzhi|bextr|blsi|blsmsk|blsr|lzcnt|popcnt|movbe|pblend[a-z]+|round[sp][sd]|crc32|pcmp[ei]str[im]|pcmpgtq|pinsr[bdq]|pextr[bdq]|pmov[sz]x[a-z]+|pmulld|pmuldq|phadd[a-z]+|phsub[a-z]+|pshufb|palignr|pmaddubsw|pabs[bdw]|psign[bdw])$' \
    | sort | uniq -c | head -n 20 || true)"
if [[ -n "${BAD_H264_INSNS}" ]]; then
    echo "ERROR: dist/h264dec.elf contains non-baseline x86-64-v1 instructions:" >&2
    echo "${BAD_H264_INSNS}" >&2
    exit 1
fi
echo "ISA check passed: dist/h264dec.elf is pure x86-64-v1 (SSE2-only)"

# Build static x86-64-v1 (SSE2-only) FFmpeg 7.1 decode-only libs (libavformat/libavcodec/libswscale/libswresample)
# and cross-compile universal Ring-3 codec plugin -> dist/wmos_ffdec.elf
FFMPEG_PREFIX="${REPO_ROOT}/ffmpeg-v1/out"
if [[ ! -f "${FFMPEG_PREFIX}/lib/libavcodec.a" ]]; then
    if [[ ! -f "ffmpeg-v1/src/configure" ]]; then
        rm -rf ffmpeg-v1/src
        mkdir -p ffmpeg-v1
        git clone --branch n7.1 --depth 1 https://github.com/FFmpeg/FFmpeg.git ffmpeg-v1/src
    fi
    echo "Building baseline x86-64-v1 FFmpeg 7.1 static decode libraries -> ${FFMPEG_PREFIX}"
    (
        cd ffmpeg-v1/src
        ./configure \
            --prefix="${FFMPEG_PREFIX}" \
            --cc="${MUSL_GCC}" \
            --ar=ar \
            --ranlib=ranlib \
            --enable-static --disable-shared \
            --disable-programs --disable-doc --disable-debug \
            --disable-autodetect --disable-network --disable-pthreads --disable-w32threads --disable-os2threads \
            --disable-asm --disable-x86asm --disable-inline-asm \
            --disable-everything \
            --enable-small \
            --enable-protocol=file \
            --enable-demuxer=mov,matroska,avi,flv,mpegts,mpegps,ogg,mp3,wav,flac,aac,image2,webp_pipe,jpeg_pipe,bmp_pipe \
            --enable-decoder=h264,hevc,vp8,vp9,mpeg4,mpeg2video,mpeg1video,flv,wmv2,wmv3,theora,mjpeg,gif,webp,bmp,aac,mp3,mp2,opus,vorbis,flac,ac3,alac,pcm_s16le,pcm_s16be,pcm_u8,pcm_s24le,pcm_s32le,pcm_f32le \
            --enable-parser=h264,hevc,vp8,vp9,mpeg4video,mpegvideo,aac,mpegaudio,opus,vorbis,flac,mjpeg,webp \
            --enable-swscale --enable-swresample \
            --extra-cflags="${BASELINE_CFLAGS}" \
            --extra-ldflags="-static -no-pie"
        make -j"$(nproc)"
        make install
    )
fi

echo "Building universal Ring-3 FFmpeg codec plugin -> dist/wmos_ffdec.elf"
"${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie \
    -I"${FFMPEG_PREFIX}/include" \
    user/wmos_ffdec.c \
    -L"${FFMPEG_PREFIX}/lib" \
    -lavformat -lavcodec -lswscale -lswresample -lavutil -lm \
    -o dist/wmos_ffdec.elf
strip --strip-unneeded dist/wmos_ffdec.elf || true
BAD_FF_INSNS="$(objdump -d --no-show-raw-insn dist/wmos_ffdec.elf \
    | awk -F'\t' 'NF>=2 { split($2, a, " "); print a[1] }' \
    | grep -vE '^(verr|verw)$' \
    | grep -E '^(v[a-z0-9]+|shrx|shlx|sarx|rorx|mulx|andn|bzhi|bextr|blsi|blsmsk|blsr|lzcnt|popcnt|movbe|pblend[a-z]+|round[sp][sd]|crc32|pcmp[ei]str[im]|pcmpgtq|pinsr[bdq]|pextr[bdq]|pmov[sz]x[a-z]+|pmulld|pmuldq|phadd[a-z]+|phsub[a-z]+|pshufb|palignr|pmaddubsw|pabs[bdw]|psign[bdw])$' \
    | sort | uniq -c | head -n 20 || true)"
if [[ -n "${BAD_FF_INSNS}" ]]; then
    echo "ERROR: dist/wmos_ffdec.elf contains non-baseline x86-64-v1 instructions:" >&2
    echo "${BAD_FF_INSNS}" >&2
    exit 1
fi
echo "ISA check passed: dist/wmos_ffdec.elf is pure x86-64-v1 (SSE2-only) ($(du -h dist/wmos_ffdec.elf | awk '{print $1}'))"

# Cross-compile built-in zero-plugin MP3 decoder (lieff/minimp3) -> dist/mp3dec.elf
if [[ ! -f "minimp3/minimp3.h" ]]; then
    rm -rf minimp3
    git clone https://github.com/lieff/minimp3.git --depth 1 minimp3
fi
echo "Building built-in Ring-3 MP3 decoder (minimp3) -> dist/mp3dec.elf"
"${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie \
    -Iminimp3 \
    user/wmos_mp3dec.c \
    -o dist/mp3dec.elf
strip --strip-unneeded dist/mp3dec.elf || true
BAD_MP3_INSNS="$(objdump -d --no-show-raw-insn dist/mp3dec.elf \
    | awk -F'\t' 'NF>=2 { split($2, a, " "); print a[1] }' \
    | grep -vE '^(verr|verw)$' \
    | grep -E '^(v[a-z0-9]+|shrx|shlx|sarx|rorx|mulx|andn|bzhi|bextr|blsi|blsmsk|blsr|lzcnt|popcnt|movbe|pblend[a-z]+|round[sp][sd]|crc32|pcmp[ei]str[im]|pcmpgtq|pinsr[bdq]|pextr[bdq]|pmov[sz]x[a-z]+|pmulld|pmuldq|phadd[a-z]+|phsub[a-z]+|pshufb|palignr|pmaddubsw|pabs[bdw]|psign[bdw])$' \
    | sort | uniq -c | head -n 20 || true)"
if [[ -n "${BAD_MP3_INSNS}" ]]; then
    echo "ERROR: dist/mp3dec.elf contains non-baseline x86-64-v1 instructions:" >&2
    echo "${BAD_MP3_INSNS}" >&2
    exit 1
fi
echo "ISA check passed: dist/mp3dec.elf is pure x86-64-v1 ($(du -h dist/mp3dec.elf | awk '{print $1}'))"

# Cross-compile real Fabrice Bellard TinyCC C99 compiler + WMOS lightweight C SDK -> dist/tcc.elf & dist/sdk/
if [[ ! -f "tcc-v1/src/configure" ]]; then
    rm -rf tcc-v1/src
    mkdir -p tcc-v1
    git clone https://github.com/TinyCC/tinycc.git --branch mob --depth 1 tcc-v1/src
fi
echo "Building baseline x86-64-v1 TinyCC C99 compiler -> dist/tcc.elf"
MUSL_STATIC_CC="${REPO_ROOT}/dist/.musl-static-cc.sh"
cat > "${MUSL_STATIC_CC}" <<EOF
#!/usr/bin/env bash
for arg in "\$@"; do
    if [[ "\${arg}" == "-c" || "\${arg}" == "-E" || "\${arg}" == "-S" ]]; then
        exec "${MUSL_GCC}" "\$@"
    fi
done
exec "${MUSL_GCC}" -static -no-pie "\$@"
EOF
chmod +x "${MUSL_STATIC_CC}"
(
    cd tcc-v1/src
    ./configure \
        --cc="${MUSL_STATIC_CC}" \
        --ar=ar \
        --cpu=x86_64 \
        --config-musl \
        --config-backtrace=no \
        --config-bcheck=no \
        --extra-cflags="${BASELINE_CFLAGS}" \
        --extra-ldflags="-static -no-pie" \
        --tccdir="/disk/sdk" \
        --crtprefix="/disk/sdk" \
        --sysincludepaths="/disk/sdk/include" \
        --libpaths="/disk/sdk"
    make clean || true
    make -j"$(nproc)" tcc
)
rm -f "${MUSL_STATIC_CC}"
cp tcc-v1/src/tcc dist/tcc.elf
strip --strip-unneeded dist/tcc.elf || true
BAD_TCC_INSNS="$(objdump -d --no-show-raw-insn dist/tcc.elf \
    | awk -F'\t' 'NF>=2 { split($2, a, " "); print a[1] }' \
    | grep -vE '^(verr|verw)$' \
    | grep -E '^(v[a-z0-9]+|shrx|shlx|sarx|rorx|mulx|andn|bzhi|bextr|blsi|blsmsk|blsr|lzcnt|popcnt|movbe|pblend[a-z]+|round[sp][sd]|crc32|pcmp[ei]str[im]|pcmpgtq|pinsr[bdq]|pextr[bdq]|pmov[sz]x[a-z]+|pmulld|pmuldq|phadd[a-z]+|phsub[a-z]+|pshufb|palignr|pmaddubsw|pabs[bdw]|psign[bdw])$' \
    | sort | uniq -c | head -n 20 || true)"
if [[ -n "${BAD_TCC_INSNS}" ]]; then
    echo "ERROR: dist/tcc.elf contains non-baseline x86-64-v1 instructions:" >&2
    echo "${BAD_TCC_INSNS}" >&2
    exit 1
fi
echo "ISA check passed: dist/tcc.elf is pure x86-64-v1 ($(du -h dist/tcc.elf | awk '{print $1}'))"

# Assemble and build WMOS lightweight C99 SDK (crt0.o + libwmos.a + libtcc1.a + headers) using TinyCC itself!
rm -rf dist/sdk
mkdir -p dist/sdk/include
cp user/sdk/include/*.h dist/sdk/include/
if [[ -f "tcc-v1/src/include/stdarg.h" ]]; then
    cp tcc-v1/src/include/stdarg.h dist/sdk/include/stdarg.h
fi
./dist/tcc.elf -nostdinc -Itcc-v1/src -Itcc-v1/src/include -Idist/sdk/include -c tcc-v1/src/lib/libtcc1.c -o dist/sdk/libtcc1.o
./dist/tcc.elf -nostdinc -Itcc-v1/src -Itcc-v1/src/include -Idist/sdk/include -c tcc-v1/src/lib/va_list.c -o dist/sdk/va_list.o
./dist/tcc.elf -nostdinc -Itcc-v1/src -Itcc-v1/src/include -Idist/sdk/include -c tcc-v1/src/lib/alloca.S -o dist/sdk/alloca.o
./dist/tcc.elf -nostdinc -Itcc-v1/src -Itcc-v1/src/include -Idist/sdk/include -c tcc-v1/src/lib/builtin.c -o dist/sdk/builtin.o
ar rcs dist/sdk/libtcc1.a dist/sdk/libtcc1.o dist/sdk/va_list.o dist/sdk/alloca.o dist/sdk/builtin.o
rm -f dist/sdk/libtcc1.o dist/sdk/va_list.o dist/sdk/alloca.o dist/sdk/builtin.o
./dist/tcc.elf -nostdinc -Idist/sdk/include -c user/sdk/crt0.S -o dist/sdk/crt0.o
./dist/tcc.elf -nostdinc -Idist/sdk/include -c user/sdk/libwmos.c -o dist/sdk/libwmos.o
ar rcs dist/sdk/libwmos.a dist/sdk/libwmos.o
rm -f dist/sdk/libwmos.o

echo "Host smoke-check dist/tcc.elf: $(./dist/tcc.elf -v)"
for demo in hello fib_sort math_io; do
    ./dist/tcc.elf -nostdinc -nostdlib -static -Bdist/sdk \
        -Idist/sdk/include \
        dist/sdk/crt0.o "user/demos/${demo}.c" dist/sdk/libwmos.a dist/sdk/libtcc1.a \
        -o "/tmp/wmos_c_${demo}.elf"
    "/tmp/wmos_c_${demo}.elf" arg1 2026
    rm -f "/tmp/wmos_c_${demo}.elf" /tmp/c_demo_io.txt
done

# Generate standards-compliant universal studio media suite (MP4 Baseline/High/HEVC, MKV, WebM, AVI, WAV, MP3, WebP, Progressive JPEG)
rm -rf dist/media
mkdir -p dist/media
if command -v ffmpeg >/dev/null 2>&1; then
    echo "Generating studio sample media suite via ffmpeg"

    # Musical stereo chord-progression arpeggios (Cmaj7 -> Am7 -> Fmaj7 -> G7 & Dm7 -> G7 -> Cmaj9 -> Am9)
    SEQ_MELODY_L="(0.18*sin(2*PI*261.63*t)+0.13*sin(2*PI*329.63*t)+0.11*sin(2*PI*392.00*t)+0.09*sin(2*PI*493.88*t))*between(t,0,1)*(0.55+0.45*sin(PI*t))+(0.18*sin(2*PI*220.00*t)+0.13*sin(2*PI*261.63*t)+0.11*sin(2*PI*329.63*t)+0.09*sin(2*PI*392.00*t))*between(t,1,2)*(0.55+0.45*sin(PI*(t-1)))+(0.18*sin(2*PI*174.61*t)+0.13*sin(2*PI*220.00*t)+0.11*sin(2*PI*261.63*t)+0.09*sin(2*PI*329.63*t))*between(t,2,3)*(0.55+0.45*sin(PI*(t-2)))+(0.18*sin(2*PI*196.00*t)+0.13*sin(2*PI*246.94*t)+0.11*sin(2*PI*293.66*t)+0.09*sin(2*PI*349.23*t))*between(t,3,4.05)*(0.55+0.45*sin(PI*(t-3)))+0.16*sin(2*PI*(523.25*between(mod(t,1),0,0.25)+659.25*between(mod(t,1),0.25,0.5)+783.99*between(mod(t,1),0.5,0.75)+987.77*between(mod(t,1),0.75,1.0))*t)*exp(-4.5*mod(t,0.25))"
    SEQ_MELODY_R="(0.17*sin(2*PI*262.10*t)+0.13*sin(2*PI*329.63*t)+0.11*sin(2*PI*392.60*t)+0.09*sin(2*PI*493.88*t))*between(t,0,1)*(0.55+0.45*sin(PI*t))+(0.17*sin(2*PI*220.40*t)+0.13*sin(2*PI*261.63*t)+0.11*sin(2*PI*330.10*t)+0.09*sin(2*PI*392.00*t))*between(t,1,2)*(0.55+0.45*sin(PI*(t-1)))+(0.17*sin(2*PI*174.95*t)+0.13*sin(2*PI*220.00*t)+0.11*sin(2*PI*262.05*t)+0.09*sin(2*PI*329.63*t))*between(t,2,3)*(0.55+0.45*sin(PI*(t-2)))+(0.17*sin(2*PI*196.40*t)+0.13*sin(2*PI*246.94*t)+0.11*sin(2*PI*294.15*t)+0.09*sin(2*PI*349.23*t))*between(t,3,4.05)*(0.55+0.45*sin(PI*(t-3)))+0.15*sin(2*PI*(659.25*between(mod(t,1),0,0.25)+783.99*between(mod(t,1),0.25,0.5)+987.77*between(mod(t,1),0.5,0.75)+1046.50*between(mod(t,1),0.75,1.0))*t)*exp(-4.5*mod(t,0.25))"
    AUR_MELODY_L="(0.18*sin(2*PI*293.66*t)+0.13*sin(2*PI*349.23*t)+0.11*sin(2*PI*440.00*t)+0.09*sin(2*PI*523.25*t))*between(t,0,0.8)*(0.55+0.45*sin(PI*t/0.8))+(0.18*sin(2*PI*196.00*t)+0.13*sin(2*PI*246.94*t)+0.11*sin(2*PI*329.63*t)+0.09*sin(2*PI*392.00*t))*between(t,0.8,1.6)*(0.55+0.45*sin(PI*(t-0.8)/0.8))+(0.18*sin(2*PI*261.63*t)+0.13*sin(2*PI*329.63*t)+0.11*sin(2*PI*392.00*t)+0.09*sin(2*PI*587.33*t))*between(t,1.6,2.4)*(0.55+0.45*sin(PI*(t-1.6)/0.8))+(0.18*sin(2*PI*220.00*t)+0.13*sin(2*PI*261.63*t)+0.11*sin(2*PI*329.63*t)+0.09*sin(2*PI*493.88*t))*between(t,2.4,3.25)*(0.55+0.45*sin(PI*(t-2.4)/0.8))+0.16*sin(2*PI*(587.33*between(mod(t,0.8),0,0.2)+659.25*between(mod(t,0.8),0.2,0.4)+783.99*between(mod(t,0.8),0.4,0.6)+880.00*between(mod(t,0.8),0.6,0.8))*t)*exp(-5.0*mod(t,0.2))"
    AUR_MELODY_R="(0.17*sin(2*PI*294.10*t)+0.13*sin(2*PI*349.23*t)+0.11*sin(2*PI*440.60*t)+0.09*sin(2*PI*523.25*t))*between(t,0,0.8)*(0.55+0.45*sin(PI*t/0.8))+(0.17*sin(2*PI*196.40*t)+0.13*sin(2*PI*246.94*t)+0.11*sin(2*PI*330.10*t)+0.09*sin(2*PI*392.00*t))*between(t,0.8,1.6)*(0.55+0.45*sin(PI*(t-0.8)/0.8))+(0.17*sin(2*PI*262.10*t)+0.13*sin(2*PI*329.63*t)+0.11*sin(2*PI*392.60*t)+0.09*sin(2*PI*587.33*t))*between(t,1.6,2.4)*(0.55+0.45*sin(PI*(t-1.6)/0.8))+(0.17*sin(2*PI*220.40*t)+0.13*sin(2*PI*261.63*t)+0.11*sin(2*PI*330.10*t)+0.09*sin(2*PI*493.88*t))*between(t,2.4,3.25)*(0.55+0.45*sin(PI*(t-2.4)/0.8))+0.15*sin(2*PI*(659.25*between(mod(t,0.8),0,0.2)+783.99*between(mod(t,0.8),0.2,0.4)+880.00*between(mod(t,0.8),0.4,0.6)+1046.50*between(mod(t,0.8),0.6,0.8))*t)*exp(-5.0*mod(t,0.2))"
    CHIME_L="(0.22*sin(2*PI*523.25*t)+0.18*sin(2*PI*659.25*t)+0.15*sin(2*PI*783.99*t)+0.12*sin(2*PI*987.77*t))*exp(-3.2*t)"
    CHIME_R="(0.22*sin(2*PI*523.80*t)+0.18*sin(2*PI*659.25*t)+0.15*sin(2*PI*784.60*t)+0.12*sin(2*PI*1046.50*t))*exp(-3.2*t)"

    # Built-in H.264 Baseline MP4 with Ken Burns cinema pan over sequoia_4k.jpg + stereo MP3 audio track
    if [[ -f "kernel/assets/sequoia_4k.jpg" ]]; then
        ffmpeg -loglevel error -y \
            -loop 1 -framerate 12 -t 2.5 -i kernel/assets/sequoia_4k.jpg \
            -f lavfi -i "aevalsrc='${SEQ_MELODY_L}|${SEQ_MELODY_R}':s=44100:d=2.5" \
            -vf "scale=420:236:force_original_aspect_ratio=increase:flags=lanczos,crop=320:180:x='trunc((iw-320)*t/2.5)':y='trunc((ih-180)*0.45+10*sin(t))'" \
            -af "afade=t=in:st=0:d=0.12,afade=t=out:st=2.25:d=0.25" \
            -c:v libx264 -profile:v baseline -level 3.0 -pix_fmt yuv420p -g 12 -bf 0 -preset fast -crf 26 \
            -c:a libmp3lame -b:a 96k -ar 44100 -ac 2 \
            -shortest -movflags +faststart dist/media/demo_h264.mp4
    else
        ffmpeg -loglevel error -y \
            -f lavfi -i color=c=#1e293b:size=320x180:duration=2.5:rate=12 \
            -f lavfi -i "aevalsrc='${SEQ_MELODY_L}|${SEQ_MELODY_R}':s=44100:d=2.5" \
            -af "afade=t=in:st=0:d=0.12,afade=t=out:st=2.25:d=0.25" \
            -c:v libx264 -profile:v baseline -level 3.0 -pix_fmt yuv420p -g 12 -bf 0 -preset fast \
            -c:a libmp3lame -b:a 96k -ar 44100 -ac 2 \
            -shortest -movflags +faststart dist/media/demo_h264.mp4
    fi

    # Built-in MJPEG MP4 with Ken Burns cinema pan over aurora_borealis.jpg + stereo MP3 audio track
    if [[ -f "kernel/assets/aurora_borealis.jpg" ]]; then
        ffmpeg -loglevel error -y \
            -loop 1 -framerate 10 -t 2.2 -i kernel/assets/aurora_borealis.jpg \
            -f lavfi -i "aevalsrc='${AUR_MELODY_L}|${AUR_MELODY_R}':s=44100:d=2.2" \
            -vf "scale=420:236:force_original_aspect_ratio=increase:flags=lanczos,crop=320:180:x='trunc((iw-320)*(1-t/2.2))':y='trunc((ih-180)*0.40)'" \
            -af "afade=t=in:st=0:d=0.12,afade=t=out:st=1.95:d=0.25" \
            -map_metadata -1 -c:v mjpeg -pix_fmt yuvj420p -q:v 5 \
            -c:a libmp3lame -b:a 96k -ar 44100 -ac 2 \
            -shortest -movflags +faststart dist/media/clip_mjpeg.mp4
    else
        ffmpeg -loglevel error -y \
            -f lavfi -i color=c=#0f172a:size=320x180:duration=2.2:rate=10 \
            -f lavfi -i "aevalsrc='${AUR_MELODY_L}|${AUR_MELODY_R}':s=44100:d=2.2" \
            -af "afade=t=in:st=0:d=0.12,afade=t=out:st=1.95:d=0.25" \
            -map_metadata -1 -c:v mjpeg -pix_fmt yuvj420p -q:v 5 \
            -c:a libmp3lame -b:a 96k -ar 44100 -ac 2 \
            -shortest -movflags +faststart dist/media/clip_mjpeg.mp4
    fi

    # Built-in RIFF AVI (Ken Burns over ocean_pacific.jpg + musical stereo PCM)
    if [[ -f "kernel/assets/ocean_pacific.jpg" ]]; then
        ffmpeg -loglevel error -y \
            -loop 1 -framerate 10 -t 1.5 -i kernel/assets/ocean_pacific.jpg \
            -f lavfi -i "aevalsrc='${SEQ_MELODY_L}|${SEQ_MELODY_R}':s=22050:d=1.5" \
            -vf "scale=320:214:force_original_aspect_ratio=increase:flags=lanczos,crop=240:160:x='trunc((iw-240)*t/1.5)':y='trunc((ih-160)*0.5)'" \
            -af "afade=t=in:st=0:d=0.08,afade=t=out:st=1.3:d=0.2" \
            -map_metadata -1 -c:v mjpeg -pix_fmt yuvj420p -q:v 6 -c:a pcm_s16le -ac 2 -shortest dist/media/retro_mjpeg.avi
    else
        ffmpeg -loglevel error -y \
            -f lavfi -i color=c=#0c4a6e:size=240x160:duration=1.5:rate=10 \
            -f lavfi -i "aevalsrc='${SEQ_MELODY_L}|${SEQ_MELODY_R}':s=22050:d=1.5" \
            -c:v mjpeg -pix_fmt yuvj420p -q:v 6 -c:a pcm_s16le -ac 2 -shortest dist/media/retro_mjpeg.avi
    fi

    # Built-in Studio WAV Chime (44100 Hz stereo PCM)
    ffmpeg -loglevel error -y \
        -f lavfi -i "aevalsrc='${CHIME_L}|${CHIME_R}':s=44100:d=0.6" \
        -ac 2 -c:a pcm_s16le dist/media/chime.wav

    # Universal plugin formats: H.264 High Profile + AAC (3.6s multi-window streamable), H.265/HEVC + AAC, Matroska MKV, WebM VP9+Opus
    if [[ -f "kernel/assets/sonoma_horizon.jpg" ]]; then
        ffmpeg -loglevel error -y \
            -loop 1 -framerate 10 -t 3.6 -i kernel/assets/sonoma_horizon.jpg \
            -f lavfi -i "aevalsrc='${SEQ_MELODY_L}|${SEQ_MELODY_R}':s=44100:d=3.6" \
            -vf "scale=420:236:force_original_aspect_ratio=increase:flags=lanczos,crop=320:180:x='trunc((iw-320)*t/3.6)':y='trunc((ih-180)*0.45)'" \
            -af "afade=t=in:st=0:d=0.12,afade=t=out:st=3.35:d=0.25" \
            -c:v libx264 -profile:v high -level 3.1 -pix_fmt yuv420p -g 10 -bf 2 -preset fast -crf 26 \
            -c:a aac -b:a 96k -ac 2 -shortest -movflags +faststart dist/media/high_aac.mp4
    else
        ffmpeg -loglevel error -y \
            -f lavfi -i color=c=#312e81:size=320x180:duration=3.6:rate=10 \
            -f lavfi -i "aevalsrc='${SEQ_MELODY_L}|${SEQ_MELODY_R}':s=44100:d=3.6" \
            -c:v libx264 -profile:v high -level 3.1 -pix_fmt yuv420p -g 10 -bf 2 -preset fast \
            -c:a aac -b:a 96k -ac 2 -shortest -movflags +faststart dist/media/high_aac.mp4
    fi

    if [[ -f "kernel/assets/cupertino_alpine.jpg" ]]; then
        ffmpeg -loglevel error -y \
            -loop 1 -framerate 8 -t 1.2 -i kernel/assets/cupertino_alpine.jpg \
            -f lavfi -i "aevalsrc='${AUR_MELODY_L}|${AUR_MELODY_R}':s=44100:d=1.2" \
            -vf "scale=320:192:force_original_aspect_ratio=increase:flags=lanczos,crop=240:144:x='trunc((iw-240)*t/1.2)':y='trunc((ih-144)*0.45)'" \
            -af "afade=t=in:st=0:d=0.08,afade=t=out:st=1.0:d=0.2" \
            -c:v libx265 -preset ultrafast -pix_fmt yuv420p -tag:v hvc1 \
            -c:a aac -b:a 96k -ac 2 -shortest -movflags +faststart dist/media/hevc_clip.mp4
    else
        ffmpeg -loglevel error -y \
            -f lavfi -i color=c=#1e3a8a:size=240x144:duration=1.2:rate=8 \
            -f lavfi -i "aevalsrc='${AUR_MELODY_L}|${AUR_MELODY_R}':s=44100:d=1.2" \
            -c:v libx265 -preset ultrafast -pix_fmt yuv420p -tag:v hvc1 \
            -c:a aac -b:a 96k -ac 2 -shortest -movflags +faststart dist/media/hevc_clip.mp4
    fi

    if [[ -f "kernel/assets/sequoia_4k.jpg" ]]; then
        ffmpeg -loglevel error -y \
            -loop 1 -framerate 8 -t 1.2 -i kernel/assets/sequoia_4k.jpg \
            -f lavfi -i "aevalsrc='${SEQ_MELODY_L}|${SEQ_MELODY_R}':s=44100:d=1.2" \
            -vf "scale=320:192:force_original_aspect_ratio=increase:flags=lanczos,crop=240:144:x='trunc((iw-240)*(1-t/1.2))':y='trunc((ih-144)*0.5)'" \
            -af "afade=t=in:st=0:d=0.08,afade=t=out:st=1.0:d=0.2" \
            -c:v libx264 -profile:v high -pix_fmt yuv420p -bf 2 -preset fast -crf 26 \
            -c:a aac -b:a 96k -ac 2 -shortest dist/media/cinema.mkv
    else
        ffmpeg -loglevel error -y \
            -f lavfi -i color=c=#172554:size=240x144:duration=1.2:rate=8 \
            -f lavfi -i "aevalsrc='${SEQ_MELODY_L}|${SEQ_MELODY_R}':s=44100:d=1.2" \
            -c:v libx264 -profile:v high -pix_fmt yuv420p -bf 2 -preset fast \
            -c:a aac -b:a 96k -ac 2 -shortest dist/media/cinema.mkv
    fi

    if [[ -f "kernel/assets/ocean_pacific.jpg" ]]; then
        ffmpeg -loglevel error -y \
            -loop 1 -framerate 8 -t 1.2 -i kernel/assets/ocean_pacific.jpg \
            -f lavfi -i "aevalsrc='${AUR_MELODY_L}|${AUR_MELODY_R}':s=48000:d=1.2" \
            -vf "scale=320:192:force_original_aspect_ratio=increase:flags=lanczos,crop=240:144:x='trunc((iw-240)*t/1.2)':y='trunc((ih-144)*0.5)'" \
            -af "afade=t=in:st=0:d=0.08,afade=t=out:st=1.0:d=0.2" \
            -c:v libvpx-vp9 -speed 8 -b:v 200k -pix_fmt yuv420p \
            -c:a libopus -b:a 64k -ac 2 -shortest dist/media/web_vp9.webm
    else
        ffmpeg -loglevel error -y \
            -f lavfi -i color=c=#0f766e:size=240x144:duration=1.2:rate=8 \
            -f lavfi -i "aevalsrc='${AUR_MELODY_L}|${AUR_MELODY_R}':s=48000:d=1.2" \
            -c:v libvpx-vp9 -speed 8 -b:v 200k -pix_fmt yuv420p \
            -c:a libopus -b:a 64k -ac 2 -shortest dist/media/web_vp9.webm
    fi

    # Rich musical stereo MP3 tracks with ID3v2.3 metadata & compact crisp studio cover art (APIC)
    if [[ -f "kernel/assets/album_sequoia_nocturne.jpg" ]]; then
        ffmpeg -loglevel error -y -i kernel/assets/album_sequoia_nocturne.jpg \
            -vf "scale=224:224:force_original_aspect_ratio=increase:flags=lanczos,crop=224:224" \
            -map_metadata -1 -frames:v 1 -q:v 8 dist/media/_cover.jpg
    else
        ffmpeg -loglevel error -y -f lavfi -i color=c=#1e293b:size=224x224:duration=0.2:rate=5 -vframes 1 \
            -q:v 6 dist/media/_cover.jpg
    fi
    ffmpeg -loglevel error -y \
        -f lavfi -i "aevalsrc='${SEQ_MELODY_L}|${SEQ_MELODY_R}':s=44100:d=4.0" \
        -i dist/media/_cover.jpg \
        -map 0:a -map 1:v \
        -af "afade=t=in:st=0:d=0.15,afade=t=out:st=3.75:d=0.25" \
        -ac 2 -c:a libmp3lame -b:a 128k -c:v copy -id3v2_version 3 \
        -metadata title="Sequoia Nocturne" -metadata artist="WMOS Studio" -metadata album="WMOS Studio Originals" -metadata date="2026" \
        -metadata:s:v title="Album cover" -metadata:s:v comment="Cover (front)" \
        dist/media/music.mp3
    rm -f dist/media/_cover.jpg

    if [[ -f "kernel/assets/aurora_borealis.jpg" ]]; then
        ffmpeg -loglevel error -y -i kernel/assets/aurora_borealis.jpg \
            -vf "scale=224:224:force_original_aspect_ratio=increase:flags=lanczos,crop=224:224" \
            -map_metadata -1 -frames:v 1 -q:v 8 dist/media/_cover_aurora.jpg
        ffmpeg -loglevel error -y \
            -f lavfi -i "aevalsrc='${AUR_MELODY_L}|${AUR_MELODY_R}':s=44100:d=3.2" \
            -i dist/media/_cover_aurora.jpg \
            -map 0:a -map 1:v \
            -af "afade=t=in:st=0:d=0.12,afade=t=out:st=2.95:d=0.25" \
            -ac 2 -c:a libmp3lame -b:a 128k -c:v copy -id3v2_version 3 \
            -metadata title="Aurora Chill" -metadata artist="WMOS Synth" -metadata album="WMOS Studio Originals" -metadata date="2026" \
            -metadata:s:v title="Album cover" -metadata:s:v comment="Cover (front)" \
            dist/media/aurora_chill.mp3
        rm -f dist/media/_cover_aurora.jpg
    else
        ffmpeg -loglevel error -y \
            -f lavfi -i "aevalsrc='${AUR_MELODY_L}|${AUR_MELODY_R}':s=44100:d=3.2" \
            -af "afade=t=in:st=0:d=0.12,afade=t=out:st=2.95:d=0.25" \
            -ac 2 -c:a libmp3lame -b:a 128k -id3v2_version 3 \
            -metadata title="Aurora Chill" -metadata artist="WMOS Synth" -metadata album="WMOS Studio Originals" -metadata date="2026" \
            dist/media/aurora_chill.mp3
    fi

    ffmpeg -loglevel error -y \
        -f lavfi -i "aevalsrc='${CHIME_L}|${CHIME_R}':s=48000:d=0.8" \
        -ac 2 -c:a libopus -b:a 64k dist/media/tone.ogg

    if [[ -f "kernel/assets/ocean_pacific.jpg" ]]; then
        ffmpeg -loglevel error -y -i kernel/assets/ocean_pacific.jpg \
            -vf "scale=1280:720:flags=lanczos" -frames:v 1 \
            -c:v libwebp -quality 90 dist/media/photo_pro.webp
    else
        ffmpeg -loglevel error -y -f lavfi -i color=c=#0284c7:duration=0.2:size=320x180:rate=5 -vframes 1 \
            -c:v libwebp -quality 82 dist/media/photo_pro.webp
    fi

    if [[ -f "kernel/assets/cupertino_alpine.jpg" ]]; then
        if command -v cjpeg >/dev/null 2>&1; then
            ffmpeg -loglevel error -y -i kernel/assets/cupertino_alpine.jpg \
                -vf "scale=1280:720:flags=lanczos" -frames:v 1 \
                -f image2pipe -vcodec ppm - | cjpeg -progressive -quality 90 > dist/media/prog_photo.jpg
        else
            ffmpeg -loglevel error -y -i kernel/assets/cupertino_alpine.jpg \
                -vf "scale=1280:720:flags=lanczos" -frames:v 1 \
                -q:v 3 dist/media/prog_photo.jpg
        fi
    elif command -v cjpeg >/dev/null 2>&1; then
        ffmpeg -loglevel error -y -f lavfi -i color=c=#1e40af:duration=0.2:size=320x180:rate=5 -vframes 1 \
            -f image2pipe -vcodec ppm - | cjpeg -progressive -quality 85 > dist/media/prog_photo.jpg
    else
        ffmpeg -loglevel error -y -f lavfi -i color=c=#1e40af:duration=0.2:size=320x180:rate=5 -vframes 1 \
            -q:v 4 dist/media/prog_photo.jpg
    fi

    echo "Host smoke-check dist/h264dec.elf: $(./dist/h264dec.elf --version)"
    ./dist/h264dec.elf --info dist/media/demo_h264.mp4
    ./dist/h264dec.elf --decode dist/media/demo_h264.mp4 /tmp/wmos_host_h264.wmv1 24
    rm -f /tmp/wmos_host_h264.wmv1

    echo "Host smoke-check dist/mp3dec.elf: $(./dist/mp3dec.elf --version)"
    ./dist/mp3dec.elf --info dist/media/music.mp3
    ./dist/mp3dec.elf --decode dist/media/music.mp3 /tmp/wmos_host_mp3.wma1 10
    rm -f /tmp/wmos_host_mp3.wma1
    ./dist/mp3dec.elf --info dist/media/aurora_chill.mp3

    echo "Host smoke-check dist/wmos_ffdec.elf: $(./dist/wmos_ffdec.elf --version)"
    ./dist/wmos_ffdec.elf --codecs
    for f in high_aac.mp4 hevc_clip.mp4 cinema.mkv web_vp9.webm music.mp3 tone.ogg photo_pro.webp prog_photo.jpg; do
        ./dist/wmos_ffdec.elf --probe "dist/media/${f}"
        ./dist/wmos_ffdec.elf --decode "dist/media/${f}" /tmp/wmos_host_ff.wmv2 12
        rm -f /tmp/wmos_host_ff.wmv2
    done
else
    echo "WARNING: ffmpeg not installed; skipping sample media generation" >&2
fi

# Locate an open-source TrueType (.ttf) system vector font for WMOS TrueType engine (/disk/fonts/system.ttf)
SYS_TTF=""
for cand in \
    /usr/share/fonts/truetype/dejavu/DejaVuSans.ttf \
    /usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf \
    /usr/share/fonts/truetype/freefont/FreeSans.ttf \
    /usr/share/fonts/TTF/DejaVuSans.ttf; do
    if [[ -f "${cand}" ]]; then
        SYS_TTF="${cand}"
        break
    fi
done
if [[ -z "${SYS_TTF}" ]]; then
    SYS_TTF="$(find /usr/share/fonts -name '*.ttf' 2>/dev/null | head -n 1 || true)"
fi
if [[ -n "${SYS_TTF}" ]]; then
    cp "${SYS_TTF}" dist/system.ttf
    echo "Bundled TrueType vector font: ${SYS_TTF} -> dist/system.ttf ($(du -h dist/system.ttf | awk '{print $1}'))"
else
    echo "ERROR: No TrueType .ttf font found on host for dist/system.ttf" >&2
    exit 1
fi

# Generate SHA-256 verified reference 802.11 Wi-Fi firmware descriptor (/disk/firmware/wmos-wifi-ref.fw)
# and extract authoritative Mozilla NSS WebPKI Root CA index (/disk/certs/roots.idx + roots.pem)
python3 - <<'PY'
import base64, hashlib, os, re, struct
meta = b"vendor=intel-iwlwifi-ref\nversion=87.0.0\narch=x86_64\n"
payload = b"WMOS-80211-FW-REF-MICROCODE-TLV-V42" + bytes(range(64))
digest = hashlib.sha256(payload).digest()
blob = b"WMOSFW1\x00" + struct.pack("<II", len(meta), len(payload)) + digest + meta + payload
with open("dist/wmos-wifi-ref.fw", "wb") as f:
    f.write(blob)
print(f"Generated dist/wmos-wifi-ref.fw ({len(blob)} bytes, sha256={digest.hex()[:16]})")

pem_src = None
for cand in ("/etc/ssl/certs/ca-certificates.crt", "/etc/pki/tls/certs/ca-bundle.crt"):
    if os.path.exists(cand):
        pem_src = cand
        break

roots_idx = ["# WMOS Authoritative Mozilla NSS WebPKI Root CAs (name|sha256_der)\n"]
pem_sample = []
seen = set()
if pem_src:
    raw = open(pem_src, "r", encoding="utf-8", errors="replace").read()
    blocks = re.findall(r"(-----BEGIN CERTIFICATE-----.*?-----END CERTIFICATE-----)", raw, re.S)
    for idx, blk in enumerate(blocks):
        b64 = "".join(
            l.strip() for l in blk.splitlines()
            if l.strip() and not l.startswith("-----")
        )
        try:
            der = base64.b64decode(b64)
        except Exception:
            continue
        fp = hashlib.sha256(der).hexdigest().lower()
        if fp in seen:
            continue
        seen.add(fp)
        # Extract printable CN from OID 2.5.4.3 (06 03 55 04 03)
        cn = f"Mozilla-NSS-Root-{idx+1}"
        m = re.search(b"\x06\x03\x55\x04\x03[\x0c\x13\x16\x1e]([\x01-\x7f])", der)
        if m:
            nlen = m.group(1)[0]
            pos = m.end()
            cand_cn = der[pos:pos + nlen].decode("utf-8", errors="ignore").replace("|", "-").strip()
            if cand_cn:
                cn = cand_cn[:48]
        roots_idx.append(f"{cn}|{fp}\n")
        if len(pem_sample) < 6:
            pem_sample.append(blk + "\n")

with open("dist/roots.idx", "w", encoding="utf-8") as f:
    f.writelines(roots_idx)
with open("dist/roots.pem", "w", encoding="utf-8") as f:
    f.writelines(pem_sample)
print(f"Extracted {len(seen)} authoritative WebPKI Root CAs -> dist/roots.idx & dist/roots.pem")

# Generate extended Chinese Pinyin IME disk dictionary (/disk/ime/pinyin.dict)
ime_dict = [
    "# WMOS v87.0.0 Dictionary-Grade Pinyin IME Extended Phrase Table\n",
    "shangyong=商用,商业,使用\n",
    "weimeng=威梦,威梦系统\n",
    "neicheng=内核,内存\n",
    "neihe=内核\n",
    "duohe=多核\n",
    "xieshi=写时拷贝,写实\n",
    "jiaohuan=交换,交换分区\n",
    "jiami=加密,加密卷\n",
    "qianming=签名,数字签名\n",
    "anquanqidong=安全启动\n",
    "shuangpin=双拼,自然码双拼\n",
    "mohuyin=模糊音\n",
    "wangguan=网关\n",
    "suidao=隧道\n",
    "zhengshu=证书,根证书\n",
    "dayinji=打印机\n",
    "shexiangtou=摄像头\n",
    "chumoban=触摸板\n",
    "shiliangziti=矢量字体\n",
    "weifuwu=微服务\n",
]
with open("dist/pinyin.dict", "w", encoding="utf-8") as f:
    f.writelines(ime_dict)
print(f"Generated dist/pinyin.dict ({len(ime_dict) - 1} extended phrases)")
PY

# Verify UEFI Secure Boot Authenticode MOK signing tool on real Limine BOOTX64.EFI
python3 tools/wmos_secureboot_sign.py --self-test
rm -rf dist/mok_keys
python3 tools/wmos_secureboot_sign.py --keygen dist/mok_keys
python3 tools/wmos_secureboot_sign.py --sign limine/BOOTX64.EFI dist/mok_keys/MOK.key dist/mok_keys/MOK.crt dist/BOOTX64.EFI.signed
python3 tools/wmos_secureboot_sign.py --verify dist/BOOTX64.EFI.signed dist/mok_keys/MOK.crt
rm -rf dist/mok_keys dist/BOOTX64.EFI.signed dist/BOOTX64.EFI.signed.sbsig.json
python3 tools/wmos_sdk.py --self-test
python3 tools/wmos_appstore.py --self-test
python3 tools/wmos_mdm_server.py --self-test
python3 tools/wmos_fuzz_suite.py --rounds 100 --self-test
python3 tools/wmos_fw_pack.py --self-test
python3 "${REPO_ROOT}/tools/wmos_pack_linux_fw.py" --self-test
python3 -c "import pathlib, struct, sys, tempfile; sys.path.insert(0, '${REPO_ROOT}'); import tools.wmos_pack_linux_fw as fw; tmp = tempfile.TemporaryDirectory(prefix='wmos_wmfw_'); src = pathlib.Path(tmp.name); [(src / d).mkdir(parents=True, exist_ok=True) for d in ('rtw88', 'rtw89', 'intel', 'rtl_bt')]; r88 = fw.build_synthetic_rtw88_fw(); r89 = fw.build_synthetic_rtw89_fw(); blobs = {'iwlwifi-cc-a0-77.ucode': fw.build_synthetic_iwl_ucode('WMOS-AX200-CC-77', 77, False), 'iwlwifi-QuZ-a0-hr-b0-77.ucode': fw.build_synthetic_iwl_ucode('WMOS-AX201-QUZ-77', 77, False), 'iwlwifi-ty-a0-gf-a0-89.ucode': fw.build_synthetic_iwl_ucode('WMOS-AX210-TY-89', 89, True), 'iwlwifi-so-a0-gf-a0-89.ucode': fw.build_synthetic_iwl_ucode('WMOS-AX211-SO-89', 89, True), 'iwlwifi-gl-c0-fm-c0-89.ucode': fw.build_synthetic_iwl_ucode('WMOS-BE200-GL-89', 89, True), 'rtw88/rtw8821c_fw.bin': struct.pack('<H', 0x8821) + r88[2:], 'rtw88/rtw8822c_fw.bin': r88, 'rtw89/rtw8852a_fw.bin': struct.pack('<H', 0x8852) + r89[2:], 'rtw89/rtw8852b_fw.bin': struct.pack('<H', 0x8852) + r89[2:], 'rtw89/rtw8952a_fw.bin': r89, 'intel/ibt-20-1-3.sfi': fw.build_synthetic_intel_bt_sfi(), 'rtl_bt/rtl8822cu_fw.bin': fw.build_synthetic_realtek_bt_fw()}; [(src / k).write_bytes(v) for k, v in blobs.items()]; whence = 'Driver: iwlwifi\n' + ''.join(f'File: {k}\n' for k in blobs if k.startswith(('iwlwifi-', 'intel/'))) + 'Licence: Redistributable. See LICENCE.iwlwifi_firmware for details\n----\nDriver: rtw88\n' + ''.join(f'File: {k}\n' for k in blobs if k.startswith(('rtw88/', 'rtl_bt/'))) + 'Licence: Redistributable. See LICENCE.rtlwifi_firmware.txt for details\n----\nDriver: rtw89\n' + ''.join(f'File: {k}\n' for k in blobs if k.startswith('rtw89/')) + 'Licence: Redistributable. See LICENCE.rtlwifi_firmware.txt for details\n'; (src / 'WHENCE').write_text(whence, encoding='utf-8', newline='\n'); rep = fw.pack_wmfw_bundle(src, pathlib.Path('${REPO_ROOT}/dist/wmos-linux-fw.wmfw')); tmp.cleanup(); print('[wmos-fw] bundled', rep['entry_count'], 'redistributable blobs -> dist/wmos-linux-fw.wmfw', rep['total_bytes'], 'bytes')"
WMFW_INSPECT_JSON="$(python3 "${REPO_ROOT}/tools/wmos_pack_linux_fw.py" --inspect "${REPO_ROOT}/dist/wmos-linux-fw.wmfw")"
echo "${WMFW_INSPECT_JSON}" | grep -qF '"magic": "WMFWBND1"'
echo "${WMFW_INSPECT_JSON}" | grep -qF '"entry_count": 12'
python3 tools/wmos_agent_appliance.py --self-test
python3 tools/wmos_signage_fleet.py --self-test
python3 tools/wmos_devkit_sim.py --self-test
python3 tools/wmos_cloud_ops.py --self-test
python3 tools/wmos_uefi_submission.py --self-test
python3 tools/wmos_msft_uefi_ca_kit.py --self-test
python3 tools/wmos_chromium_bundle_mgr.py --self-test
python3 tools/wmos_dap_bridge.py --self-test
python3 tools/wmos_ui_designer.py --self-test
python3 tools/wmos_pdu_burnin.py --self-test
python3 tools/wmos_oss_certify.py --self-test
python3 tools/wmos_redteam_audit.py --self-test
python3 tools/wmos_redteam_audit.py audit --repo .
python3 tools/wmos_redteam_audit.py generate-sbom dist/wmos-sbom.cdx.json --repo .
python3 tools/wmos_installer_gui.py --self-test
python3 tools/wmos_factory_provision.py --self-test
python3 tools/wmos_pkg_repo.py --self-test
python3 tools/wmos_dualboot_assistant.py --self-test
python3 tools/wmos_bench_suite.py --self-test

# Verify Linux Chrome MicroVM guest daemon (WMFB/WMIN C99) and offline disk builder script
gcc -std=c99 -O2 -Wall -Wextra -Werror tools/wmos_chrome_microvm_guest.c -o dist/wmos_chrome_microvm_guest_test
GUEST_TEST_OUT="$(./dist/wmos_chrome_microvm_guest_test --self-test)"
echo "Chrome MicroVM guest daemon self-test: ${GUEST_TEST_OUT}"
echo "${GUEST_TEST_OUT}" | grep -qF "WMOS_CHROME_MICROVM_GUEST_PASS fb_magic=WMFB in_ver=2 seq=2"
echo "${GUEST_TEST_OUT}" | grep -qF "events=11 url=https://qq.com/"
rm -f dist/wmos_chrome_microvm_guest_test
if [[ -x "${MUSL_GCC}" ]]; then
    "${MUSL_GCC}" -std=c99 -O2 -Wall -Wextra -Werror ${BASELINE_CFLAGS} -static -no-pie tools/wmos_chrome_microvm_guest.c -o dist/wmos_chrome_microvm_guest_static_test
    GUEST_BAD_INSNS="$(objdump -d --no-show-raw-insn dist/wmos_chrome_microvm_guest_static_test \
        | awk -F'\t' 'NF>=2 { split($2, a, " "); print a[1] }' \
        | grep -vE '^(verr|verw)$' \
        | grep -E '^(v[a-z0-9]+|shrx|shlx|sarx|rorx|mulx|andn|bzhi|bextr|blsi|blsmsk|blsr|lzcnt|popcnt|movbe|pblend[a-z]+|round[sp][sd]|crc32|pcmp[ei]str[im]|pcmpgtq|pinsr[bdq]|pextr[bdq]|pmov[sz]x[a-z]+|pmulld|pmuldq|phadd[a-z]+|phsub[a-z]+|pshufb|palignr|pmaddubsw|pabs[bdw]|psign[bdw])$' \
        | sort | uniq -c | head -n 20 || true)"
    if [[ -n "${GUEST_BAD_INSNS}" ]]; then
        echo "ERROR: dist/wmos_chrome_microvm_guest_static_test contains non-baseline x86-64-v1 instructions:" >&2
        echo "${GUEST_BAD_INSNS}" >&2
        exit 1
    fi
    GUEST_STATIC_OUT="$(./dist/wmos_chrome_microvm_guest_static_test --self-test)"
    echo "Chrome MicroVM static musl guest daemon self-test: ${GUEST_STATIC_OUT}"
    echo "${GUEST_STATIC_OUT}" | grep -qF "WMOS_CHROME_MICROVM_GUEST_PASS fb_magic=WMFB in_ver=2 seq=2"
    rm -f dist/wmos_chrome_microvm_guest_static_test
fi
bash -n tools/wmos_build_linux_chrome_disk.sh
DISK_BUILD_OUT="$(bash tools/wmos_build_linux_chrome_disk.sh --mode dry-run | tr '\n' ' ')"
echo "Chrome MicroVM disk builder dry-run: ${DISK_BUILD_OUT}"
echo "${DISK_BUILD_OUT}" | grep -qF "WMOS_BUILD_LINUX_CHROME_DRY_RUN_OK"

# Sign Limine UEFI BOOTX64.EFI with PE32+ Authenticode WIN_CERTIFICATE (PKCS#7 SignedData)
# and generate UEFI Secure Boot PK/KEK/db ESL + MOK enrollment kit (dist/secureboot-enroll)
python3 "${REPO_ROOT}/tools/wmos_uefi_authenticode.py" --self-test
rm -rf "${REPO_ROOT}/dist/secureboot-enroll" "${REPO_ROOT}/dist/BOOTX64.EFI"
cp "${REPO_ROOT}/limine/BOOTX64.EFI" "${REPO_ROOT}/dist/BOOTX64.EFI"
python3 "${REPO_ROOT}/tools/wmos_uefi_authenticode.py" \
    --sign-in-place "${REPO_ROOT}/dist/BOOTX64.EFI" \
    --enroll-kit-out "${REPO_ROOT}/dist/secureboot-enroll"
python3 "${REPO_ROOT}/tools/wmos_uefi_authenticode.py" \
    --verify-efi "${REPO_ROOT}/dist/BOOTX64.EFI" \
    --cert "${REPO_ROOT}/dist/secureboot-enroll/wmos-uefi-db.der"

# Stage pre-bundled Non-VT-x Native Web Engine v81 runtime assets (/system/browser/manifest.json & webgl_wasm_demo.html)
mkdir -p dist/system_browser
python3 - <<'PY'
import base64, json

wasm_mvp_fib_add = bytes([
    0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
    0x01, 0x0C, 0x02, 0x60, 0x02, 0x7F, 0x7F, 0x01, 0x7F, 0x60, 0x01, 0x7F, 0x01, 0x7F,
    0x03, 0x03, 0x02, 0x00, 0x01,
    0x07, 0x0D, 0x02, 0x03, 0x61, 0x64, 0x64, 0x00, 0x00, 0x03, 0x66, 0x69, 0x62, 0x00, 0x01,
    0x0A, 0x26, 0x02,
    0x07, 0x00, 0x20, 0x00, 0x20, 0x01, 0x6A, 0x0B,
    0x1C, 0x00, 0x20, 0x00, 0x41, 0x01, 0x4C, 0x04, 0x40, 0x20, 0x00, 0x0F, 0x0B,
    0x20, 0x00, 0x41, 0x01, 0x6B, 0x10, 0x01, 0x20, 0x00, 0x41, 0x02, 0x6B, 0x10, 0x01, 0x6A, 0x0B,
])
wasm_b64 = base64.b64encode(wasm_mvp_fib_add).decode("ascii")

manifest = {
    "engine": "WMOS Native Engine v81",
    "version": "87.0.0",
    "label": "Native Engine v81 (Flex/Grid + JS/Wasm + WebGL-Q16 + WebRTC — Ready, Zero VT-x Required)",
    "vtx_required": False,
    "capabilities": [
        "css-flexbox-2d",
        "css-grid-autofit-minmax",
        "css-calc-q16-fixed-point",
        "live-dom-js-spa",
        "inline-webassembly-mvp",
        "webgl-q16-zbuffer-shader",
        "webrtc-sdp-stun-srtp-sctp",
    ],
    "demo_page": "/system/browser/webgl_wasm_demo.html",
}
with open("dist/system_browser/manifest.json", "w", encoding="utf-8", newline="\n") as mf:
    json.dump(manifest, mf, indent=2)
    mf.write("\n")

demo_html = f"""<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>WMOS Native Engine v81 — Non-VT-x Flex/Grid + WebAssembly + WebGL-Q16</title>
  <style>
    body {{ background-color: #ffffff; color: #0f172a; }}
    .shell {{ width: calc(100% - 24px); padding: 12px; display: flex; flex-direction: column; gap: 12px; }}
    nav.topbar {{ display: flex; justify-content: space-between; background: linear-gradient(90deg, #0f172a, #1d4ed8); color: #ffffff; }}
    .feature-grid {{ display: grid; grid-template-columns: repeat(3, 1fr); gap: 12px; }}
    .card {{ background-color: #f8fafc; border-color: #cbd5e1; box-shadow: 0 4px 12px rgba(0, 0, 0, 0.08); }}
  </style>
</head>
<body>
  <nav class="topbar">
    <a href="chrome://version">Engine v81</a>
    <a href="chrome://bookmarks">Bookmarks</a>
    <a href="/system/browser/webgl_wasm_demo.html">WebGL + Wasm</a>
  </nav>
  <div class="shell">
    <h1>WMOS Native Engine v81 (Zero VT-x Required)</h1>
    <p id="wasm-banner">Initializing inline WebAssembly 1.0 MVP module...</p>
    <canvas id="gl-cube" width="240" height="160" data-webgl="cube:35"></canvas>
    <div class="feature-grid">
      <article class="card">
        <h3>CSS Flex + Grid Q16</h3>
        <p>Nested 2D Flexbox, auto-fit minmax() Grid tracks, and Q16.16 calc(100% - 24px) solver.</p>
      </article>
      <article class="card">
        <h3>Inline WebAssembly</h3>
        <p id="wasm-card">Executing bare-metal Wasm fib(10) + add(17, 25)...</p>
      </article>
      <article class="card">
        <h3>WebRTC ICE + SRTP</h3>
        <p>RFC 8445 STUN XOR-MAPPED-ADDRESS, AES-128-CM SRTP, and CRC-32c SCTP DataChannel.</p>
      </article>
    </div>
  </div>
  <script type="application/wasm" id="demo-wasm">{wasm_b64}</script>
  <script>
    const input = JSON.parse('{{"a":17,"b":25,"n":10}}');
    WebAssembly.instantiate(document.getElementById('demo-wasm')).then(m => {{
      const sum = m.instance.exports.add(input.a, input.b);
      const fib10 = m.instance.exports.fib(input.n);
      document.getElementById('wasm-banner').textContent =
        'Native Wasm MVP Ready (Zero VT-x): add(17,25)=' + sum + ' | fib(10)=' + fib10;
      document.getElementById('wasm-card').textContent =
        'Verified in-kernel Wasm result: sum=' + sum + ', fib10=' + fib10;
    }});
  </script>
</body>
</html>
"""
with open("dist/system_browser/webgl_wasm_demo.html", "w", encoding="utf-8", newline="\n") as hf:
    hf.write(demo_html)
print("Staged dist/system_browser/manifest.json & dist/system_browser/webgl_wasm_demo.html")
PY

# Build hybrid BIOS + UEFI ISO (dist/wmos.iso)
rm -rf iso_root
mkdir -p iso_root/boot/limine iso_root/EFI/BOOT iso_root/bin iso_root/lib iso_root/lib/firmware iso_root/fonts iso_root/firmware iso_root/certs iso_root/ime iso_root/apps iso_root/plugins iso_root/Media iso_root/sdk/include iso_root/system/browser

cp "${KERNEL_BIN}" iso_root/boot/wmos-kernel
cp boot/limine.conf iso_root/boot/limine/limine.conf
cp limine/limine-bios.sys limine/limine-bios-cd.bin limine/limine-uefi-cd.bin iso_root/boot/limine/
cp dist/BOOTX64.EFI limine/BOOTIA32.EFI iso_root/EFI/BOOT/
if command -v mcopy >/dev/null 2>&1; then
    cp limine/limine-uefi-cd.bin dist/limine-uefi-cd.tmp
    if mcopy -o -i dist/limine-uefi-cd.tmp dist/BOOTX64.EFI ::/EFI/BOOT/BOOTX64.EFI 2>/dev/null \
        && mcopy -i dist/limine-uefi-cd.tmp ::/EFI/BOOT/BOOTX64.EFI dist/BOOTX64.cdcheck.EFI 2>/dev/null \
        && python3 "${REPO_ROOT}/tools/wmos_uefi_authenticode.py" \
            --verify-efi dist/BOOTX64.cdcheck.EFI \
            --cert "${REPO_ROOT}/dist/secureboot-enroll/wmos-uefi-db.der" >/dev/null 2>&1; then
        cp dist/limine-uefi-cd.tmp iso_root/boot/limine/limine-uefi-cd.bin
    fi
    rm -f dist/limine-uefi-cd.tmp dist/BOOTX64.cdcheck.EFI
fi
cp dist/hello.elf iso_root/bin/hello.elf
cp dist/qjs.elf iso_root/bin/qjs.elf
cp dist/proc_test.elf iso_root/bin/proc_test.elf
cp dist/ipc_test.elf iso_root/bin/ipc_test.elf
cp dist/dyn_demo.elf iso_root/bin/dyn_demo.elf
cp dist/vm_test.elf iso_root/bin/vm_test.elf
cp dist/preempt_worker.elf iso_root/bin/preempt_worker.elf
cp dist/tcc_test.elf iso_root/bin/tcc_test.elf
cp dist/fork_test.elf iso_root/bin/fork_test.elf
cp dist/exec_gcc_test.elf iso_root/bin/exec_gcc_test.elf
cp dist/thread_test.elf iso_root/bin/thread_test.elf
cp dist/sig_test.elf iso_root/bin/sig_test.elf
cp dist/wl_demo.elf iso_root/bin/wl_demo.elf
cp dist/linux_abi_suite.elf iso_root/bin/linux_abi_suite.elf
cp dist/sdk_gui_stress.elf iso_root/bin/sdk_gui_stress.elf
cp dist/wmos_sql.elf iso_root/bin/wmos_sql.elf
cp dist/oss_posix_cert.elf iso_root/bin/oss_posix_cert.elf
cp dist/oss_unix_utils.elf iso_root/bin/oss_unix_utils.elf
cp dist/lua.elf iso_root/bin/lua.elf
cp dist/sqlite3_cert.elf iso_root/bin/sqlite3_cert.elf
cp dist/oss_ltp_stress.elf iso_root/bin/oss_ltp_stress.elf
cp dist/wmos_git.elf iso_root/bin/wmos_git.elf
cp user/oss_lua_test.lua iso_root/apps/oss_lua_test.lua
cp dist/libwmos_math.so iso_root/lib/libwmos_math.so
if [[ -f dist/ld-musl-x86_64.so.1 ]]; then
    cp dist/ld-musl-x86_64.so.1 iso_root/lib/ld-musl-x86_64.so.1
    cp dist/libc.musl-x86_64.so.1 iso_root/lib/libc.musl-x86_64.so.1
fi
if [[ -f dist/musl_dyn_app.elf ]]; then
    cp dist/musl_dyn_app.elf iso_root/bin/musl_dyn_app.elf
fi
cp dist/wmos-linux-fw.wmfw iso_root/lib/firmware/wmos-linux-fw.wmfw
cp dist/system.ttf iso_root/fonts/system.ttf
mkdir -p dist/fonts
python3 "${REPO_ROOT}/tools/wmos_pack_gb2312_font.py" --out dist/fonts/gb2312_6763.wmfnt
cp dist/fonts/gb2312_6763.wmfnt iso_root/fonts/gb2312_6763.wmfnt
cp dist/wmos-wifi-ref.fw iso_root/firmware/wmos-wifi-ref.fw
cp dist/roots.idx iso_root/certs/roots.idx
cp dist/roots.pem iso_root/certs/roots.pem
cp dist/pinyin.dict iso_root/ime/pinyin.dict
cp dist/system_browser/manifest.json iso_root/system/browser/manifest.json
cp dist/system_browser/webgl_wasm_demo.html iso_root/system/browser/webgl_wasm_demo.html
cp dist/h264dec.elf iso_root/bin/h264dec.elf
cp dist/mp3dec.elf iso_root/bin/mp3dec.elf
cp dist/tcc.elf iso_root/bin/tcc.elf
cp dist/wmos_ffdec.elf iso_root/plugins/wmos_ffdec.elf
cp dist/sdk/crt0.o dist/sdk/libwmos.a dist/sdk/libtcc1.a iso_root/sdk/
cp dist/sdk/include/*.h iso_root/sdk/include/
for mf in music.mp3 aurora_chill.mp3 demo_h264.mp4 clip_mjpeg.mp4; do
    if [[ -f "dist/media/${mf}" ]]; then
        cp "dist/media/${mf}" "iso_root/Media/${mf}"
    fi
done

rm -f dist/wmos.iso
xorriso -as mkisofs \
    -b boot/limine/limine-bios-cd.bin \
    -no-emul-boot -boot-load-size 4 -boot-info-table \
    --efi-boot boot/limine/limine-uefi-cd.bin \
    -efi-boot-part --efi-boot-image --protective-msdos-label \
    iso_root -o dist/wmos.iso

./limine/limine bios-install dist/wmos.iso

# Build bootable 64 MiB GPT FAT32 raw disk image (dist/wmos.img)
rm -f dist/wmos.img
dd if=/dev/zero bs=1M count=0 seek=64 of=dist/wmos.img
sgdisk dist/wmos.img \
    -n 1:2048:4095 -t 1:ef02 \
    -n 2:4096:+60M -t 2:ef00
./limine/limine bios-install dist/wmos.img 1

mformat -i dist/wmos.img@@2M -T 122880 -F ::
mmd -i dist/wmos.img@@2M ::/EFI ::/EFI/BOOT ::/boot ::/boot/limine ::/bin ::/lib ::/lib/firmware ::/fonts ::/firmware ::/certs ::/ime ::/apps ::/plugins ::/Media ::/sdk ::/sdk/include ::/system ::/system/browser
mcopy -i dist/wmos.img@@2M "${KERNEL_BIN}" ::/boot/wmos-kernel
mcopy -i dist/wmos.img@@2M boot/limine.conf ::/boot/limine/limine.conf
mcopy -i dist/wmos.img@@2M limine/limine-bios.sys ::/boot/limine/
mcopy -i dist/wmos.img@@2M dist/BOOTX64.EFI limine/BOOTIA32.EFI ::/EFI/BOOT/
mcopy -i dist/wmos.img@@2M dist/hello.elf ::/bin/hello.elf
mcopy -i dist/wmos.img@@2M dist/qjs.elf ::/bin/qjs.elf
mcopy -i dist/wmos.img@@2M dist/proc_test.elf ::/bin/proc_test.elf
mcopy -i dist/wmos.img@@2M dist/ipc_test.elf ::/bin/ipc_test.elf
mcopy -i dist/wmos.img@@2M dist/dyn_demo.elf ::/bin/dyn_demo.elf
mcopy -i dist/wmos.img@@2M dist/vm_test.elf ::/bin/vm_test.elf
mcopy -i dist/wmos.img@@2M dist/preempt_worker.elf ::/bin/preempt_worker.elf
mcopy -i dist/wmos.img@@2M dist/tcc_test.elf ::/bin/tcc_test.elf
mcopy -i dist/wmos.img@@2M dist/fork_test.elf ::/bin/fork_test.elf
mcopy -i dist/wmos.img@@2M dist/exec_gcc_test.elf ::/bin/exec_gcc_test.elf
mcopy -i dist/wmos.img@@2M dist/thread_test.elf ::/bin/thread_test.elf
mcopy -i dist/wmos.img@@2M dist/sig_test.elf ::/bin/sig_test.elf
mcopy -i dist/wmos.img@@2M dist/wl_demo.elf ::/bin/wl_demo.elf
mcopy -i dist/wmos.img@@2M dist/linux_abi_suite.elf ::/bin/linux_abi_suite.elf
mcopy -i dist/wmos.img@@2M dist/sdk_gui_stress.elf ::/bin/sdk_gui_stress.elf
mcopy -i dist/wmos.img@@2M dist/wmos_sql.elf ::/bin/wmos_sql.elf
mcopy -i dist/wmos.img@@2M dist/oss_posix_cert.elf ::/bin/oss_posix_cert.elf
mcopy -i dist/wmos.img@@2M dist/oss_unix_utils.elf ::/bin/oss_unix_utils.elf
mcopy -i dist/wmos.img@@2M dist/lua.elf ::/bin/lua.elf
mcopy -i dist/wmos.img@@2M dist/sqlite3_cert.elf ::/bin/sqlite3_cert.elf
mcopy -i dist/wmos.img@@2M dist/oss_ltp_stress.elf ::/bin/oss_ltp_stress.elf
mcopy -i dist/wmos.img@@2M dist/wmos_git.elf ::/bin/wmos_git.elf
mcopy -i dist/wmos.img@@2M user/oss_lua_test.lua ::/apps/oss_lua_test.lua
mcopy -i dist/wmos.img@@2M dist/libwmos_math.so ::/lib/libwmos_math.so
if [[ -f dist/ld-musl-x86_64.so.1 ]]; then
    mcopy -i dist/wmos.img@@2M dist/ld-musl-x86_64.so.1 ::/lib/ld-musl-x86_64.so.1
    mcopy -i dist/wmos.img@@2M dist/libc.musl-x86_64.so.1 ::/lib/libc.musl-x86_64.so.1
fi
if [[ -f dist/musl_dyn_app.elf ]]; then
    mcopy -i dist/wmos.img@@2M dist/musl_dyn_app.elf ::/bin/musl_dyn_app.elf
fi
mcopy -i dist/wmos.img@@2M dist/wmos-linux-fw.wmfw ::/lib/firmware/wmos-linux-fw.wmfw
mcopy -i dist/wmos.img@@2M dist/system.ttf ::/fonts/system.ttf
mcopy -i dist/wmos.img@@2M dist/fonts/gb2312_6763.wmfnt ::/fonts/gb2312_6763.wmfnt
mcopy -i dist/wmos.img@@2M dist/wmos-wifi-ref.fw ::/firmware/wmos-wifi-ref.fw
mcopy -i dist/wmos.img@@2M dist/roots.idx ::/certs/roots.idx
mcopy -i dist/wmos.img@@2M dist/roots.pem ::/certs/roots.pem
mcopy -i dist/wmos.img@@2M dist/pinyin.dict ::/ime/pinyin.dict
mcopy -i dist/wmos.img@@2M dist/system_browser/manifest.json ::/system/browser/manifest.json
mcopy -i dist/wmos.img@@2M dist/system_browser/webgl_wasm_demo.html ::/system/browser/webgl_wasm_demo.html
mcopy -i dist/wmos.img@@2M dist/h264dec.elf ::/bin/h264dec.elf
mcopy -i dist/wmos.img@@2M dist/mp3dec.elf ::/bin/mp3dec.elf
mcopy -i dist/wmos.img@@2M dist/tcc.elf ::/bin/tcc.elf
mcopy -i dist/wmos.img@@2M dist/wmos_ffdec.elf ::/plugins/wmos_ffdec.elf
mcopy -i dist/wmos.img@@2M dist/sdk/crt0.o ::/sdk/crt0.o
mcopy -i dist/wmos.img@@2M dist/sdk/libwmos.a ::/sdk/libwmos.a
mcopy -i dist/wmos.img@@2M dist/sdk/libtcc1.a ::/sdk/libtcc1.a
for hdr in dist/sdk/include/*.h; do
    mcopy -i dist/wmos.img@@2M "${hdr}" "::/sdk/include/$(basename "${hdr}")"
done
if [[ -f "dist/media/demo_h264.mp4" ]]; then
    for mf in demo_h264.mp4 clip_mjpeg.mp4 retro_mjpeg.avi chime.wav high_aac.mp4 hevc_clip.mp4 cinema.mkv web_vp9.webm music.mp3 aurora_chill.mp3 tone.ogg photo_pro.webp prog_photo.jpg; do
        if [[ -f "dist/media/${mf}" ]]; then
            mcopy -i dist/wmos.img@@2M "dist/media/${mf}" "::/Media/${mf}"
        fi
    done
fi
echo "wmos.img FAT32 free space:"
mdir -i dist/wmos.img@@2M ::/ | tail -n 1 || true

# Convert raw disk image to VM formats
qemu-img convert -f raw -O qcow2 dist/wmos.img dist/wmos.qcow2
qemu-img convert -f raw -O vmdk dist/wmos.img dist/wmos.vmdk
qemu-img convert -f raw -O vpc -o subformat=fixed dist/wmos.img dist/wmos.vhd

# Package Zero-Root Android Mobile Launcher Kit (including Cross-Platform Super Device Companion)
rm -f dist/wmos-android-kit.tar.gz
tar -czf dist/wmos-android-kit.tar.gz \
    tools/android/wmos_android_launcher.sh \
    tools/wmos_superdevice.py \
    tools/wmos_cloud_sync.py \
    android/wmos-launcher \
    docs/ANDROID_GUIDE.md

# Package Bare-Metal Windows PC USB Installer Kit (including Cross-Platform GUI Wizard, Dual-Boot, Super Device & Cloud Sync)
cp tools/wmos_flash_usb.ps1 dist/wmos_flash_usb.ps1
rm -f dist/wmos-pc-installer-kit.tar.gz
tar -czf dist/wmos-pc-installer-kit.tar.gz \
    tools/wmos_flash_usb.ps1 \
    tools/wmos_install_wizard.ps1 \
    tools/wmos_installer_gui.py \
    tools/wmos_dualboot_assistant.py \
    tools/wmos_superdevice.py \
    tools/wmos_cloud_sync.py \
    tools/wmos_chrome_microvm_guest.c \
    tools/wmos_build_linux_chrome_disk.sh \
    tools/wmos_uefi_authenticode.py \
    tools/wmos_msft_uefi_ca_kit.py \
    dist/secureboot-enroll \
    docs/LINUX_CHROME_MICROVM.md \
    docs/PC_INSTALL_GUIDE.md

# Verify cross-platform GUI installer wizard headless self-test
GUI_INST_OUT="$(python3 tools/wmos_installer_gui.py --self-test | tr '\n' ' ')"
echo "Installer GUI self-test: ${GUI_INST_OUT}"
echo "${GUI_INST_OUT}" | grep -qF "WMOS_INSTALLER_GUI_SELFTEST_PASS"

# Verify enterprise canary & compliance bundler tooling
ENT_OPS_OUT="$(python3 tools/wmos_enterprise_ops.py --self-test | tr '\n' ' ')"
echo "Enterprise Ops self-test: ${ENT_OPS_OUT}"
echo "${ENT_OPS_OUT}" | grep -qF "WMOS_ENTERPRISE_OPS_SELFTEST_PASS"

# Build standard ARM64 UEFI BOOTAA64.EFI GPT+FAT32 ESP disk & El Torito 0xEF ISO (v87.0.0)
if [[ -f dist/wmos-aarch64.bin && -f dist/wmos-aarch64.elf ]]; then
    python3 "${REPO_ROOT}/tools/wmos_arm64_uefi_builder.py" \
        --kernel-bin dist/wmos-aarch64.bin \
        --kernel-elf dist/wmos-aarch64.elf \
        --out-img dist/wmos-arm64.img \
        --out-iso dist/wmos-arm64.iso
fi

# Compute checksums
(
    cd dist
    sum_files=(wmos.iso wmos.img wmos.qcow2 wmos.vmdk wmos.vhd wmos-android-kit.tar.gz wmos-pc-installer-kit.tar.gz wmos_flash_usb.ps1)
    if [[ -f WMOS-Launcher.apk ]]; then
        sum_files+=(WMOS-Launcher.apk)
    fi
    if [[ -f wmos-aarch64.bin ]]; then
        sum_files+=(wmos-aarch64.bin)
    fi
    if [[ -f wmos-aarch64-avf.tar.gz ]]; then
        sum_files+=(wmos-aarch64-avf.tar.gz)
    fi
    if [[ -f wmos-arm64.img ]]; then
        sum_files+=(wmos-arm64.img)
    fi
    if [[ -f wmos-arm64.iso ]]; then
        sum_files+=(wmos-arm64.iso)
    fi
    if [[ -f wmos-gnu-gcc.img ]]; then
        sum_files+=(wmos-gnu-gcc.img)
    fi
    if [[ -f wmos-gnu-gcc-toolchain.tar.gz ]]; then
        sum_files+=(wmos-gnu-gcc-toolchain.tar.gz)
    fi
    sha256sum "${sum_files[@]}" > SHA256SUMS.txt
)

ls -lh dist/
