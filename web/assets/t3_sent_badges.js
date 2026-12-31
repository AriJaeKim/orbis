// Shows each message sent to the open T3 thread at once, with how T3 delivered it.
// The badge moves onto T3's own row when history returns the message.
(function () {
  "use strict";
  const MAX_SENT = 20;
  const CLASS = "fw-t3-sent";
  const isUser = m => m?.role === "user";

  function add(chat, message) {
    const messages = chat.messages || [];
    const entry = { message, label: "Sending…", after: messages.at(-1)?.message_id, count: messages.length };
    chat.sent = [...(chat.sent || []), entry].slice(-MAX_SENT);
    return entry;
  }
  function remove(chat, entry) {
    chat.sent = (chat.sent || []).filter(e => e !== entry);
  }
  function arrivedSince(entry, messages) {
    if (!entry.after) return messages.slice(entry.count);
    // A missing anchor means the history restarted at a newer page.
    return messages.slice(messages.findIndex(m => m.message_id === entry.after) + 1);
  }
  function matches(entry, m) {
    const text = String(m.content ?? "");
    // Every text includes "". A send with only attachments matches only such a row.
    if (!entry.message) return !text.trim() && m.attachments?.length > 0;
    return text.includes(entry.message) || Boolean(m.truncated && text && entry.message.startsWith(text));
  }
  function badge(label) {
    const el = document.createElement("div");
    el.className = CLASS + " fw-steer-status";
    el.dataset.t3Sent = "badge";
    el.textContent = label;
    return el;
  }
  function paint(chat, stream) {
    if (!stream) return;
    stream.querySelectorAll("." + CLASS).forEach(el => el.remove());
    if (!chat.sent?.length) return;
    const messages = chat.messages || [];
    const claimed = new Set();
    for (const entry of chat.sent) {
      const owner = arrivedSince(entry, messages).find(m => isUser(m) && !claimed.has(m) && matches(entry, m));
      if (owner) {
        claimed.add(owner);
        const row = [...stream.querySelectorAll('.orch-entry[data-kind="user"]')]
          .find(el => owner.message_id && el.dataset.replyId === String(owner.message_id));
        row?.appendChild(badge(entry.label));
        continue;
      }
      const row = window.__fwCreateChatEntry?.(stream, "user", "You", entry.message || "Attachment", {}, {});
      if (!row) continue;
      row.className += " " + CLASS;
      row.appendChild(badge(entry.label));
      stream.appendChild(row);
    }
  }
  window.fwT3Sent = { add, remove, paint };
})();
