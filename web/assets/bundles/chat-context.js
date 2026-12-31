
          window.chatContext = (() => {
            const WARM = 70, ALERT = 85, FULL = 100, THOUSAND = 1000;
            const count = value => Number.isSafeInteger(value) && value >= 0 ? value : null;
            const compact = n => n < THOUSAND ? String(n) : Number((n / THOUSAND).toFixed(1)) + "k";
            let prompt;
            function render(record = {}, reset = false) {
              const pill = document.getElementById("chatContext");
              if (!pill) return;
              const usage = record.turn_meter ?? record.last_token_usage ?? record.usage ?? record;
              const used = count(usage.context_tokens_used ?? usage.context_tokens ?? record.context_tokens ?? usage.input_tokens);
              const limit = count(usage.context_tokens_limit ?? usage.context_window ?? usage.max_context_tokens ??
                record.context_window ?? record.max_context_tokens ?? record.model_context_window) || null;
              if (!reset && used == null && limit == null) return;
              const pct = used != null && limit ? used * FULL / limit : null;
              const percent = pct == null ? "" : " · " + (pct > 0 && pct < 1 ? "<1" : Math.floor(pct)) + "%";
              pill.textContent = used == null ? "Ctx —" : "Ctx " + compact(used) + " / " + (limit ? compact(limit) : "—") + percent;
              pill.dataset.tone = pct >= ALERT ? "alert" : pct >= WARM ? "warm" : "normal";
              pill.style.setProperty("--fill", pct == null ? "0%" : Math.min(FULL, pct) + "%");
              const lines = ["Context Window", pill.textContent];
              for (const [label, value] of [
                ["Input tokens", usage.input_tokens ?? usage.session_input_tokens],
                ["Cached read tokens", usage.cached_input_tokens ?? usage.cache_read_input_tokens ?? usage.cached_tokens ?? usage.session_cached_tokens],
                ["Output tokens", usage.output_tokens ?? usage.session_output_tokens],
                ["Model context limit", limit]
              ]) {
                if (count(value) != null) lines.push(label + ": " + value.toLocaleString("en-US"));
              }
              const detail = lines.join("\n");
              pill.setAttribute("aria-label", detail);
              pill.onclick = () => window.showToast?.(detail.replaceAll("\n", " · "));
              pill.onfocus = pill.onclick;
              pill.title = detail;
            }
            return {
              select(thread = {}) { prompt = null; render(thread, true); },
              begin(id) { prompt = id; render({}, true); },
              update(id, record) { if (prompt && id === prompt) render(record); },
              finish(id, data) { if (id === prompt) { render(data); prompt = null; } },
              refresh(thread) { if (!prompt && thread) render(thread); }
            };
          })();
