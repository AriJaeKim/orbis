(function () {
  "use strict";
  var toast = function (m) { try { if (typeof window.showToast === "function") window.showToast(m); } catch (_) {} };
  var $ = function (id) { return document.getElementById(id); };
  var lsGet = function (k, d) { try { var v = localStorage.getItem(k); return v == null ? d : v; } catch (_) { return d; } };
  var lsSet = function (k, v) { try { localStorage.setItem(k, v); } catch (_) {} };

  /* ---------- (1) stacking / hit-test ---------- */
  var lifted = [];
  function unlift() {
    lifted.forEach(function (r) {
      r.n.style.position = r.pos; r.n.style.zIndex = r.z; r.n.removeAttribute("data-fw-tools-lift");
    });
    lifted = [];
  }
  function lift(menu) {
    unlift();
    var n = menu.parentElement;
    while (n && n !== document.body && n !== document.documentElement) {
      lifted.push({ n: n, pos: n.style.position, z: n.style.zIndex });
      if (getComputedStyle(n).position === "static") n.style.position = "relative";
      n.style.zIndex = "300";
      n.setAttribute("data-fw-tools-lift", "");
      n = n.parentElement;
    }
  }
  function watchMenu(menuId, btnId) {
    var menu = $(menuId);
    if (!menu || menu.__fwLiftWired) return;
    menu.__fwLiftWired = true;
    new MutationObserver(function () { if (menu.hidden) unlift(); else lift(menu); })
      .observe(menu, { attributes: true, attributeFilter: ["hidden"] });
    // While open, an outside tap only closes the menu; it must not also hit a chip underneath.
    window.addEventListener("click", function (e) {
      if (menu.hidden) return;
      var btn = $(btnId);
      if (menu.contains(e.target) || (btn && (e.target === btn || btn.contains(e.target)))) return;
      e.preventDefault();
      e.stopPropagation();
      if (btn) btn.click(); else menu.hidden = true;
    }, true);
  }

  /* ---------- (2) segmented toggles ---------- */
  function mkSeg(label, opts, onPick) {
    var row = document.createElement("div");
    row.className = "fw-seg-row";
    var l = document.createElement("div");
    l.className = "fw-seg-label";
    l.textContent = label;
    var seg = document.createElement("div");
    seg.className = "fw-seg";
    seg.setAttribute("role", "group");
    seg.setAttribute("aria-label", label);
    var btns = {};
    opts.forEach(function (o) {
      var b = document.createElement("button");
      b.type = "button";
      b.textContent = o[1];
      b.dataset.val = o[0];
      b.addEventListener("click", function (ev) { ev.preventDefault(); ev.stopPropagation(); onPick(o[0]); });
      btns[o[0]] = b;
      seg.appendChild(b);
    });
    row.append(l, seg);
    row.setActive = function (val) {
      Object.keys(btns).forEach(function (k) {
        var on = k === val;
        btns[k].classList.toggle("is-on", on);
        btns[k].setAttribute("aria-pressed", String(on));
      });
    };
    return row;
  }
  var syncers = [];
  function syncAll() { syncers.forEach(function (f) { try { f(); } catch (_) {} }); }

  function clarifyVal(src) {
    if (src.getAttribute("aria-checked") !== "true") return "off";
    var d = window.FW_CLARIFY_DEPTH && window.FW_CLARIFY_DEPTH.get();
    return d && d.mode === "quick" ? "quick" : "deep";
  }
  function setClarify(src, val) {
    var on = src.getAttribute("aria-checked") === "true";
    if (val === "off") { if (on) src.click(); }
    else {
      if (window.FW_CLARIFY_DEPTH) window.FW_CLARIFY_DEPTH.set(val === "quick" ? "quick" : "comprehensive");
      if (!on) src.click();
    }
    setTimeout(syncAll, 0); setTimeout(syncAll, 120);
  }
  window.__fwSaveBacklogOn = lsGet("fw_save_backlog_v1", "0") === "1";
  function mkClarifySeg(src) {
    var seg = mkSeg("Clarify", [["off", "Off"], ["quick", "Quick"], ["deep", "Deep"]], function (v) { setClarify(src, v); });
    syncers.push(function () { seg.setActive(clarifyVal(src)); });
    new MutationObserver(syncAll).observe(src, { attributes: true, attributeFilter: ["aria-checked"] });
    src.classList.add("fw-seg-src");
    return seg;
  }
  function mkBacklogSeg() {
    var seg = mkSeg("Save to Backlog", [["off", "Off"], ["on", "On"]], function (v) {
      window.__fwSaveBacklogOn = v === "on";
      lsSet("fw_save_backlog_v1", v === "on" ? "1" : "0");
      toast(v === "on" ? "Prompts will be saved to Backlog instead of running" : "Save to Backlog off");
      syncAll();
    });
    syncers.push(function () { seg.setActive(window.__fwSaveBacklogOn ? "on" : "off"); });
    return seg;
  }
  function styleSuggest(btn) { if (btn) btn.classList.add("fw-tools-suggest"); }

  function mountOverview() {
    var menu = $("composerToolsMenu");
    if (!menu || menu.__fwSegMounted) return;
    var clar = $("composerClarifyToggle");
    var sug = $("composerSuggestBtn");
    if (!clar || !sug) return;
    menu.__fwSegMounted = true;
    styleSuggest(sug);
    var sep = document.createElement("div"); sep.className = "fw-tools-sep";
    sug.after(sep);
    var cSeg = mkClarifySeg(clar), bSeg = mkBacklogSeg();
    sep.after(cSeg); cSeg.after(bSeg);
    watchMenu("composerToolsMenu", "composerToolsPillBtn");
    syncAll();
  }
  function mountOrch() {
    var menu = $("orchToolsMenu");
    if (!menu) return;
    watchMenu("orchToolsMenu", "orchToolsPillBtn");
    if (menu.__fwSegMounted) return;
    var clar = $("orchClarify"), sug = $("orchSuggestBtn"), pm = $("orchProjectModeWrap");
    if (!clar || !sug || !pm) return; // wait for the Project/Ad-Hoc block so ordering is stable
    menu.__fwSegMounted = true;
    styleSuggest(sug);
    var sep = document.createElement("div"); sep.className = "fw-tools-sep";
    sug.after(sep);
    var cSeg = mkClarifySeg(clar), bSeg = mkBacklogSeg();
    sep.after(cSeg); cSeg.after(bSeg);
    syncAll();
  }
  function mountAll() { mountOverview(); mountOrch(); }
  [0, 300, 1200, 3000].forEach(function (ms) { setTimeout(mountAll, ms); });
  document.addEventListener("click", function () { setTimeout(function () { mountAll(); syncAll(); }, 60); }, true);

  /* ---------- (3) Mic: Android native voice bridge + live dictation + MediaRecorder -> /v1/transcribe ---------- */
  var SpeechRec = window.SpeechRecognition || window.webkitSpeechRecognition || null;
  var canRecord = !!(navigator.mediaDevices && navigator.mediaDevices.getUserMedia && window.MediaRecorder);
  var NATIVE_VOICE_TIMEOUT_MS = 60000;
  var mic = { rec: null, recorder: null, stream: null, btn: null, target: null, base: "", sep: "", timer: 0, nativeActive: false, nativeTimer: 0 };

  function phoneVoiceBridge() {
    try {
      var b = window.FleetWatchPhone;
      if (b && typeof b.isVoiceInputAvailable === "function" && typeof b.startVoiceInput === "function") {
        return b;
      }
    } catch (_) {}
    return null;
  }
  function clearNativeVoiceState() {
    if (mic.nativeTimer) { clearTimeout(mic.nativeTimer); mic.nativeTimer = 0; }
    mic.nativeActive = false;
  }
  function startNativeVoice(bridge) {
    try {
      if (!bridge.isVoiceInputAvailable()) return false;
      var lang = (navigator.language || "en-US");
      if (!bridge.startVoiceInput(lang)) return false;
      mic.nativeActive = true;
      setVisual("listening");
      toast("Listening…");
      mic.nativeTimer = setTimeout(function () {
        if (mic.nativeActive) {
          clearNativeVoiceState();
          mic.btn = null;
          setVisual("idle");
        }
      }, NATIVE_VOICE_TIMEOUT_MS);
      return true;
    } catch (_) {
      clearNativeVoiceState();
      return false;
    }
  }
  window.addEventListener("fleetwatchvoiceresult", function (ev) {
    var detail = ev && ev.detail && typeof ev.detail === "object" ? ev.detail : null;
    if (!mic.nativeActive) {
      if (detail && detail.ok && typeof detail.text === "string" && detail.text.trim()) {
        toast("Voice result arrived late");
      }
      return;
    }
    clearNativeVoiceState();
    if (detail && detail.ok && typeof detail.text === "string" && detail.text.trim()) {
      putText(detail.text.trim());
      mic.btn = null;
      setVisual("idle");
      toast("Voice transcribed");
      return;
    }
    var err = detail && detail.error ? String(detail.error) : "client_error";
    mic.btn = null;
    setVisual("idle");
    if (err === "cancelled") return;
    if (err === "no_match") { toast("No speech detected"); return; }
    toast("Voice input error: " + err);
  });

  function pickTarget(btn) {
    var full = btn && btn.id === "orchVoiceBtn";
    return full ? ($("orchDraft") || $("composerTextarea")) : ($("composerTextarea") || $("orchDraft"));
  }
  function setVisual(state) { // "idle" | "listening" | "transcribing"
    ["composerVoiceBtn", "orchVoiceBtn"].forEach(function (id) {
      var b = $(id);
      if (!b) return;
      var mine = state !== "idle" && (!mic.btn || mic.btn === b);
      b.classList.toggle("is-listening", mine && state === "listening");
      b.classList.toggle("is-transcribing", mine && state === "transcribing");
      b.setAttribute("aria-pressed", String(mine && state === "listening"));
    });
    var lbl = $("voiceBtnLabel");
    if (lbl) lbl.textContent = state === "listening" ? "Listening…" : state === "transcribing" ? "Transcribing…" : "Voice";
  }
  function putText(text) {
    var t = mic.target;
    if (!t || !text) return;
    t.value = mic.base + mic.sep + text;
    t.dispatchEvent(new Event("input", { bubbles: true }));
  }
  function releaseStream() {
    if (mic.timer) { clearTimeout(mic.timer); mic.timer = 0; }
    if (mic.stream) { try { mic.stream.getTracks().forEach(function (tr) { tr.stop(); }); } catch (_) {} }
    mic.stream = null; mic.recorder = null;
  }
  function stopMic() {
    if (mic.rec) { try { mic.rec.stop(); } catch (_) {} mic.rec = null; }
    if (mic.recorder && mic.recorder.state !== "inactive") { try { mic.recorder.stop(); } catch (_) {} return; }
    releaseStream(); mic.btn = null; setVisual("idle");
  }
  function insecureHelp(target) {
    toast("Mic needs a secure (HTTPS) connection — open Fleet Watch via your Tailscale HTTPS address, or use your keyboard's mic key.");
    if (target) { try { target.focus(); } catch (_) {} }
  }
  function blobToDataUrl(blob) {
    return new Promise(function (resolve, reject) {
      var r = new FileReader();
      r.onload = function () { resolve(String(r.result || "")); };
      r.onerror = function () { reject(new Error("read failed")); };
      r.readAsDataURL(blob);
    });
  }
  async function transcribeBlob(blob) {
    setVisual("transcribing");
    try {
      var dataUrl = await blobToDataUrl(blob);
      var v1Routes = (await import("./assets/generated/v1-routes.js")).V1_ROUTES;
      var resp = await fetch(v1Routes.postTranscribe, {
        method: "POST", credentials: "same-origin",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ data_url: dataUrl })
      });
      var body = null;
      try { body = await resp.json(); } catch (_) {}
      if (resp.ok && body && typeof body.text === "string") {
        if (body.text) { putText(body.text); toast("Voice transcribed"); }
        else toast("No speech detected");
      } else if (resp.status === 503 && body && body.error === "transcribe_backend_unconfigured") {
        toast("No speech-to-text backend is configured on the daemon (set FW_TRANSCRIBE_CMD). Use keyboard dictation for now.");
      } else if (resp.status === 401) {
        toast("Session expired — reload the page and try the mic again");
      } else {
        toast("Transcription failed" + (body && body.error ? " (" + body.error + ")" : " (HTTP " + resp.status + ")"));
      }
    } catch (err) {
      toast("Transcription failed: " + (err && err.message ? err.message : "network error"));
    } finally {
      mic.btn = null; setVisual("idle");
    }
  }
  async function startRecorder() {
    try {
      var stream = await navigator.mediaDevices.getUserMedia({ audio: true });
      mic.stream = stream;
      var types = ["audio/webm;codecs=opus", "audio/webm", "audio/mp4", "audio/ogg;codecs=opus"];
      var mime = "";
      for (var i = 0; i < types.length; i++) {
        if (MediaRecorder.isTypeSupported && MediaRecorder.isTypeSupported(types[i])) { mime = types[i]; break; }
      }
      var chunks = [];
      var rec = mime ? new MediaRecorder(stream, { mimeType: mime }) : new MediaRecorder(stream);
      rec.ondataavailable = function (e) { if (e.data && e.data.size) chunks.push(e.data); };
      rec.onstop = function () {
        var type = rec.mimeType || mime || "audio/webm";
        releaseStream();
        var blob = new Blob(chunks, { type: type });
        if (!blob.size) { mic.btn = null; setVisual("idle"); toast("No audio captured"); return; }
        if (blob.size > 12 * 1024 * 1024) { mic.btn = null; setVisual("idle"); toast("Recording too long — keep it under a couple of minutes"); return; }
        transcribeBlob(blob);
      };
      mic.recorder = rec;
      rec.start();
      setVisual("listening");
      toast("Recording… tap mic to stop");
      mic.timer = setTimeout(function () { if (mic.recorder) stopMic(); }, 120000);
    } catch (err) {
      releaseStream(); mic.btn = null; setVisual("idle");
      var denied = err && (err.name === "NotAllowedError" || err.name === "SecurityError");
      toast(denied ? "Microphone permission blocked — allow mic for this site" : "Could not start microphone: " + (err && err.message ? err.message : "unavailable"));
    }
  }
  function startDictation(onFallback) {
    try {
      var rec = new SpeechRec();
      rec.continuous = false; rec.interimResults = true;
      rec.lang = navigator.language || "en-US";
      var finalChunk = "", gotAny = false;
      rec.onstart = function () { setVisual("listening"); toast("Listening… tap mic to stop"); };
      rec.onresult = function (ev) {
        var interim = "";
        for (var i = ev.resultIndex; i < ev.results.length; i++) {
          var piece = (ev.results[i][0] && ev.results[i][0].transcript) || "";
          if (ev.results[i].isFinal) finalChunk += piece; else interim += piece;
        }
        var combined = (finalChunk + interim).trim();
        if (combined) { gotAny = true; putText(combined); }
      };
      rec.onerror = function (ev) {
        var err = ev && ev.error ? String(ev.error) : "error";
        mic.rec = null;
        if (err === "aborted" || err === "no-speech") { mic.btn = null; setVisual("idle"); if (err === "no-speech") toast("No speech detected"); return; }
        if (err === "not-allowed") { mic.btn = null; setVisual("idle"); toast("Microphone permission blocked — allow mic for this site"); return; }
        if (onFallback && !gotAny) { onFallback(err); return; }
        mic.btn = null; setVisual("idle"); toast("Mic error: " + err);
      };
      rec.onend = function () { if (mic.rec === rec) { mic.rec = null; mic.btn = null; setVisual("idle"); } };
      mic.rec = rec;
      rec.start();
    } catch (err) {
      mic.rec = null;
      if (onFallback) onFallback(String(err && err.message || err)); else { mic.btn = null; setVisual("idle"); toast("Could not start microphone"); }
    }
  }
  function onMic(btn) {
    if (mic.nativeActive) {
      return;
    }
    if (mic.rec || mic.recorder || (mic.btn && btn.classList.contains("is-transcribing"))) {
      if (!btn.classList.contains("is-transcribing")) { stopMic(); toast("Voice input stopped"); }
      return;
    }
    var target = pickTarget(btn);
    if (!target) return;
    mic.btn = btn; mic.target = target; mic.base = target.value || "";
    mic.sep = mic.base && !/\s$/.test(mic.base) ? " " : "";
    var nativeBridge = phoneVoiceBridge();
    if (nativeBridge && startNativeVoice(nativeBridge)) {
      return;
    }
    var secure = window.isSecureContext !== false;
    if (!secure) { mic.btn = null; insecureHelp(target); return; }
    var fallback = canRecord ? function () { startRecorder(); } : null;
    if (SpeechRec) startDictation(fallback);
    else if (canRecord) startRecorder();
    else { mic.btn = null; toast("Voice input isn't supported in this browser — use your keyboard's mic key"); try { target.focus(); } catch (_) {} }
  }
  // window-level capture runs before the older document-level mic handlers and replaces them
  window.addEventListener("click", function (e) {
    var b = e.target && e.target.closest ? e.target.closest("#composerVoiceBtn, #orchVoiceBtn") : null;
    if (!b) return;
    e.preventDefault(); e.stopImmediatePropagation();
    onMic(b);
  }, true);
})();
