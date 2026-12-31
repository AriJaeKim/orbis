import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import "./styles/antiSlopTokens.css";
import { App } from "./App";
import { installChunkLoadRecovery } from "./chunkLoadRecovery";
import "./styles.css";
import "./styles/perf.css";
import "./components/glass-theme/applySavedInterfaceStyle";

installChunkLoadRecovery();

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
