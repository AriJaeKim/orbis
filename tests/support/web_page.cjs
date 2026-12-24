// The dashboard page as one text, with its bundles put back inline.
//
// Most of the dashboard's scripts and styles are files under web/assets/bundles. Tests that
// cut functions or rules out of "the page" read it here, so they do not depend on which
// file, or which part of a bundle, holds the code.
const { readFileSync } = require("node:fs");
const { join } = require("node:path");

const WEB = join(__dirname, "../../web");
const PART = /^(?:\/\/|\/\*)#part ([\w./-]+?)[ \t]*(?:\*\/)?[ \t]*\r?\n/gm;

/** Reads a file under web/. Benchmarks pass their own reader for another revision. */
const readWeb = path => readFileSync(join(WEB, path), "utf8");

/** Text of web/assets/bundles/<name>, with any listed parts joined in order. */
function bundle(name, read = readWeb) {
  const text = read("assets/bundles/" + name);
  const parts = [...text.matchAll(PART)].map(([, part]) => read("assets/bundles/" + part));
  return parts.length ? parts.join("") : text;
}

/** web/index.html exactly as it is on disk. */
const rawPage = () => readWeb("index.html");

/** web/index.html with every bundle inline, including the ones loaded on demand. */
function dashboardPage(read = readWeb) {
  // Tests run page code with web/index.html as the file name, so imports must be relative to it.
  const inlineScript = name => bundle(name, read).replaceAll('import("/assets/', 'import("./assets/');
  const id = attrs => attrs.match(/ id="[^"]+"/)?.[0] ?? "";
  return read("index.html")
    .replace(/<script\b([^>]*) src="\/assets\/bundles\/([^"]+)"><\/script>/g,
      (_, attrs, name) => `<script${id(attrs)}>${inlineScript(name)}</script>`)
    .replace(/<link\b([^>]*) href="\/assets\/bundles\/([^"]+)">/g, (_, attrs, name) => name.endsWith(".css")
      ? `<style${id(attrs)}>${bundle(name, read)}</style>`
      : `<script${id(attrs)}>${inlineScript(name)}</script>`);
}

module.exports = { bundle, dashboardPage, rawPage };
