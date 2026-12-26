import { beforeAll } from "vitest";

// Modals and settings views are lazy chunks. Loading them first keeps synchronous queries valid; the cold
// path is covered in desktopPerf.test.tsx. Imported inside the hook so that each file's mocks apply.
beforeAll(async () => {
  const { preloadDeferred } = await import("./lazyPanels");
  await preloadDeferred();
}, 30_000);
