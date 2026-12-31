
              (function initAddProviderBasicAdv() {
                const basicBtn = document.getElementById("settingsAddProvModeBasic");
                const advBtn = document.getElementById("settingsAddProvModeAdv");
                const basicPane = document.getElementById("settingsAddProvBasicPane");
                const advPane = document.getElementById("settingsAddProvAdvPane");
                const copyPromptBtn = document.getElementById("settingsAddProvCopyPromptBtn");
                const copyScriptBtn = document.getElementById("settingsAddProvCopyScriptBtn");
                const jsonBox = document.getElementById("settingsAddProvJson");
                if (!basicBtn || !advBtn || !basicPane || !advPane) return;
                function setMode(mode) {
                  const isAdv = mode === "adv";
                  basicPane.hidden = isAdv;
                  basicPane.style.display = isAdv ? "none" : "flex";
                  advPane.hidden = !isAdv;
                  basicBtn.classList.toggle("is-accent", !isAdv);
                  advBtn.classList.toggle("is-accent", isAdv);
                  basicBtn.setAttribute("aria-selected", String(!isAdv));
                  advBtn.setAttribute("aria-selected", String(isAdv));
                }
                basicBtn.addEventListener("click", () => setMode("basic"));
                advBtn.addEventListener("click", () => setMode("adv"));
                if (copyPromptBtn) {
                  copyPromptBtn.addEventListener("click", async () => {
                    const name = (document.getElementById("settingsAddProvName")?.value || "this provider").trim();
                    const promptText =
                      "Return ONLY a valid JSON object (schema_version: 1, no secrets or API keys) describing all capabilities for " + name + ":\n" +
                      '{\n' +
                      '  "schema_version": 1,\n' +
                      '  "provider": { "provider_id": "<slug>", "display_name": "' + name.replace(/"/g, "'") +
                        '", "tier": "cloud|local|colab|custom", "auth_kind": "api_key_env|bearer|oauth|none", "billing_tier": "free|pro|enterprise|local" },\n' +
                      '  "models": [{ "model_id": "<id>", "aliases": [], "family": "<family>", "context_window_tokens": 128000, ' +
                        '"max_output_tokens": 16384, "supports_system_prompt": true, "reasoning": { "supports_thinking": true, ' +
                        '"effort_levels": ["low","medium","high"], "default_thinking_enabled": false }, ' +
                        '"tooling": { "supports_tools": true, "supports_parallel_tools": true, "supports_mcp": false, "supports_json_schema": true, "supports_streaming_sse": true }, ' +
                        '"multimodal": { "vision": true, "audio_in": false, "audio_out": false, "video": false, "pdf": true } }],\n' +
                      '  "concurrency": { "max_concurrent_tasks": 1, "supports_queueing": false, "rate_limit_headers": [] },\n' +
                      '  "health": { "health_endpoint": "/v1/models", "typical_ttft_ms": 800, "probe_timeout_ms": 5000 }\n' +
                      '}';
                    try {
                      await navigator.clipboard.writeText(promptText);
                      if (typeof showToast === "function") showToast("Discovery prompt copied for " + name);
                    } catch (_) {
                      if (typeof showToast === "function") showToast("Clipboard blocked — select & copy manually");
                    }
                  });
                }
                if (copyScriptBtn) {
                  copyScriptBtn.addEventListener("click", async () => {
                    const name = (document.getElementById("settingsAddProvName")?.value || "custom-provider").trim();
                    const slug = name.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "") || "custom-provider";
                    const scriptText = 'fleet-watch doctor --json; Write-Output "Register provider: ' + slug + ' via http://127.0.0.1:8787/v1/providers"';
                    try {
                      await navigator.clipboard.writeText(scriptText);
                      if (typeof showToast === "function") showToast("Setup script copied for " + slug);
                    } catch (_) {
                      if (typeof showToast === "function") showToast("Clipboard blocked — select & copy manually");
                    }
                  });
                }
                if (jsonBox) {
                  jsonBox.addEventListener("input", () => {
                    const raw = jsonBox.value.trim();
                    if (!raw.startsWith("{")) return;
                    try {
                      const obj = JSON.parse(raw);
                      if (obj.provider && obj.provider.display_name) {
                        const n = document.getElementById("settingsAddProvName");
                        if (n && !n.value.trim()) n.value = String(obj.provider.display_name).slice(0, 40);
                      }
                      if (Array.isArray(obj.models) && obj.models[0] && obj.models[0].model_id) {
                        const m = document.getElementById("settingsAddProvModel");
                        if (m) m.value = String(obj.models[0].model_id).slice(0, 80);
                      }
                      if (obj.concurrency && typeof obj.concurrency.max_concurrent_tasks === "number") {
                        const s = document.getElementById("settingsAddProvSlots");
                        if (s) s.value = String(Math.max(1, Math.min(32, obj.concurrency.max_concurrent_tasks)));
                      }
                      if (obj.health && obj.health.health_endpoint) {
                        const r = document.getElementById("settingsAddProvRemaining");
                        if (r) r.value = String(obj.health.health_endpoint).slice(0, 64);
                      }
                      if (typeof showToast === "function") showToast("Parsed capability JSON into Advanced fields");
                    } catch (_) {}
                  });
                }
              })();
