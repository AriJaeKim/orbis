/* Waivers for the write security scan hook. */
(function (host) {
  "use strict";
  const {mount, el, button, request} = host.FWOperatorPanel;

  /** Hash the pasted code in the browser, so the code itself is never sent. */
  async function lineDigest(text) {
    const digest = await host.crypto.subtle.digest("SHA-256", new TextEncoder().encode(text));
    return Array.from(new Uint8Array(digest), byte => byte.toString(16).padStart(2, "0")).join("");
  }
  function field(form, labelText, name, tag = "input") {
    const label = el("label", labelText), input = el(tag, null, "tool-select");
    input.name = name;
    input.required = true;
    label.append(input);
    form.append(label);
    return input;
  }

  mount("writeScanPanel", async (content, run) => {
    const { V1_ROUTES } = await import("./generated/v1-routes.js");
    const summary = el("p"), rows = el("ul"), form = el("form");
    content.append(
      el("p", "The write_security_scan hook checks code an agent is about to write. Install it with `fleet-watch hooks " +
        "install --module write_security_scan`, then enable it under Hooks. It warns by default. " +
        "For unsafe_install_command, paste the entire command including continuation lines. Other rules use one exact line."),
      summary, rows, form);
    const rule = field(form, "Rule", "rule_id", "select");
    const path = field(form, "Full file path", "path");
    const line = field(form, "Written line number from the warning", "line");
    line.type = "number";
    line.min = "1";
    const code = field(form, "Exact line or command (hashed in this browser, never sent)", "code", "textarea");
    code.rows = 3;
    const reason = field(form, "Reason", "reason");
    const advice = el("p", null, "setting-desc");
    form.append(advice, el("button", "Add waiver", "tool-btn"));
    let current = [], rules = [];

    const save = async waivers => render(await request(V1_ROUTES.putHooksWriteScan, "PUT", {waivers}));
    const showAdvice = () => { advice.textContent = rules.find(r => r.id === rule.value)?.advice || ""; };
    function render(data) {
      if (!Array.isArray(data.waivers) || !Array.isArray(data.rules)) throw new Error("Invalid write scan state");
      current = data.waivers;
      if (!rules.length) {
        rules = data.rules;
        rule.replaceChildren(...rules.map(r => {
          const option = el("option", r.id);
          option.value = r.id;
          return option;
        }));
        showAdvice();
      }
      summary.textContent = current.length + " of " + data.max_waivers + " waivers used";
      rows.replaceChildren(...current.map(waiver => {
        const row = el("li", [waiver.rule_id, waiver.path + " line " + waiver.line, waiver.reason].join(" · "));
        row.append(button("Remove", () => run(async () => {
          await save(current.filter(other => other !== waiver));
          return "Waiver removed";
        })));
        return row;
      }));
    }
    rule.addEventListener("change", showAdvice);
    form.addEventListener("submit", event => {
      event.preventDefault();
      run(async () => {
        if (!host.crypto?.subtle) throw new Error("Open Orbis on localhost or HTTPS to add a waiver.");
        const waiver = {rule_id: rule.value, path: path.value.trim(), line: Number(line.value),
          line_sha256: await lineDigest(code.value), reason: reason.value.trim()};
        await save([...current, waiver]);
        code.value = reason.value = "";
        return "Waiver added";
      });
    });
    return async () => render(await request(V1_ROUTES.getHooksWriteScan));
  });
})(window);
