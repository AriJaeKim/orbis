(function () {
  const MOUNT_ID = "fwFleetMeshMount";
  const DETAILS_ID = "settingsTailscaleDetails";
  const ENDPOINT_FLEET_PEERS = "/v1/fleet/peers";
  const ENDPOINT_TAILSCALE_STATUS = "/v1/tailscale/status";
  const ENDPOINT_TOGGLES = "/v1/toggles";

  const FETCH_TIMEOUT_MS = 5000;
  const POLL_INTERVAL_MS = 30000;
  const HTTP_UNAUTHORIZED = 401;
  const HTTP_FORBIDDEN = 403;
  const HTTP_NOT_FOUND = 404;

  const CGNAT_FIRST_OCTET = 100;
  const CGNAT_MIN_SECOND_OCTET = 64;
  const CGNAT_MAX_SECOND_OCTET = 127;
  const IPV4_OCTET_COUNT = 4;

  const CAPABILITIES = [
    { key: "local_llms", label: "Local LLMs" },
    { key: "rag", label: "RAG" },
    { key: "skills", label: "Skills" },
    { key: "services", label: "Services" },
    { key: "schedules", label: "Schedules" },
    { key: "updates", label: "Updates" }
  ];

  const LOCAL_LLM_BACKENDS = [
    { key: "ollama", label: "ollama" },
    { key: "bonsai", label: "bonsai" },
    { key: "llama_server", label: "llama_server" }
  ];

  const state = {
    loading: false,
    saving: false,
    fallbackMode: false,
    error: null,
    peers: [],
    confirmed: false,
    generation: 0,
    sharing: createDefaultSharing()
  };

  function createDefaultSharing() {
    return {
      local_llms: true,
      rag: true,
      skills: true,
      services: true,
      schedules: true,
      updates: true,
      peers: {}
    };
  }

  function buildFetchInit(method, bodyObj) {
    const init = {
      method: method || "GET",
      cache: "no-store",
      credentials: "same-origin"
    };
    if (bodyObj !== undefined) {
      init.headers = { "Content-Type": "application/json" };
      init.body = JSON.stringify(bodyObj);
    }
    if (typeof AbortSignal !== "undefined" && typeof AbortSignal.timeout === "function") {
      init.signal = AbortSignal.timeout(FETCH_TIMEOUT_MS);
    }
    return init;
  }

  function notifyToast(msg) {
    if (typeof window.showToast === "function") {
      window.showToast(msg);
    }
  }

  function isCgnatIpv4(ip) {
    if (typeof ip !== "string") return false;
    const parts = ip.trim().split(".");
    if (parts.length !== IPV4_OCTET_COUNT) return false;
    const o1 = Number(parts[0]);
    const o2 = Number(parts[1]);
    return Number.isInteger(o1)
      && Number.isInteger(o2)
      && o1 === CGNAT_FIRST_OCTET
      && o2 >= CGNAT_MIN_SECOND_OCTET
      && o2 <= CGNAT_MAX_SECOND_OCTET;
  }

  function extractCgnatIp(peer) {
    if (!peer || typeof peer !== "object") return "";
    if (typeof peer.cgnat_ip === "string" && isCgnatIpv4(peer.cgnat_ip)) {
      return peer.cgnat_ip;
    }
    const candidates = [];
    if (typeof peer.ip === "string") candidates.push(peer.ip);
    if (Array.isArray(peer.tailscale_ips)) candidates.push(...peer.tailscale_ips);
    if (Array.isArray(peer.ips)) candidates.push(...peer.ips);
    if (Array.isArray(peer.addrs)) candidates.push(...peer.addrs);
    for (let i = 0; i < candidates.length; i++) {
      if (isCgnatIpv4(candidates[i])) return candidates[i];
    }
    return "";
  }

  function normalizePeerKey(peer) {
    if (!peer || typeof peer !== "object") return "";
    const raw = peer.peer_key || peer.dns_name || peer.host || peer.node_id || "";
    return String(raw).trim().replace(/\.$/, "").toLowerCase();
  }

  function normalizeSharing(rawToggles) {
    const next = createDefaultSharing();
    if (!rawToggles || rawToggles.ok === false) throw Error("Sharing unavailable");
    rawToggles = rawToggles.toggles || rawToggles;
    if (!CAPABILITIES.every(cap => typeof rawToggles.fleet_sharing?.[cap.key] === "boolean")) throw Error("Sharing unavailable");
    const fs = (rawToggles.fleet_sharing && typeof rawToggles.fleet_sharing === "object")
      ? rawToggles.fleet_sharing
      : null;
    if (fs) {
      CAPABILITIES.forEach((cap) => {
        if (typeof fs[cap.key] === "boolean") {
          next[cap.key] = fs[cap.key];
        }
      });
      if (fs.peers && typeof fs.peers === "object") {
        Object.keys(fs.peers).forEach((k) => {
          const entry = fs.peers[k];
          if (!entry || typeof entry !== "object") return;
          const clean = {};
          CAPABILITIES.forEach((cap) => {
            if (typeof entry[cap.key] === "boolean") {
              clean[cap.key] = entry[cap.key];
            }
          });
          if (Object.keys(clean).length > 0) {
            next.peers[k] = clean;
          }
        });
      }
    } else if (typeof rawToggles.share_tailscale_local_llms === "boolean") {
      next.local_llms = rawToggles.share_tailscale_local_llms;
    }
    return next;
  }

  function extractLocalLlmBadges(peer) {
    const badges = [];
    const llms = peer && peer.local_llms;
    if (!llms) return badges;

    if (Array.isArray(llms)) {
      llms.forEach((entry) => {
        if (typeof entry === "string") {
          badges.push({ label: entry, available: true });
        } else if (entry && typeof entry === "object") {
          const name = entry.name || entry.backend || entry.id;
          if (name) {
            const avail = entry.available !== false && entry.healthy !== false;
            const detail = typeof entry.port === "number" ? (name + ":" + entry.port) : String(name);
            badges.push({ label: detail, available: avail });
          }
        }
      });
      return badges;
    }

    if (typeof llms === "object") {
      LOCAL_LLM_BACKENDS.forEach((b) => {
        const val = llms[b.key];
        if (val === undefined || val === null) return;
        if (typeof val === "boolean") {
          if (val) badges.push({ label: b.label, available: true });
          return;
        }
        if (typeof val === "object") {
          const avail = val.available === true || val.healthy === true || val.running === true;
          if (!avail && val.available === false) return;
          const count = Array.isArray(val.models) ? val.models.length : 0;
          const suffix = count > 0 ? (" (" + count + ")") : "";
          badges.push({ label: b.label + suffix, available: avail });
        }
      });
    }
    return badges;
  }

  function getPeerOverride(peerKey, capKey) {
    const map = state.sharing.peers && state.sharing.peers[peerKey];
    if (!map || typeof map !== "object") return undefined;
    return typeof map[capKey] === "boolean" ? map[capKey] : undefined;
  }

  function countEnabledDefaults() {
    let on = 0;
    CAPABILITIES.forEach((cap) => {
      if (state.sharing[cap.key]) on += 1;
    });
    return on;
  }

  function countPeerOverrides() {
    let total = 0;
    const peers = state.sharing.peers || {};
    Object.keys(peers).forEach((pk) => {
      const entry = peers[pk];
      if (!entry || typeof entry !== "object") return;
      CAPABILITIES.forEach((cap) => {
        if (typeof entry[cap.key] === "boolean") total += 1;
      });
    });
    return total;
  }

  function cloneSharing(src) {
    const copy = createDefaultSharing();
    CAPABILITIES.forEach((cap) => {
      copy[cap.key] = Boolean(src[cap.key]);
    });
    Object.keys(src.peers || {}).forEach((pk) => {
      copy.peers[pk] = Object.assign({}, src.peers[pk]);
    });
    return copy;
  }

  async function patchSharing(patchObj, optimisticUpdater) {
    if (state.saving || !state.confirmed) return;
    ++state.generation;
    state.loading = false;
    const prev = cloneSharing(state.sharing);
    optimisticUpdater(state.sharing);
    state.saving = true;
    render();

    try {
      const res = await fetch(ENDPOINT_TOGGLES, buildFetchInit("PATCH", patchObj));
      if (!res.ok) {
        let errMsg = "HTTP " + res.status;
        if (res.status === HTTP_UNAUTHORIZED) errMsg = "Auth required";
        if (res.status === HTTP_FORBIDDEN) errMsg = "Blocked by loopback-only write guard";
        throw new Error(errMsg);
      }
      const data = await res.json();
      state.sharing = normalizeSharing(data);
      state.error = null;
      notifyToast("Fleet Mesh Sharing updated");
    } catch (err) {
      state.sharing = prev;
      const msg = err && err.message ? err.message : "Failed to update Fleet Mesh Sharing";
      state.error = msg;
      notifyToast("Update failed: " + msg);
    } finally {
      state.saving = false;
      render();
    }
  }

  function toggleGlobalCapability(capKey) {
    const nextVal = !state.sharing[capKey];
    const fleetPatch = {};
    fleetPatch[capKey] = nextVal;
    const payload = { fleet_sharing: fleetPatch };
    if (capKey === "local_llms") {
      payload.share_tailscale_local_llms = nextVal;
    }
    patchSharing(payload, (draft) => {
      draft[capKey] = nextVal;
    });
  }

  function togglePeerCapability(peerKey, capKey) {
    if (!peerKey) return;
    const existing = getPeerOverride(peerKey, capKey);
    const currentEffective = typeof existing === "boolean" ? existing : Boolean(state.sharing[capKey]);
    const nextVal = !currentEffective;
    const peerPatch = {};
    peerPatch[capKey] = nextVal;
    const peersPatch = {};
    peersPatch[peerKey] = peerPatch;
    patchSharing({ fleet_sharing: { peers: peersPatch } }, (draft) => {
      if (!draft.peers[peerKey]) draft.peers[peerKey] = {};
      draft.peers[peerKey][capKey] = nextVal;
    });
  }

  function resetPeerCapability(peerKey, capKey) {
    if (!peerKey) return;
    const peerPatch = {};
    peerPatch[capKey] = null;
    const peersPatch = {};
    peersPatch[peerKey] = peerPatch;
    patchSharing({ fleet_sharing: { peers: peersPatch } }, (draft) => {
      if (draft.peers[peerKey]) {
        delete draft.peers[peerKey][capKey];
        if (Object.keys(draft.peers[peerKey]).length === 0) {
          delete draft.peers[peerKey];
        }
      }
    });
  }

  function buildFallbackPeersFromStatus(statusData) {
    if (!statusData || typeof statusData !== "object") return [];
    if (Array.isArray(statusData.peers) && statusData.peers.length > 0) {
      return statusData.peers;
    }
    if (statusData.self_host || statusData.self_dns_name) {
      return [{
        host: statusData.self_host || "local-host",
        dns_name: statusData.self_dns_name || "",
        online: statusData.available === true,
        is_self: true,
        os: statusData.self_os || "",
        cgnat_ip: statusData.self_ip || ""
      }];
    }
    return [];
  }

  async function refreshMesh(background = false) {
    if (state.loading || state.saving) return;
    const generation = ++state.generation;
    const snapshot = () => JSON.stringify([state.peers, state.sharing, state.fallbackMode, state.confirmed, state.error]);
    const before = background === true ? snapshot() : null;
    state.loading = true;
    if (before === null) render();
    async function read(response) {
      if (!response.ok) throw Error(response.status === HTTP_UNAUTHORIZED ? "Auth required" : "HTTP " + response.status);
      const data = await response.json();
      if (!data || data.ok === false) throw Error("Unavailable");
      return data;
    }
    try {
      const res = await fetch(ENDPOINT_FLEET_PEERS, buildFetchInit("GET"));
      const fallback = res.status === HTTP_NOT_FOUND;
      const data = fallback ? await read(await fetch(ENDPOINT_TAILSCALE_STATUS, buildFetchInit("GET"))) : await read(res);
      const peers = fallback ? buildFallbackPeersFromStatus(data) : data.peers;
      if (!Array.isArray(peers)) throw Error("Peers unavailable");
      const sharing = normalizeSharing(data.fleet_sharing ? data : await read(await fetch(ENDPOINT_TOGGLES, buildFetchInit("GET"))));
      if (generation !== state.generation) return;
      Object.assign(state, { peers, sharing, fallbackMode: fallback, confirmed: true, error: null });
    } catch (err) {
      if (generation !== state.generation) return;
      state.confirmed = false;
      state.error = err.message || "Unavailable";
    } finally {
      if (generation === state.generation) {
        state.loading = false;
        if (before !== snapshot()) render();
      }
    }
  }

  function createToggleSwitch(checked, ariaLabel, onClick) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "hw-toggle";
    btn.setAttribute("role", "switch");
    btn.setAttribute("aria-checked", String(Boolean(checked)));
    btn.setAttribute("aria-label", ariaLabel);
    btn.disabled = state.saving;
    btn.addEventListener("click", onClick);
    return btn;
  }

