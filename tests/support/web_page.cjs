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

const PART_HTML = /^<!--#part (partials\/[\w.-]+\.html)-->\r?\n/gm;

/** web/index.html alone: the shell that lists the page partials. */
const rawShell = (read = readWeb) => read("index.html");

/** The page as the daemon serves it before bundles: the shell with its partials joined. */
const rawPage = (read = readWeb) => rawShell(read).replace(PART_HTML, (_, part) => read(part));

// Follow the same local cascade as the browser. Imports precede each entry's rules.
function stylesheetImports(path, read = readWeb) {
  return [...read(path).matchAll(/^@import url\("\/(assets\/(?:styles|bundles)\/[\w.-]+\.css)"\);/gm)].map(m => m[1]);
}

/** Text of one stylesheet the page loads, by its path under web/. Throws if the page does not load it. */
function pageStylesheet(path, read = readWeb) {
  const loaded = [...rawPage(read).matchAll(/<link\b[^>]*rel="stylesheet"[^>]*href="\/?(assets\/[^"]+)"[^>]*>/g)]
    .flatMap(([, entry]) => [...(entry.startsWith("assets/styles/") ? stylesheetImports(entry, read) : []), entry]);
  if (!loaded.includes(path)) throw new Error("the page does not load " + path);
  return path.startsWith("assets/bundles/") ? bundle(path.slice("assets/bundles/".length), read) : read(path);
}

/** web/index.html with every bundle inline, including the ones loaded on demand. */
function dashboardPage(read = readWeb) {
  // Tests run page code with web/index.html as the file name, so imports must be relative to it.
  const inlineScript = name => bundle(name, read).replaceAll('import("/assets/', 'import("./assets/');
  const id = attrs => attrs.match(/ id="[^"]+"/)?.[0] ?? "";
  // Model the activated dashboard. Its boot script uses the same cockpit parts
  // in a separate scope, so keep that deferred entry external in this view.
  return rawPage(read)
    .replace(/<template data-fw-runtime>([\s\S]*?)<\/template>/g, "$1")
    .replace(/<link\b[^>]*rel="stylesheet"[^>]*href="\/?(assets\/styles\/[^"]+)"[^>]*>/g,
      (link, path) => stylesheetImports(path, read).map(dep => dep.startsWith("assets/bundles/")
        ? '<style>' + bundle(dep.slice("assets/bundles/".length), read) + '</style>'
        : '<link rel="stylesheet" href="' + dep + '">').join("") + link)
    .replace(/<script\b([^>]*) src="\/assets\/bundles\/([^"]+)"><\/script>/g,
      (tag, attrs, name) => attrs.includes("defer") ? tag : `<script${id(attrs)}>${inlineScript(name)}</script>`)
    .replace(/<link\b([^>]*) href="\/assets\/bundles\/([^"]+)">/g, (_, attrs, name) => name.endsWith(".css")
      ? `<style${id(attrs)}>${bundle(name, read)}</style>`
      : `<script${id(attrs)}>${inlineScript(name)}</script>`);
}

// Scan the assembled dashboard without changing offsets in non-ASCII script text.
function scriptBlocks(html) {
  const tags = html.replace(/[A-Z]/g, c => c.toLowerCase());
  const blocks = [];
  let pos = 0;
  while ((pos = tags.indexOf("<script", pos)) !== -1) {
    pos += 7;
    if (!/[\s/>]/.test(tags[pos])) continue;
    const open = tags.indexOf(">", pos);
    if (open < 0) break;
    const close = tags.indexOf("</script>", open + 1);
    if (close < 0) break;
    blocks.push([html.slice(pos, open), html.slice(open + 1, close)]);
    pos = close + 9;
  }
  return blocks;
}

module.exports = { stylesheetImports, bundle, pageStylesheet, dashboardPage, rawPage, rawShell, scriptBlocks };
