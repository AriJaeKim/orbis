import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";
import { dashboardPage } from "./support/web_page.cjs";

const html = dashboardPage();
const waveCss = readFileSync(new URL("../web/assets/styles/wave-abc-logo-a.css", import.meta.url), "utf8");
const helpers = html.slice(html.indexOf("  const BYTES_PER_UNIT"), html.indexOf("  function bindVectorCatalog("));
const { formatBytes, formatUpdated, vectorCatalogCells } = runInNewContext(
  helpers + "({ formatBytes, formatUpdated, vectorCatalogCells })");
const NBSP = "\u00a0";
const cell = (cells, label) => cells.find(c => c.label === label);

test("bytes are human readable binary units with the exact count in the title", () => {
  assert.equal(formatBytes(134_397_952), "128.2" + NBSP + "MiB");
  assert.equal(formatBytes(94_208), "92.0" + NBSP + "KiB");
  assert.equal(formatBytes(512), "512" + NBSP + "B");
  const row = { name: "lessons", domain: "lessons", enabled: true, on_disk_bytes: 94_208 };
  assert.equal(cell(vectorCatalogCells(row, true, "en-US"), "Bytes").title, "94,208 bytes");
});

test("unknown sizes, counts and times stay Unknown and are never zero", () => {
  for (const bad of [null, undefined, NaN, -1]) assert.equal(formatBytes(bad), "Unknown");
  const cells = vectorCatalogCells({ name: "threads", domain: "threads", enabled: true,
    vectors: null, on_disk_bytes: null, updated_at: null }, true, "en-US");
  for (const label of ["Vectors", "Bytes", "Updated"]) assert.equal(cell(cells, label).text, "Unknown");
  assert.equal(cell(cells, "Bytes").title, null);
  assert.equal(formatUpdated("not a date", "en-US"), null);
});

test("updated time keeps AM/PM glued to the time so it cannot wrap alone", () => {
  const when = formatUpdated("2026-12-12T20:20:00Z", "en-US");
  assert.match(when.time, /\d:\d\d.(AM|PM)$/);
  assert.doesNotMatch(when.time, / (AM|PM)/);
  assert.match(when.time, /[\u00a0\u202f](AM|PM)$/);
  assert.ok(when.date.length > 0);
  assert.match(html, /href="assets\/styles\/wave-abc-logo-a\.css"/);
  assert.match(waveCss, /\.fw-vc-time \{ white-space: nowrap;/);
});

test("a name equal to its domain is marked so mobile cards print it once", () => {
  for (const domain of ["personal", "docs", "threads", "lessons"]) {
    const cells = vectorCatalogCells({ name: domain, domain, enabled: true }, true, "en-US");
    assert.equal(cell(cells, "Domain").duplicate, true);
  }
  const named = vectorCatalogCells({ name: "Design", domain: "docs", id: "adr", enabled: true }, true, "en-US");
  assert.equal(cell(named, "Domain").duplicate, false);
  assert.equal(cell(named, "Name").text, "Design (adr)");
  assert.match(waveCss, /td\.fw-vc-domain\.is-duplicate \{ display: none; \}/);
});

test("docs index stats show real chunk counts without inventing vectors", () => {
  const withChunks = vectorCatalogCells({ name: "docs", domain: "docs", enabled: true, vectors: 2,
    indexed_chunks: 1234, on_disk_bytes: 354_222_080, updated_at: "2026-12-12T20:20:00Z" }, true, "en-US");
  assert.equal(cell(withChunks, "Vectors").text, "2");
  assert.equal(cell(withChunks, "Vectors").sub, "of 1,234 lexical chunks");
  assert.equal(cell(withChunks, "Bytes").text, "337.8" + NBSP + "MiB");
  const unreadable = vectorCatalogCells({ name: "docs", domain: "docs", enabled: true, vectors: null,
    indexed_chunks: null, on_disk_bytes: 10, updated_at: null }, true, "en-US");
  assert.equal(cell(unreadable, "Vectors").text, "Unknown");
  assert.equal(cell(unreadable, "Vectors").sub, null);
});

test("personal collections report when Personal RAG is off", () => {
  const row = { name: "personal", domain: "personal", enabled: true };
  assert.equal(cell(vectorCatalogCells(row, false, "en-US"), "State").text, "Personal RAG off");
  assert.equal(cell(vectorCatalogCells(row, true, "en-US"), "State").text, "Enabled");
  assert.equal(cell(vectorCatalogCells({ ...row, enabled: false }, true, "en-US"), "State").text, "Disabled");
});

test("missing dense shards, measured zero and lexical-only rows stay distinct", () => {
  const stat = row => cell(vectorCatalogCells(row, true, "en-US"), "Vectors");
  for (const domain of ["threads", "personal"]) {
    const value = stat({ domain, vectors: null, dense_store_present: false });
    assert.equal(value.text, "Unknown");
    assert.equal(value.sub, "No dense store");
  }
  assert.equal(stat({ vectors: 0, dense_store_present: true }).text, "0");
  const docs = stat({ domain: "docs", indexed_chunks: 29786, embedding_digests: 22 });
  assert.equal([docs.text, docs.sub].join(" "), "Unknown of 29,786 lexical chunks");
  assert.match(html, /cell\.append\(" ", sub\)/);
});
