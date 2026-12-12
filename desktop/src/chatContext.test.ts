// @vitest-environment jsdom
import { beforeEach, expect, it, vi } from "vitest";

const fsMod = "node:fs";
const fs = await import(/* @vite-ignore */ fsMod);
const html = fs.readFileSync("../web/index.html", "utf8");
const css = html.slice(html.indexOf("#chatContext {"), html.indexOf(".fw-chats-header {"));
const script = html.split('<script id="chatContextScript">')[1].split("</script>")[0];
const button = html.match(/<button [^>]*id="chatContext"[^>]*>.*?<\/button>/)![0];
let pill: HTMLButtonElement;
const meter = () => (window as any).chatContext;

beforeEach(() => {
  document.body.innerHTML = '<style>' + css + '</style>' + button;
  pill = document.querySelector("button")!;
  new Function(script)();
});

it.each(["engineer", "complex", "default", "creative"])("sets visibility in %s", mode => {
  document.documentElement.dataset.mode = mode;
  expect(getComputedStyle(pill).display).toBe(["engineer", "complex"].includes(mode) ? "inline-block" : "none");
});

it.each([[69, "normal"], [70, "warm"], [84, "warm"], [85, "alert"]] as const)("uses the right tone at %i percent", (used, tone) => {
  meter().select({turn_meter: {context_tokens_used: used, context_tokens_limit: 100}});
  expect(pill.dataset.tone).toBe(tone);
  expect(pill.style.getPropertyValue("--fill")).toBe(used + "%");
});

it("shows a measured turn without counting cache twice and exposes details on tap", () => {
  const toast = vi.fn();
  (window as any).showToast = toast;
  meter().begin("a");
  meter().update("a", {usage: {input_tokens: 48200, cached_input_tokens: 12000, output_tokens: 930}, context_window: 200000});
  expect(pill.textContent).toBe("Ctx 48.2k / 200k \u00b7 24%");
  for (const line of ["Input tokens: 48,200", "Cached read tokens: 12,000", "Output tokens: 930", "Model context limit: 200,000"]) {
    expect(pill.title).toContain(line);
  }
  pill.click();
  expect(toast).toHaveBeenCalledWith(expect.stringContaining("Cached read tokens: 12,000"));
});

it("clears stale readings and rejects late events on thread switch", () => {
  meter().begin("old");
  meter().update("old", {context_tokens: 48200, max_context_tokens: 0});
  expect(pill.textContent).toBe("Ctx 48.2k / \u2014");
  meter().select({context_tokens: null, context_window: 200000});
  meter().update("old", {input_tokens: 55, context_window: 100});
  expect(pill.textContent).toBe("Ctx \u2014");
  expect(pill.title).not.toContain("%");
  meter().select({context_tokens: -1, context_window: 10});
  expect(pill.textContent).toBe("Ctx \u2014");
});
