#!/bin/bash
# setup-sysroot.sh — Build the patched wasi-libc sysroot (one-time setup)
# Uses Agent OS's patches to add socket support via host_net WASM imports.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")" && pwd)"
VENDOR_DIR="$ROOT_DIR/vendor"
AGENT_OS_DIR="$VENDOR_DIR/agent-os"
SYSROOT_DIR="$VENDOR_DIR/sysroot"

# Skip if sysroot already exists
if [ -f "$SYSROOT_DIR/lib/wasm32-wasi/libc.a" ]; then
    echo "Sysroot already exists at $SYSROOT_DIR — skipping"
    exit 0
fi

# 1. Download wasi-sdk 25 if not present
WASI_SDK_DIR="$VENDOR_DIR/wasi-sdk"
if [ ! -d "$WASI_SDK_DIR" ]; then
    echo "=== Downloading wasi-sdk 25 ==="
    ARCH=$(uname -m)
    OS=$(uname -s | tr '[:upper:]' '[:lower:]')
    case "$OS-$ARCH" in
        darwin-arm64)  WASI_SDK_ARCHIVE="wasi-sdk-25.0-arm64-macos.tar.gz" ;;
        darwin-x86_64) WASI_SDK_ARCHIVE="wasi-sdk-25.0-x86_64-macos.tar.gz" ;;
        linux-x86_64)  WASI_SDK_ARCHIVE="wasi-sdk-25.0-x86_64-linux.tar.gz" ;;
        linux-aarch64) WASI_SDK_ARCHIVE="wasi-sdk-25.0-arm64-linux.tar.gz" ;;
        *) echo "Unsupported platform: $OS-$ARCH"; exit 1 ;;
    esac
    WASI_SDK_URL="https://github.com/WebAssembly/wasi-sdk/releases/download/wasi-sdk-25/$WASI_SDK_ARCHIVE"
    echo "Downloading wasi-sdk 25 from $WASI_SDK_URL ..."
    mkdir -p "$VENDOR_DIR"
    curl -L "$WASI_SDK_URL" -o "/tmp/$WASI_SDK_ARCHIVE"
    mkdir -p "$WASI_SDK_DIR"
    tar xzf "/tmp/$WASI_SDK_ARCHIVE" -C "$WASI_SDK_DIR" --strip-components=1
    rm -f "/tmp/$WASI_SDK_ARCHIVE"
fi

# Verify wasi-sdk
WASI_CC="$WASI_SDK_DIR/bin/clang"
WASI_AR="$WASI_SDK_DIR/bin/llvm-ar"
WASI_NM="$WASI_SDK_DIR/bin/llvm-nm"
if [ ! -x "$WASI_CC" ]; then
    echo "ERROR: wasi-sdk clang not found at $WASI_CC"
    exit 1
fi

# 2. Clone agent-os if not present (for patches)
if [ ! -d "$AGENT_OS_DIR" ]; then
    echo "=== Cloning agent-os for patches ==="
    git clone --depth=1 https://github.com/rivet-dev/agent-os "$AGENT_OS_DIR"
fi

# 3. Clone and patch wasi-libc
WASI_LIBC_DIR="$VENDOR_DIR/wasi-libc"
WASI_LIBC_COMMIT="574b88da481569b65a237cb80daf9a2d5aeaf82d"
PATCHES_DIR="$AGENT_OS_DIR/registry/native/patches/wasi-libc"
OVERRIDES_DIR="$AGENT_OS_DIR/registry/native/patches/wasi-libc-overrides"

if [ ! -d "$WASI_LIBC_DIR" ]; then
    echo "=== Cloning wasi-libc ==="
    git clone https://github.com/WebAssembly/wasi-libc.git "$WASI_LIBC_DIR"
    git -C "$WASI_LIBC_DIR" checkout "$WASI_LIBC_COMMIT"
fi

# 4. Apply patches
echo "=== Applying wasi-libc patches ==="
for patch in "$PATCHES_DIR"/*.patch; do
    name="$(basename "$patch")"
    if patch --dry-run -p1 -d "$WASI_LIBC_DIR" < "$patch" > /dev/null 2>&1; then
        echo "  Applying $name"
        patch -p1 -d "$WASI_LIBC_DIR" < "$patch" > /dev/null 2>&1
    else
        echo "  Already applied: $name"
    fi
done

# 5. Build the patched sysroot
echo "=== Building patched wasi-libc sysroot ==="
rm -rf "$SYSROOT_DIR"

make -C "$WASI_LIBC_DIR" \
    CC="$WASI_CC" \
    AR="$WASI_AR" \
    NM="$WASI_NM" \
    SYSROOT="$SYSROOT_DIR" \
    libc \
    -j"$(sysctl -n hw.ncpu 2>/dev/null || nproc 2>/dev/null || echo 4)"

# 6. Install CRT startup files from vanilla wasi-sdk sysroot
SYSROOT_LIB="$SYSROOT_DIR/lib/wasm32-wasi"
VANILLA_LIB="$WASI_SDK_DIR/share/wasi-sysroot/lib/wasm32-wasi"
for crt in "$VANILLA_LIB"/crt*.o; do
    [ -f "$crt" ] && cp "$crt" "$SYSROOT_LIB/"
done

# 7. Create empty dummy libraries
for lib in m rt pthread crypt util xnet resolv; do
    "$WASI_AR" crs "$SYSROOT_LIB/lib${lib}.a" 2>/dev/null || true
done

# 8. Remove conflicting objects
"$WASI_AR" d "$SYSROOT_LIB/libc.a" accept-wasip1.o send.o recv.o select.o poll.o 2>/dev/null || true
"$WASI_AR" d "$SYSROOT_LIB/libc.a" sigaction.o signal.o 2>/dev/null || true

# 9. Create wasip1 symlinks
for subdir in include lib; do
    if [ -d "$SYSROOT_DIR/$subdir/wasm32-wasi" ] && [ ! -e "$SYSROOT_DIR/$subdir/wasm32-wasip1" ]; then
        ln -s wasm32-wasi "$SYSROOT_DIR/$subdir/wasm32-wasip1"
    fi
done

# 10. Install sysroot overrides if present
if [ -d "$OVERRIDES_DIR" ] && ls "$OVERRIDES_DIR"/*.c >/dev/null 2>&1; then
    echo "=== Installing sysroot overrides ==="
    OVERRIDE_CFLAGS="--target=wasm32-wasip1 --sysroot=$SYSROOT_DIR -O2 -D_GNU_SOURCE"
    MUSL_INTERNAL_DIR="$WASI_LIBC_DIR/libc-top-half/musl/src/internal"
    MUSL_ARCH_DIR="$WASI_LIBC_DIR/libc-top-half/musl/arch/wasm32"

    # Remove original conflicting objects
    for sym in fcntl strfmon open_wmemstream swprintf inet_ntop __pthread_mutex_lock pthread_attr_setguardsize pthread_mutexattr_setrobust __pthread_key_create fmtmsg; do
        OBJ_LINE=$("$WASI_NM" --print-file-name "$SYSROOT_LIB/libc.a" 2>/dev/null | { grep " [TW] ${sym}\$" || true; } | head -1)
        if [ -n "$OBJ_LINE" ]; then
            OBJ=$(echo "$OBJ_LINE" | sed 's/.*:\([^:]*\.o\):.*/\1/')
            [ -n "$OBJ" ] && "$WASI_AR" d "$SYSROOT_LIB/libc.a" "$OBJ" 2>/dev/null || true
        fi
    done

    for src in "$OVERRIDES_DIR"/*.c; do
        name="$(basename "${src%.c}")"
        EXTRA_FLAGS=""
        case "$name" in
            pthread_key) EXTRA_FLAGS="-I$MUSL_INTERNAL_DIR -I$MUSL_ARCH_DIR" ;;
        esac
        echo "  Compiling override: $name"
        "$WASI_CC" $OVERRIDE_CFLAGS $EXTRA_FLAGS -c "$src" -o "$SYSROOT_LIB/override_${name}.o"
        "$WASI_AR" r "$SYSROOT_LIB/libc.a" "$SYSROOT_LIB/override_${name}.o"
        rm -f "$SYSROOT_LIB/override_${name}.o"
    done
fi

echo ""
echo "=== Patched sysroot ready at $SYSROOT_DIR ==="
ls -lh "$SYSROOT_LIB/libc.a"
