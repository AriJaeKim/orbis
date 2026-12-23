import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import "./styles/antiSlopTokens.css";
import { App } from "./App";
import { installChunkLoadRecovery } from "./chunkLoadRecovery";
import { MemoryPressureBanner } from "./components/MemoryPressureBanner";
import "./styles.css";
import "./styles/perf.css";

installChunkLoadRecovery();

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <App />
    <MemoryPressureBanner />
  </StrictMode>,
);
