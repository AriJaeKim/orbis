
(() => {
  const pane = document.getElementById("sideChat");
  const toggle = document.getElementById("sideToggle");
  const queue = window.__fwSteerQueue;
  if (!pane || !toggle || !queue) return;
  const form = pane.querySelector("form");
  const input = form.querySelector("textarea");
  const auto = form.querySelector("input");
  const list = pane.querySelector("[role=log]");
  const prefix = "fw_side_chat_v1:";
  const threads = new Map();
  let active;
  function read(name) {
    try { return JSON.parse(localStorage.getItem(prefix + name)); } catch { return null; }
  }
  function save(name, value) {
    try { localStorage.setItem(prefix + name, JSON.stringify(value)); }
    catch { pane.querySelector("[role=alert]").textContent = "Storage unavailable. Changes are temporary."; }
  }
  function thread(key) {
    if (!threads.has(key)) {
      const data = read("thread:" + key);
      const notes = Array.isArray(data?.notes) ? data.notes.filter(n =>
        typeof n?.text === "string" && typeof n.id === "string") : [];
      for (const n of notes) {
        if (n.state === "Running" || n.state === "Sending") {
          n.state = n.action === "Steer" ? "Delivery unknown · check thread" : "Failed";
        }
      }
      threads.set(key, { notes, draft: typeof data?.draft === "string" ? data.draft : "" });
    }
    return threads.get(key);
  }
  function sync() {
    const key = queue.currentKey();
    if (key === active) return;
    active = key;
    input.value = thread(key).draft;
    auto.checked = false;
    form.querySelector("button").textContent = "Add note";
    render();
  }
  function update(key, id, state) {
    const data = thread(key);
    const note = data.notes.find(n => n.id === id);
    if (!note) return;
    note.state = state;
    save("thread:" + key, data);
    if (key === active) render();
  }
  async function deliver(key, note, action) {
    if (key !== queue.currentKey()) return sync();
    note.action = action;
    if (!note.requestId) {
      const cleanId = String(note.id || "").replace(/[^a-zA-Z0-9_-]/g, "").slice(0, 48);
      note.requestId = "side_" + (cleanId || Date.now().toString(36));
    }
    let awaitingReceipt = false;
    update(key, note.id, "Sending");
    try {
      if (action === "Queue") {
        if (!queue.addFollowUp(key, note.text, { sideId: note.id })) throw Error();
        update(key, note.id, "Queued");
        return;
      }
      const turn = window.__fwWorkingTurns ? window.__fwWorkingTurns.get(key) : window.__fwWorkingTurn;
      const sameTurn = queue.isRunHere() && (!turn?.threadId || turn.threadId === key);
      const legacy = !window.__fwWorkingTurns && !turn && window.__fwOrchRunningThreadId === key;
      const prompt = sameTurn && (turn?.promptId || (legacy && window.__fwActivePromptId));
      if (!prompt && !window.__fwActiveChatThreadId) throw Error();
      note.steerPromptId = prompt || "";
      save("thread:" + key, thread(key));
      awaitingReceipt = true;
      queue.rememberSteer?.(prompt, key, note.requestId);
      const target = prompt ? { prompt_id: prompt } : { thread_id: key };
      const response = await fetch("/v1/prompt/steer", {
        method: "POST", credentials: "same-origin",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ ...target, message: note.text, requestId: note.requestId })
      });
      const data = await response.json().catch(() => null);
      if (!response.ok || data?.ok !== true) {
        awaitingReceipt = !(data?.ok === false || [400, 403, 404, 409, 413, 422, 429].includes(response.status) ||
          (response.status === 503 && data?.error?.code === "steer_store_unavailable"));
        throw Error();
      }
      if (!queue.matchesReceipt(data, prompt || key, note.requestId)) throw Error();
      const id = data.steer.id;
      // A turn-end drain may already have moved this note back into the queue.
      if (note.state !== "Sending") return note.steerId === id;
      note.steerId = id;
      if (prompt && turn?.promptId === prompt && turn.acceptedSteers?.has(id)) {
        update(key, note.id, "Steered");
        queue.trackSteer(prompt, key, id);
      } else if (data.delivery === "next_turn") {
        if (prompt) queue.addLateSteer(prompt, key, note.text, id, note.id, note.requestId);
        update(key, note.id, "Queued");
      } else {
        // Queue admission and provider acknowledgement are separate events.
        update(key, note.id, "Sent");
        if (prompt && turn?.promptId === prompt) {
          const accepted = () => {
            if (note.steerId === id && note.state === "Sent") update(key, note.id, "Steered");
          };
          if (turn.acceptedSteers?.has(id)) accepted();
          else (turn.steerLabels ??= new Map()).set(id, accepted);
        }
        if (prompt) queue.trackSteer(prompt, key, id);
      }
      return true;
    } catch {
      if (note.state === "Sending") {
        update(key, note.id, awaitingReceipt ? "Delivery unknown · check thread" : "Failed");
        if (note.steerPromptId) queue.trackSteer(note.steerPromptId, key, note.requestId);
      }
      return false;
    }
  }
  function render() {
    const key = active;
    list.replaceChildren();
    for (const note of thread(key).notes) {
      const row = document.createElement("article");
      const body = document.createElement("p");
      body.textContent = note.text;
      const actions = document.createElement("nav");
      const chip = document.createElement("span");
      chip.textContent = chip.dataset.state = note.state;
      actions.append(chip);
      for (const label of note.state === "Failed" ? ["Retry", "Queue", "Steer"] : ["Queue", "Steer"]) {
        const button = document.createElement("button");
        button.type = "button";
        button.textContent = label;
        button.disabled = !["Draft", "Failed"].includes(note.state);
        button.onclick = () => deliver(key, note, label === "Retry" ? note.action : label);
        actions.append(button);
      }
      row.append(body, actions);
      list.append(row);
    }
  }
  function open(show) {
    pane.hidden = !show;
    toggle.setAttribute("aria-expanded", String(show));
    save("open", show);
    if (show) sync();
  }
  toggle.onclick = () => { open(pane.hidden); if (!pane.hidden) input.focus(); };
  pane.querySelector("header button").onclick = () => { open(false); toggle.focus(); };
  pane.onkeydown = event => {
    if (event.key === "Escape" && !event.defaultPrevented) {
      event.preventDefault();
      pane.querySelector("header button").click();
    }
  };
  input.oninput = () => {
    thread(active).draft = input.value;
    save("thread:" + active, thread(active));
  };
  auto.onchange = () => { form.querySelector("button").textContent = auto.checked ? "Queue" : "Add note"; };
  form.onsubmit = event => {
    event.preventDefault();
    if (active !== queue.currentKey()) return sync();
    const text = input.value.trim();
    if (!text) return;
    thread(active).draft = input.value = "";
    const note = addNote(text);
    if (auto.checked) deliver(active, note, "Queue");
    list.scrollTop = list.scrollHeight;
    input.focus();
  };
  function addNote(text, key = active) {
    const note = { text, id: Date.now().toString(36) + Math.random().toString(36).slice(2) };
    thread(key).notes.push(note);
    update(key, note.id, "Draft");
    return note;
  }
  window.__fwSideChat = { sync, update, routeNote(threadId, text, opts) {
    if (!text.trim()) return false;
    // Background notes are saved for a thread that is not on screen (Stay in the console).
    if (opts?.background === true && threadId && threadId !== queue.currentKey()) {
      addNote(text, threadId);
      return true;
    }
    if (threadId !== queue.currentKey()) return false;
    open(true);
    addNote(text);
    list.scrollTop = list.scrollHeight;
    return true;
  }, recover(key, steerId, requestId, promptId) {
    const note = thread(key).notes.find(n => n.steerId === steerId ||
      (requestId && n.requestId === requestId && n.steerPromptId === promptId));
    if (note) {
      note.steerId = steerId;
      update(key, note.id, "Queued");
    }
    return note?.id;
  }, steer(key, id) {
    const note = thread(key).notes.find(n => n.id === id);
    if (note && note.state !== "Sending") return deliver(key, note, "Steer");
  }};
  sync();
  open(read("open") === true);
})();
