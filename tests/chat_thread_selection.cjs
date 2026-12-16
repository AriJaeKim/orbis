// Standalone VM tests load only part of the drawer. Run its real selection logic
// with a minimal button. chats_drawer_init covers the full DOM and events.
module.exports = function chatThreadSelection(html) {
  const start = html.indexOf("function setActiveChatThread(");
  const end = html.indexOf("mainConsoleBtn.addEventListener(", start);
  if (start < 0 || end <= start) throw Error("Missing chat selection handler");
  return `const mainConsoleBtn = { classList: { toggle() {} }, setAttribute() {}, removeAttribute() {} };
    ${html.slice(start, end)}`;
};
