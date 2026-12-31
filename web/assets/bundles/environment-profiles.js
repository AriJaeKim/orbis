
(() => {
  const STORAGE_KEY = "orbis.environmentProfiles.v1";
  const MAX_PROFILES = 64;
  const LIMITS = { profileName: 64, baseUrl: 2048, tag: 32, notes: 1000 };
  const POLL_MS = 30000;
  const TIMEOUT_MS = 8000;
  const NEW = -1;
  function badgeLabel(value) {
    const tag = typeof value === "string" ? value.trim().toUpperCase() : "";
    if (!/^[A-Z0-9][A-Z0-9._-]*$/.test(tag) || tag.length > LIMITS.tag) return "UNKNOWN";
    if (tag === "PRODUCTION") return "PROD";
    return tag === "DEVELOPMENT" ? "DEV" : tag;
  }
  function validate(raw, legacy = false) {
    const profile = {};
    for (const [key, limit] of Object.entries(LIMITS)) {
      const value = raw?.[key];
      if (typeof value !== "string" || value.length > limit || (key !== "notes" && !value.trim())) {
        throw Error("Check the " + key + " field.");
      }
      profile[key] = value.trim();
    }
    if (badgeLabel(profile.tag) === "UNKNOWN") throw Error("Use a tag like staging or test-2.");
    profile.baseUrl = serverOrigin(profile.baseUrl, legacy);
    return profile;
  }
  function loadProfiles(storage) {
    const rows = JSON.parse(storage.getItem(STORAGE_KEY) ?? "[]");
    if (!Array.isArray(rows) || rows.length > MAX_PROFILES) throw Error("Invalid profile list.");
    // Keep old HTTP rows editable without allowing them to open or be saved again.
    return rows.map(row => validate(row, true));
  }
  function saveProfiles(storage, rows, index, raw) {
    const next = rows.slice();
    if (index === NEW && raw) next.push(validate(raw));
    else if (!Number.isInteger(index) || !rows[index]) throw Error("Choose a profile.");
    else if (raw) next[index] = validate(raw);
    else next.splice(index, 1);
    if (next.length > MAX_PROFILES) throw Error("Profile limit reached.");
    const names = next.map(row => row.profileName.toLowerCase());
    if (new Set(names).size !== names.length) throw Error("Choose a unique profile name.");
    storage.setItem(STORAGE_KEY, JSON.stringify(next));
    return next;
  }
  if (typeof document === "undefined") {
    module.exports = { validate, badgeLabel, loadProfiles, saveProfiles, NEW };
    return;
  }
  const badge = document.getElementById("environmentBadge");
  const dialog = document.getElementById("environmentEditor");
  const form = dialog.querySelector("form");
  const list = form.querySelector("#envList");
  const message = form.querySelector("output");
  const remove = form.querySelector("#envDelete");
  const open = form.querySelector("#envSwitch");
  const current = form.querySelector("#envCurrent");
  let rows = [];
  for (const [key, limit] of Object.entries(LIMITS)) form.elements[key].maxLength = limit;
  async function refresh() {
    let label = "UNKNOWN";
    try {
      const res = await fetch("/v1/health", { cache:"no-store", signal:AbortSignal.timeout(TIMEOUT_MS) });
      if (res.ok) {
        const health = await res.json(), build = document.getElementById("settingsBuildName");
        label = badgeLabel(health.environment);
        if (build && typeof health.version === "string" && /^v?\d+\.\d+\.\d+[-+.\w]*$/.test(health.version)) build.textContent = "Orbis v" + health.version.replace(/^v/, "");
      }
    } catch { /* An unreachable daemon has no verified environment. */ }
    badge.textContent = badge.dataset.env = label;
    badge.title = "Environment profiles (" + label + ")";
    current.textContent = label + " · " + location.origin;
  }
  refresh();
  fwVisibleInterval(() => { if (!document.hidden) refresh(); }, POLL_MS, 60000);
  function select(index) {
    list.replaceChildren(...rows.map((row, i) => new Option(row.profileName + " · " + row.tag, i)), new Option("+ New profile", NEW));
    list.value = String(index);
    remove.disabled = open.disabled = index === NEW;
    const row = rows[index] || {};
    for (const key of Object.keys(LIMITS)) form.elements[key].value = row[key] || "";
    message.textContent = "";
  }
  badge.onclick = () => {
    dialog.showModal();
    try {
      rows = loadProfiles(localStorage);
      select(rows.findIndex(row => row.baseUrl === location.origin));
      if (Number(list.value) === NEW) {
        form.elements.baseUrl.value = location.origin;
        if (badge.dataset.env && badge.dataset.env !== "UNKNOWN") form.elements.tag.value = badge.dataset.env;
      }
    } catch {
      select(NEW);
      message.textContent = "Unable to load saved profiles. Check browser storage.";
    }
  };
  form.querySelector("#envClose").onclick = () => dialog.close();
  list.onchange = () => select(Number(list.value));
  form.elements.baseUrl.oninput = () => { open.disabled = true; };
  function readForm() { return validate(Object.fromEntries(new FormData(form))); }
  function persist(deleting) {
    try {
      const index = Number(list.value);
      const row = deleting ? null : readForm();
      const stored = loadProfiles(localStorage);
      if (JSON.stringify(stored) !== JSON.stringify(rows)) throw Error("Profiles changed. Reopen the editor.");
      rows = saveProfiles(localStorage, rows, index, row);
      select(deleting ? NEW : index === NEW ? rows.length - 1 : index);
      message.textContent = deleting ? "Profile deleted." : "Profile saved.";
    } catch (error) { message.textContent = error.message; }
  }
  form.onsubmit = event => { event.preventDefault(); persist(false); };
  remove.onclick = () => { if (confirm("Delete this saved profile?")) persist(true); };
  open.onclick = () => {
    try { openServerOrigin(rows[Number(list.value)]?.baseUrl); }
    catch (error) { message.textContent = error.message; }
  };
})();
