"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const file = path.join(__dirname, "../web/assets/bundles/t3-markdown-renderer.js");
const source = fs.readFileSync(file, "utf8").replace(/\r\n/g, "\n");
const between = (start, end) => {
  const from = source.indexOf(start), to = source.indexOf(end, from);
  assert.ok(from >= 0 && to > from, start);
  return source.slice(from, to);
};
const window = { __fwIsSafeMediaUrl: url => url.startsWith("https://") };
const render = vm.runInNewContext(
  between("  function escHtml(s) {", "\n  // The string renderer") +
  between("  function renderInline(raw) {", "\n  function renderVisualCardHtml(") + ";renderInline", { window });
const link = (href, label) =>
  `<a class="fw-md-link" href="${href}" target="_blank" rel="noopener noreferrer">${label}</a>`;

test("asterisks in a link URL stay in the URL", () => {
  for (const url of ["https://e.com/*a*/b", "https://e.com/**a**/b", "https://e.com/*", "https://e.com/a*b*c?q=**"]) {
    assert.equal(render(`[x](${url})`), link(url, "x"));
  }
  assert.equal(render("[a](https://e.com/*) and [b](https://e.com/*)"),
    `${link("https://e.com/*", "a")} and ${link("https://e.com/*", "b")}`);
  assert.equal(render("[f](file:///tmp/*a*.txt)"),
    '<span class="fw-md-file-chip" title="file:///tmp/*a*.txt">f</span>');
});

test("a link label keeps its own emphasis and code", () => {
  assert.equal(render("[*x* and **y**](https://e.com/*a*)"),
    link("https://e.com/*a*", "<em>x</em> and <strong>y</strong>"));
  assert.equal(render("[`*c*`](https://e.com)"), link("https://e.com", '<code class="fw-md-code">*c*</code>'));
});

test("asterisks in an image URL or its alt text never become markup", () => {
  assert.equal(render("![a *b* **c**](https://e.com/*i*.png)"),
    '<fw-local-image data-path="https://e.com/*i*.png">a *b* **c**</fw-local-image>');
  assert.equal(render("![a *b*](data:image/png;base64,AAAA)"),
    '<span class="fw-md-media"><img class="fw-md-img" src="data:image/png;base64,AAAA" alt="a *b*" loading="lazy" referrerpolicy="no-referrer"></span>');
  assert.equal(render("![*b*](http://unsafe.test/*)"), "[image: *b*]");
});

test("ordinary emphasis still works, also around links and code", () => {
  assert.equal(render("*a* **b** c"), "<em>a</em> <strong>b</strong> c");
  assert.equal(render("2 * 3"), "2 * 3");
  assert.equal(render("**see [x](https://e.com/*a*)**"), `<strong>see ${link("https://e.com/*a*", "x")}</strong>`);
  assert.equal(render("*run `a*b`*"), '<em>run <code class="fw-md-code">a*b</code></em>');
});

test("input cannot forge a token or leak HTML", () => {
  assert.equal(render("\u0000T0\u0000 `a`"), 'T0 <code class="fw-md-code">a</code>');
  assert.equal(render('[<b>](https://e.com/"onclick=*x*)'), link("https://e.com/&quot;onclick=*x*", "&lt;b&gt;"));
});

// Every tag must be well formed: no markup, quote or token inside an attribute value.
const attributes = html => {
  assert.doesNotMatch(html, /\u0000/);
  const found = [];
  let i = 0;
  while (i < html.length) {
    const ch = html[i];
    if (ch !== "<") {
      assert.ok(ch !== ">" && ch !== '"', html);
      i += 1;
      continue;
    }
    const end = html.indexOf(">", i + 1);
    assert.notEqual(end, -1, html);
    const inside = html.slice(i + 1, end);
    assert.ok(!inside.includes("<"), html);
    let pos = inside.startsWith("/") ? 1 : 0;
    const tagMatch = /^[a-z][a-z0-9-]*/.exec(inside.slice(pos));
    assert.ok(tagMatch, html);
    pos += tagMatch[0].length;
    while (pos < inside.length) {
      assert.equal(inside[pos], " ", html);
      pos += 1;
      const nameMatch = /^[a-z0-9-]+/.exec(inside.slice(pos));
      assert.ok(nameMatch, html);
      found.push(nameMatch[0]);
      pos += nameMatch[0].length;
      if (inside[pos] === "=") {
        assert.equal(inside[pos + 1], '"', html);
        const closeQuote = inside.indexOf('"', pos + 2);
        assert.notEqual(closeQuote, -1, html);
        pos = closeQuote + 1;
      }
    }
    i = end + 1;
  }
  return found;
};
const code = text => `<code class="fw-md-code">${text}</code>`;
const image = alt => `<span class="fw-md-media"><img class="fw-md-img" src="data:image/png;base64,AAAA" alt="${alt}" loading="lazy" referrerpolicy="no-referrer"></span>`;

test("an image inside a link target cannot inject an attribute", () => {
  const input = "[text](https://x![b](C:/a/onmouseover=alert(1)//.png))";
  assert.equal(render(input), "[text](https://x[image: b]//.png))");
  assert.doesNotMatch(render(input), /onmouseover=/);
  // The path stays inside one quoted attribute when the host does render private images.
  window.fwThreadMedia = { canRender: url => url.startsWith("C:/") };
  try {
    for (const text of [input, "[text](https://x![b](C:/a/onmouseover=alert`1`//.png))",
      "[text](https://x![b](C:/a/onmouseover=...//.png))", "[text](file://x![b](C:/a/onmouseover=1//.png))"]) {
      const html = render(text);
      assert.doesNotMatch(html, /<a |fw-md-file-chip/);
      assert.ok(!attributes(html).includes("onmouseover"), html);
    }
  } finally {
    delete window.fwThreadMedia;
  }
});

test("an image inside a link target leaves no broken anchor", () => {
  const html = render("[x](https://example.org/![z](data:image/png;base64,AAAA))");
  assert.equal(html, `[x](https://example.org/${image("z")})`);
  attributes(html);
});

test("code never expands inside an href, title, source or alt", () => {
  assert.equal(render("[x](https://e.com/`a`)"), `[x](https://e.com/${code("a")})`);
  assert.equal(render("[x](file:///`a`)"), `[x](file:///${code("a")})`);
  assert.equal(render("![x](https://e.com/`a`.png)"), `![x](https://e.com/${code("a")}.png)`);
  assert.equal(render("![`a`](data:image/png;base64,AAAA)"), image("a"));
  assert.equal(render("![`\" onerror=x`](data:image/png;base64,AAAA)"), image("&quot; onerror=x"));
});

test("an image in a link label still renders", () => {
  const html = render("[![`z`](data:image/png;base64,AAAA) *y*](https://e.com)");
  assert.equal(html, link("https://e.com", `${image("z")} <em>y</em>`));
  attributes(html);
});
