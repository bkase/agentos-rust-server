import { AgentOs } from "@rivet-dev/agent-os-core";
import common from "@rivet-dev/agent-os-common";
import { resolve, dirname } from "path";
import { fileURLToPath } from "url";

const __dirname = typeof import.meta.dir === "string"
  ? import.meta.dir
  : dirname(fileURLToPath(import.meta.url));
const WASM_DIR = resolve(__dirname, "../wasm");
const HOST_PORTS = [3001, 3002];

// Node.js HTTP server that runs inside each VM.
// VM_ID is injected as a const before this script.
const SERVER_SCRIPT = `
const http = require("http");

const server = http.createServer((req, res) => {
  const url = new URL(req.url, "http://localhost");
  res.setHeader("Content-Type", "application/json");

  if (url.pathname === "/fib") {
    const n = url.searchParams.get("n") || "10";
    try {
      const { execSync } = require("child_process");
      const start = Date.now();
      const result = execSync("fib " + n, { timeout: 5000 }).toString().trim();
      const ms = Date.now() - start;
      res.end(JSON.stringify({ n: parseInt(n), result: parseInt(result), vm: VM_ID, wasm_ms: ms }));
    } catch (e) {
      res.statusCode = 500;
      res.end(JSON.stringify({ error: e.message, vm: VM_ID }));
    }
  } else {
    res.end(JSON.stringify({
      status: "ok",
      vm: VM_ID,
      endpoints: ["/fib?n=N"],
      engine: "Rust WASM fibonacci in Agent OS isolate"
    }));
  }
});

server.listen(0, "0.0.0.0", () => {
  console.log("LISTENING:" + server.address().port);
});
`;

interface VmInstance {
  vm: InstanceType<typeof AgentOs>;
  vmPort: number;
  id: number;
}

async function createVm(id: number): Promise<VmInstance> {
  console.log(`[VM ${id}] Creating...`);
  const vm = await AgentOs.create({
    software: [
      common,
      {
        name: "fib",
        commands: [{ name: "fib", permissionTier: "read-only" as const }],
        get commandDir() {
          return WASM_DIR;
        },
      },
    ],
  });

  // Verify the Rust WASM fib command works
  const testResult = await vm.exec("fib 10");
  console.log(`[VM ${id}] fib 10 = ${testResult.stdout.trim()} (Rust WASM)`);

  // Write and start the Node.js HTTP server (with VM ID injected)
  await vm.writeFile("/tmp/server.js", `const VM_ID = ${id};\n` + SERVER_SCRIPT);

  const portPromise = new Promise<number>((resolve, reject) => {
    const timeout = setTimeout(
      () => reject(new Error(`VM ${id}: server startup timeout`)),
      10000
    );
    vm.spawn("node", ["/tmp/server.js", String(id)], {
      onStdout: (data: Uint8Array) => {
        const text = new TextDecoder().decode(data);
        const match = text.match(/LISTENING:(\d+)/);
        if (match) {
          clearTimeout(timeout);
          resolve(Number(match[1]));
        }
      },
      onStderr: (data: Uint8Array) => {
        const text = new TextDecoder().decode(data);
        if (text.trim()) console.error(`[VM ${id} stderr] ${text.trim()}`);
      },
    });
  });

  const vmPort = await portPromise;
  console.log(`[VM ${id}] HTTP server on port ${vmPort}`);
  return { vm, vmPort, id };
}

// Create both VMs in parallel
console.log("Starting Agent OS demo...\n");
const vms = await Promise.all([createVm(1), createVm(2)]);

// Start proxy servers on stable host ports
import { createServer } from "http";

const servers = vms.map(({ vm, vmPort, id }, i) => {
  const hostPort = HOST_PORTS[i];

  const server = createServer(async (req, res) => {
    try {
      const vmReq = new Request(`http://localhost${req.url}`);
      const response = await vm.fetch(vmPort, vmReq);
      const body = await response.text();
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(body);
    } catch (e: any) {
      res.writeHead(502, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ error: e.message }));
    }
  });

  server.listen(hostPort, () => {
    console.log(`[Host] http://localhost:${hostPort} → VM ${id} (port ${vmPort})`);
  });

  return server;
});

console.log("\n--- Demo running! ---");
console.log("Each request: Bun (host) → Node.js (VM) → Rust WASM fib command (VM)");
console.log("\nTry:");
console.log('  curl "http://localhost:3001/fib?n=10"');
console.log('  curl "http://localhost:3002/fib?n=20"');
console.log('  curl "http://localhost:3001/fib?n=40"');
console.log('  curl "http://localhost:3002/"');
console.log("\nPress Ctrl+C to stop.\n");

process.on("SIGINT", async () => {
  console.log("\nShutting down...");
  for (const server of servers) server.close();
  for (const { vm } of vms) await vm.dispose();
  process.exit(0);
});
