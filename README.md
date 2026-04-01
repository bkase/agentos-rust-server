# Rust WASM in Agent OS Isolates

A demo that compiles Rust to WASI WebAssembly and runs it inside [Rivet Agent OS](https://github.com/rivet-dev/agent-os) isolates — lightweight in-process sandboxes with ~6ms cold starts.

Two VMs run simultaneously, each serving HTTP requests backed by a Rust WASM fibonacci computation. The VMs are completely isolated from each other despite running in the same Node.js process.

```
curl "http://localhost:3001/fib?n=10"  →  {"n":10,"result":55,"vm":1,"wasm_ms":0}
curl "http://localhost:3002/fib?n=20"  →  {"n":20,"result":6765,"vm":2,"wasm_ms":0}
```

## Architecture

```
Host (Node.js)              VM 1                        VM 2
┌──────────────┐   ┌─────────────────────┐   ┌─────────────────────┐
│ HTTP proxy   │   │ Node.js HTTP server │   │ Node.js HTTP server │
│ :3001 ──────────→│   execSync("fib N") │   │   execSync("fib N") │
│ :3002 ──────────→│         │           │   │         │           │
└──────────────┘   │    ┌────▼────┐      │   │    ┌────▼────┐      │
                   │    │ Rust    │      │   │    │ Rust    │      │
                   │    │ WASM    │      │   │    │ WASM    │      │
                   │    │ (53 KB) │      │   │    │ (53 KB) │      │
                   │    └─────────┘      │   │    └─────────┘      │
                   └─────────────────────┘   └─────────────────────┘
```

Each request flows: **HTTP proxy** → **Node.js inside VM** → **Rust WASM `fib` command** (compiled to WASI, executed by Agent OS's WebAssembly runtime).

## Prerequisites

- Node.js 22+
- Rust nightly with `wasm32-wasip1` target and `rust-src` component:
  ```bash
  rustup toolchain install nightly
  rustup target add wasm32-wasip1 --toolchain nightly
  rustup component add rust-src --toolchain nightly
  ```

## Quick Start

```bash
npm install
bash build.sh
npm start
```

Then in another terminal:

```bash
curl "http://localhost:3001/fib?n=10"   # VM 1: {"n":10,"result":55,"vm":1}
curl "http://localhost:3002/fib?n=20"   # VM 2: {"n":20,"result":6765,"vm":2}
curl "http://localhost:3001/fib?n=93"   # Max before u64 overflow
curl "http://localhost:3002/"           # Status endpoint
```

## What's Interesting

**Rust compiled to WASM running in an in-process sandbox.** Agent OS provides a full POSIX environment (filesystem, processes, networking) inside your Node.js process via WebAssembly and V8 isolates. No Docker, no VMs, no containers — just `npm install`.

**Two isolated VMs in one process.** Each VM has its own filesystem, process table, and network stack. They share nothing. Both run the same 53KB Rust WASM binary independently.

**Patched Rust std for WASI networking.** The repo includes a patched `std::net` implementation (`patches/wasip1.rs`) that replaces Rust's "unsupported" stubs with real socket calls routed through Agent OS's `host_net` WASM imports. Combined with Agent OS's patched wasi-libc (`setup-sysroot.sh`), this enables full TCP networking from Rust WASM — the same mechanism that lets Agent OS run `curl` as a WASM binary. The fibonacci CLI doesn't use networking, but the patched std is ready for when you want to build a Rust HTTP server in WASM.

## Project Structure

```
src/main.ts             # Host orchestrator — creates 2 VMs, HTTP proxies
fib-server/src/main.rs  # Rust fibonacci CLI (compiled to WASI WASM)
patches/wasip1.rs       # Patched Rust std::net for Agent OS socket support
setup-sysroot.sh        # Builds patched wasi-libc with host_net socket imports
build.sh                # Compiles Rust → WASM via cargo -Z build-std
```

## Building the Patched Sysroot (Optional)

To build Rust programs that use `std::net` TCP networking inside Agent OS:

```bash
bash setup-sysroot.sh   # Downloads wasi-sdk, patches wasi-libc, builds sysroot
```

This produces a wasi-libc with socket support via Agent OS's `host_net` WASM imports (`net_socket`, `net_bind`, `net_listen`, `net_accept`, `net_send`, `net_recv`, etc.). See `patches/wasip1.rs` for the corresponding Rust std modifications.
