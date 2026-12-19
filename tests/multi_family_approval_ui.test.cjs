const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const html = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");

function makeEl(initial = {}) {
  const listeners = {};
  const classes = new Set();
  return {
    checked: false,
    disabled: false,
    value: "2",
    open: false,
    textContent: "",
    classList: {
      add(c) { classes.add(c); },
      remove(...cs) { cs.forEach((c) => classes.delete(c)); },
      has(c) { return classes.has(c); }
    },
    addEventListener(type, fn) { listeners[type] = fn; },
    async fire(type) {
      if (listeners[type]) await listeners[type]({ preventDefault() {} });
    },
    ...initial
  };
}


function mountGrants(initial, saveResponse) {
  const els = Object.fromEntries(["", "Form", "Content", "Badge", "Status", "Save", "Reset", "Load"]
    .map(s => ["fwStandingGrants" + s, makeEl()]));
  const start = html.indexOf("  function bindStandingGrants()");
  const end = html.indexOf("  function bindMultiFamilyApproval()", start);
  assert.ok(start >= 0 && end > start);
  const writes = [];
  vm.runInNewContext(html.slice(start, end) + "\nbindStandingGrants();", {
    document: { getElementById: id => els[id] },
    apiJsonLive: async () => ({ ok: true, data: initial }),
    putSettings: async (path, data) => {
      writes.push([path, JSON.parse(JSON.stringify(data))]);
      return saveResponse;
    },
    setStatus: (el, msg) => { el.textContent = msg; }
  });
  return { els, writes };
}

test("an older grants edit keeps its draft after a conflict and cannot overwrite the newer value", async () => {
  const sha256 = "a".repeat(64);
  const { els, writes } = mountGrants({ status: "verified", content: "old", sha256 }, { ok: false, status: 409 });
  await els.fwStandingGrantsLoad.fire("click");
  els.fwStandingGrantsContent.value = "my draft";
  await els.fwStandingGrantsContent.fire("input");
  await els.fwStandingGrantsForm.fire("submit");
  assert.deepEqual(writes, [["/v1/grants", { content: "my draft", expected_sha256: sha256 }]]);
  assert.equal(els.fwStandingGrantsContent.value, "my draft");
  assert.match(els.fwStandingGrantsStatus.textContent, /reload/i);
  await els.fwStandingGrantsContent.fire("input");
  await els.fwStandingGrantsForm.fire("submit");
  assert.equal(els.fwStandingGrantsSave.disabled, true);
  assert.equal(writes.length, 1);
  await els.fwStandingGrantsLoad.fire("click");
  await els.fwStandingGrantsContent.fire("input");
  assert.equal(els.fwStandingGrantsSave.disabled, false);
});

test("grants creation checks absence, replacement stays available and verified edits need a revision", async () => {
  for (const status of ["uninitialized", "tampered", "verified"]) {
    const { els, writes } = mountGrants({ status, content: "" }, { ok: false, status: 413 });
    await els.fwStandingGrantsLoad.fire("click");
    els.fwStandingGrantsContent.value = "draft";
    await els.fwStandingGrantsContent.fire("input");
    await els.fwStandingGrantsForm.fire("submit");
    if (status === "verified") {
      assert.equal(writes.length, 0);
      assert.equal(els.fwStandingGrantsSave.disabled, true);
    } else {
      const data = status === "uninitialized" ? { content: "draft", expected_sha256: null } : { content: "draft" };
      assert.deepEqual(writes, [["/v1/grants", data]]);
      assert.match(els.fwStandingGrantsStatus.textContent, /64 KiB/);
    }
  }
});

function mountBinding(fetchImpl) {
  const panel = makeEl({ open: false });
  const card = makeEl();
  const toggle = makeEl({ checked: false });
  const adversarialToggle = makeEl({ checked: true });
  const minSelect = makeEl({ value: "2", disabled: true });
  const status = makeEl();
  const elements = {
    fwStandingGrants: panel,
    fwMultiFamilyApprovalCard: card,
    fwMultiFamilyApprovalToggle: toggle,
    fwAdversarialReviewToggle: adversarialToggle,
    fwMultiFamilyApprovalMin: minSelect,
    fwMultiFamilyApprovalStatus: status
  };
  const setStatus = (el, msg, tone) => {
    if (!el) return;
    el.textContent = msg;
    el.classList.remove("is-ok", "is-warn", "is-err");
    if (tone) el.classList.add(tone);
  };
  const fnStart = html.indexOf("  function bindMultiFamilyApproval()");
  const fnEnd = html.indexOf("  bindVectorCatalog();", fnStart);
  assert.ok(fnStart >= 0 && fnEnd > fnStart, "bindMultiFamilyApproval should exist in web/index.html");
  const snippet = html.slice(fnStart, fnEnd) + "\nbindMultiFamilyApproval();";
  const ctx = vm.createContext({
    document: { getElementById: (id) => elements[id] || null },
    window: {},
    fetch: fetchImpl,
    setStatus
  });
  vm.runInContext(snippet, ctx);
  return { panel, card, toggle, adversarialToggle, minSelect, status };
}

test("Standing Grants panel includes opt-in multi-family adversarial approval controls without hardcoded colors", () => {
  const start = html.indexOf('id="fwStandingGrants"');
  const end = html.indexOf("</details>", start);
  assert.ok(start >= 0 && end > start);
  const section = html.slice(start, end);
  assert.match(section, /id="fwMultiFamilyApprovalCard"/);
  assert.match(section, /id="fwMultiFamilyApprovalToggle"/);
  assert.match(section, /id="fwAdversarialReviewToggle"/);
  assert.match(section, /Adversarial reviewing/);
  assert.match(section, /Auto-approve on multi-family adversarial sign-off/);
  assert.match(section, /id="fwMultiFamilyApprovalMin"[^>]*disabled/);
  assert.match(section, /<option value="2">2 families<\/option>/);
  assert.match(section, /<option value="3">3 families<\/option>/);
  assert.match(section, /<option value="4">4 families<\/option>/);
  assert.match(section, /<option value="5">5 families<\/option>/);
  assert.match(section, /id="fwMultiFamilyApprovalStatus"[^>]*role="status"/);
  assert.match(section, /id="fwStandingGrantsContent"/);

  const cardStart = section.indexOf('id="fwMultiFamilyApprovalCard"');
  const cardEnd = section.indexOf('for="fwStandingGrantsContent"', cardStart);
  const cardHtml = section.slice(cardStart, cardEnd);
  assert.doesNotMatch(cardHtml, /#[0-9a-fA-F]{3,8}\b|rgba?\(/, "card must use only theme CSS variables");
});

test("multi-family approval hydrates from GET /v1/toggles and persists PATCH payload", async () => {
  const calls = [];
  let reply = {
    ok: true,
    status: 200,
    json: async () => ({
      toggles: {
        multi_family_approval: {
          enabled: false,
          min_distinct_families: 2,
          require_adversarial: true,
          require_flaws_fixed: true
        }
      }
    })
  };
  const { toggle, adversarialToggle, minSelect, status } = mountBinding(async (url, opts) => {
    calls.push([url, opts]);
    return reply;
  });
  await new Promise((r) => setImmediate(r));
  assert.equal(calls.length, 1);
  assert.equal(calls[0][0], "/v1/toggles");
  assert.equal(toggle.checked, false);
  assert.equal(minSelect.disabled, true);
  assert.equal(minSelect.value, "2");

  // Enable and set to 3 families.
  reply = {
    ok: true,
    status: 200,
    json: async () => ({
      toggles: {
        multi_family_approval: {
          enabled: true,
          min_distinct_families: 2,
          require_adversarial: true,
          require_flaws_fixed: true
        }
      }
    })
  };
  toggle.checked = true;
  await toggle.fire("change");
  assert.equal(calls[1][0], "/v1/toggles");
  assert.equal(calls[1][1].method, "PATCH");
  assert.deepEqual(JSON.parse(calls[1][1].body), {
    multi_family_approval: {
      enabled: true,
      min_distinct_families: 2,
      require_adversarial: true,
      require_flaws_fixed: true
    }
  });
  assert.equal(toggle.checked, true);
  assert.equal(minSelect.disabled, false);
  assert.match(status.textContent, /Enabled \(min 2 families, adversarial review\)/);

  reply = {
    ok: true,
    status: 200,
    json: async () => ({
      toggles: {
        multi_family_approval: {
          enabled: true,
          min_distinct_families: 3,
          require_adversarial: true,
          require_flaws_fixed: true
        }
      }
    })
  };
  minSelect.value = "3";
  await minSelect.fire("change");
  assert.deepEqual(JSON.parse(calls[2][1].body), {
    multi_family_approval: {
      enabled: true,
      min_distinct_families: 3,
      require_adversarial: true,
      require_flaws_fixed: true
    }
  });
  assert.equal(minSelect.value, "3");
  assert.match(status.textContent, /Enabled \(min 3 families, adversarial review\)/);

  // Toggle adversarial reviewing off and verify PATCH payload.
  reply = {
    ok: true,
    status: 200,
    json: async () => ({
      toggles: {
        multi_family_approval: {
          enabled: true,
          min_distinct_families: 3,
          require_adversarial: false,
          require_flaws_fixed: true
        }
      }
    })
  };
  adversarialToggle.checked = false;
  await adversarialToggle.fire("change");
  assert.deepEqual(JSON.parse(calls[3][1].body), {
    multi_family_approval: {
      enabled: true,
      min_distinct_families: 3,
      require_adversarial: false,
      require_flaws_fixed: true
    }
  });
  assert.equal(adversarialToggle.checked, false);
  assert.match(status.textContent, /Enabled \(min 3 families, standard review\)/);
});

test("older daemon missing multi_family_approval or returning 400 shows honest error and rolls back", async () => {
  let reply = {
    ok: true,
    status: 200,
    json: async () => ({ toggles: { auto_clear: false } })
  };
  const { toggle, minSelect, status } = mountBinding(async () => reply);
  await new Promise((r) => setImmediate(r));
  assert.match(status.textContent, /does not support multi-family approval/i);
  assert.equal(status.classList.has("is-warn"), true);

  reply = { ok: false, status: 400, json: async () => ({ error: { code: "invalid_request" } }) };
  toggle.checked = true;
  await toggle.fire("change");
  assert.equal(toggle.checked, false);
  assert.equal(minSelect.disabled, true);
  assert.match(status.textContent, /rejected multi-family approval/i);
  assert.equal(status.classList.has("is-err"), true);
});
