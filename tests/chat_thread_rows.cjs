const { readFileSync } = require("node:fs");
const { join } = require("node:path");

module.exports = (html) => {
  const start = html.indexOf("function createChatEntry(");
  const end = html.indexOf("function addEntry(", start);
  if (start < 0 || end < 0) throw Error("Missing chat row builder");
  return readFileSync(join(__dirname, "../web/assets/thread_transcript.js"), "utf8") +
    "\nwindow.fwThreadTranscript = globalThis.fwThreadTranscript;\n" +
    html.slice(start, end);
};
