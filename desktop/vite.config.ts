import { defineConfig, type Plugin, type Rollup } from "vite";
import react from "@vitejs/plugin-react";

// The port tauri.conf.json's devUrl names; strict so a busy port fails instead of drifting.
const DEV_PORT = 1420;
/// Ceiling for the entry JS chunk, in bytes of minified output.
const ENTRY_BUDGET_BYTES = 120 * 1024;
/// Startup app code is packed into chunks of at most this many characters of unminified source.
const EAGER_CHUNK_SOURCE_CHARS = 110 * 1024;

type ModuleNode = { code: string | null; importedIds: readonly string[]; isEntry: boolean };

/**
 * Names a chunk for everything the entry imports statically. Modules are packed in execution order
 * (Tarjan emits a dependency before its importers) and import cycles stay together, so a chunk only imports
 * from earlier chunks: no initialization cycle, and the CSS cascade keeps its order.
 */
function planEagerChunks(ids: Iterable<string>, node: (id: string) => ModuleNode | null): Map<string, string> {
  const plan = new Map<string, string>();
  const order = new Map<string, number>();
  const low = new Map<string, number>();
  const stack: string[] = [];
  const onStack = new Set<string>();
  const keepInEntry = new Set<string>();
  const isVendor = (id: string) => id.startsWith("\0") || /[\\/]node_modules[\\/]/.test(id);
  let slice = 0;
  let sliceChars = 0;
  const visit = (id: string) => {
    order.set(id, order.size);
    low.set(id, order.get(id)!);
    stack.push(id);
    onStack.add(id);
    for (const next of node(id)?.importedIds ?? []) {
      if (!order.has(next)) {
        visit(next);
        low.set(id, Math.min(low.get(id)!, low.get(next)!));
      } else if (onStack.has(next)) {
        low.set(id, Math.min(low.get(id)!, order.get(next)!));
      }
    }
    if (low.get(id) !== order.get(id)) return;
    const group = stack.splice(stack.indexOf(id));
    group.forEach((member) => onStack.delete(member));
    const own = group.filter((member) => !isVendor(member) && !keepInEntry.has(member) && !node(member)?.isEntry);
    group.filter(isVendor).forEach((member) => plan.set(member, "vendor"));
    const chars = own.reduce((sum, member) => sum + (node(member)?.code?.length ?? 0), 0);
    if (sliceChars > 0 && sliceChars + chars > EAGER_CHUNK_SOURCE_CHARS) {
      slice += 1;
      sliceChars = 0;
    }
    sliceChars += chars;
    own.forEach((member) => plan.set(member, `startup-${slice}`));
  };
  const entries = [...ids].filter((id) => node(id)?.isEntry);
  // The bootstrap module the HTML names stays in the entry chunk.
  entries.forEach((entry) => node(entry)?.importedIds.forEach((id) => keepInEntry.add(id)));
  entries.forEach((entry) => { if (!order.has(entry)) visit(entry); });
  return plan;
}

function manualChunks(): Rollup.GetManualChunk {
  let plan: Map<string, string> | undefined;
  return (id, meta) => (plan ??= planEagerChunks(meta.getModuleIds(), meta.getModuleInfo)).get(id);
}

/// Fails the build when the entry chunk outgrows its budget.
function entryBudget(): Plugin {
  return {
    name: "fw-entry-budget",
    apply: "build",
    generateBundle(_options, bundle) {
      for (const output of Object.values(bundle)) {
        if (output.type !== "chunk" || !output.isEntry) continue;
        const bytes = new TextEncoder().encode(output.code).length;
        if (bytes > ENTRY_BUDGET_BYTES) {
          this.error(`Entry chunk ${output.fileName} is ${bytes} bytes; the budget is ${ENTRY_BUDGET_BYTES}.`);
        }
      }
    },
  };
}

export default defineConfig({
  plugins: [react(), entryBudget()],
  clearScreen: false,
  server: { host: "localhost", port: DEV_PORT, strictPort: true, watch: { ignored: ["**/src-tauri/**"] } },
  build: {
    target: ["es2021", "safari14"],
    outDir: "dist",
    emptyOutDir: true,
    rollupOptions: { output: { manualChunks: manualChunks() } },
  },
  test: { environment: "node", include: ["src/**/*.test.{ts,tsx}"], setupFiles: ["./src/testPreload.ts"] },
});
