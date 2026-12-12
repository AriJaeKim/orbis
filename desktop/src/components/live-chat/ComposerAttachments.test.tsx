// @vitest-environment jsdom
import { useReducer } from "react";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, expect, it, vi } from "vitest";
import { createInitialLiveChatState, liveChatReducer, LiveChatComposerView } from "./index";

afterEach(() => {
  cleanup();
  document.body.replaceChildren();
});

let page: Document;
let html: string;
beforeAll(async () => {
  const moduleName = "node:fs";
  const fs = await import(/* @vite-ignore */ moduleName);
  html = fs.readFileSync("../web/index.html", "utf8");
  page = new DOMParser().parseFromString(html, "text/html");
});

function between(start: string, end: string) {
  const from = html.indexOf(start);
  const to = html.indexOf(end, from);
  if (from < 0 || to < 0) throw new Error("Missing web script section " + start);
  return html.slice(from, to);
}

// Run the production composer and picker in an isolated document, without starting the live console.
function setup() {
  const frame = document.body.appendChild(document.createElement("iframe"));
  const doc = frame.contentDocument!;
  for (const selector of ["#promptComposer", "#composerOutput", "#orchPage"]) {
    doc.body.append(page.querySelector(selector)!.cloneNode(true));
  }
  const byId = (id: string) => doc.getElementById(id)!;
  const win = Object.assign(new EventTarget(), { innerWidth: 390, innerHeight: 780, location: { reload: vi.fn() } });
  const urls = { createObjectURL: vi.fn((file: File) => "blob:" + file.name), revokeObjectURL: vi.fn() };
  const fetch = vi.fn(async (url: string, _options: RequestInit) => ({
    ok: true,
    json: async () => url === "/api/attachments" ? { upload_id: "uploaded" } : { ok: true, detached: true },
  }));
  const clipboard = { read: vi.fn(), readText: vi.fn() };
  const script = [
    "const state = { attachments: [] }; let activePromptAbort;",
    "const apiProfiles = new Map();",
    "const resolveComposerSelection = () => ({ provider: 'Auto' });",
    "const showToast = () => {}, openPromptConsoleForSubmission = showToast, getAskClarify = showToast, getDelegationSummary = showToast;",
    between("function formatAttachSize(", "const promptConsoleState ="),
    between("async function ingestAttachedFiles(", "// Composer Ask Clarifying"),
    between("async function submitComposer(", "const onboardingDraft ="),
    between("const ovComp = ", "// Also mount matching toggle"),
    page.getElementById("fwSafeAttachMenuScript")!.textContent,
    between("(function installPullToRefresh()", "  })();") + "})();",
    "return { attach: ingestAttachedFiles, send: submitComposer };",
  ].join("\n");
  const api = new Function("document", "window", "$", "URL", "fetch", "navigator", script)(
    doc, win, byId, urls, fetch, { clipboard },
  );
  return { doc, win, byId, urls, fetch, clipboard, ...api as {
    attach: (files: File[]) => Promise<number>;
    send: (prompt: string) => Promise<{ ok: boolean }>;
  } };
}

const photo = () => new File(["image"], "screen.jpg", { type: "image/jpeg" });

it("shares a single preview across both cards, keeps documents compact and revokes once on removal", async () => {
  const { doc, attach, urls } = setup();
  const image = photo();
  await attach([image, new File(["doc"], "notes.pdf")]);
  expect(urls.createObjectURL).toHaveBeenCalledExactlyOnceWith(image);
  for (const card of [".fw-ov-pill-bar", ".orch-compose-card"]) {
    const host = doc.querySelector(card)!;
    const img = host.querySelector("img[alt='screen.jpg']")!;
    expect(img.getAttribute("src")).toBe("blob:screen.jpg");
    expect(img.parentElement!.title).toBe("screen.jpg (5 B)");
    expect(img.compareDocumentPosition(host.querySelector("textarea")!) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(host.querySelector(".attach-chip")!.textContent).toContain("notes.pdf (3 B)");
  }
  doc.querySelector<HTMLButtonElement>("#orchAttachChips [aria-label='Remove screen.jpg']")!.click();
  expect(urls.revokeObjectURL).toHaveBeenCalledExactlyOnceWith("blob:screen.jpg");
  expect(doc.querySelectorAll(".attach-thumb")).toHaveLength(0);
  expect(doc.querySelectorAll(".attach-chip")).toHaveLength(2);
});

it("retains previews on failure and clears only the submitted files on success", async () => {
  const { attach, send, fetch, urls, byId } = setup();
  await attach([photo(), new File(["other"], "two.PNG")]);
  fetch.mockResolvedValueOnce({ ok: false, json: async () => ({ ok: false, detached: false }) });
  expect((await send("first")).ok).toBe(false);
  expect(byId("orchAttachChips").querySelectorAll("img")).toHaveLength(2);
  expect(urls.revokeObjectURL).not.toHaveBeenCalled();
  fetch.mockImplementationOnce(async () => {
    await attach([new File(["new"], "later.webp")]);
    return { ok: true, json: async () => ({ ok: true, detached: true }) };
  });
  expect((await send("again")).ok).toBe(true);
  const body = fetch.mock.calls.find(([url]) => url === "/api/prompt")![1].body as string;
  expect(JSON.parse(body).attachments[0].upload_id).toBe("uploaded");
  expect(body).not.toContain("blob:");
  expect(urls.revokeObjectURL.mock.calls).toEqual([["blob:screen.jpg"], ["blob:two.PNG"]]);
  expect(byId("composerChips").querySelector("img")!.alt).toBe("later.webp");
  await send("last");
  expect(byId("orchAttachChips").children).toHaveLength(0);
  expect(urls.revokeObjectURL).toHaveBeenLastCalledWith("blob:later.webp");
});

it("routes Photos and Files to distinct multiple inputs from either plus button", async () => {
  const { byId, doc } = setup();
  const photos = byId("fwSafeImageInput") as HTMLInputElement;
  const files = byId("fwSafeFileInput") as HTMLInputElement;
  expect([photos.type, photos.multiple, photos.accept]).toEqual(["file", true, "image/*"]);
  expect([files.type, files.multiple, files.hasAttribute("accept")]).toEqual(["file", true, false]);
  const pickPhoto = vi.spyOn(photos, "click");
  const pickFile = vi.spyOn(files, "click");
  const menu = byId("fwSafeAttachPopover");
  for (const id of ["orchAttachBtn", "composerAttachBtn"]) {
    byId(id).click();
    expect(menu.hidden).toBe(false);
    expect(Array.from(menu.children, el => el.textContent)).toEqual(["Photos", "Files", "Paste from Clipboard"]);
    byId("fwAttachPhotosBtn").click();
    expect(menu.hidden).toBe(true);
    byId(id).click();
    byId("fwAttachFilesBtn").click();
  }
  expect(pickPhoto).toHaveBeenCalledTimes(2);
  expect(pickFile).toHaveBeenCalledTimes(2);
  fireEvent.change(photos, { target: { files: [photo()] } });
  await vi.waitFor(() => expect(doc.querySelectorAll(".attach-thumb img")).toHaveLength(2));
});

it("accepts dropped and pasted images without swallowing text, with a pill for undecodable images", async () => {
  const { byId, clipboard } = setup();
  const draft = byId("orchDraft");
  expect(fireEvent.paste(draft, { clipboardData: { files: [] } })).toBe(true);
  expect(fireEvent.paste(draft, { clipboardData: { files: [photo()] } })).toBe(false);
  expect(fireEvent.drop(byId("composerTextarea"), { dataTransfer: { files: [photo()] } })).toBe(false);
  clipboard.read.mockResolvedValue([{ types: ["image/png"], getType: async () => photo() }]);
  byId("orchAttachBtn").click();
  byId("fwAttachPasteBtn").click();
  const strip = byId("orchAttachChips");
  await vi.waitFor(() => expect(strip.querySelectorAll("img")).toHaveLength(3));
  fireEvent.error(strip.querySelector("img")!);
  expect(strip.querySelectorAll(".attach-chip")).toHaveLength(1);
});

it("keeps ordinary clipboard text in the selected composer", async () => {
  const { byId, clipboard } = setup();
  clipboard.read.mockResolvedValue([{ types: ["text/plain"] }]);
  clipboard.readText.mockResolvedValue("hello");
  byId("composerAttachBtn").click();
  byId("fwAttachPasteBtn").click();
  await vi.waitFor(() => expect((byId("composerTextarea") as HTMLTextAreaElement).value).toBe("hello"));
  expect((byId("orchDraft") as HTMLTextAreaElement).value).toBe("");
  expect(byId("composerChips").children).toHaveLength(0);
});

it("keeps the refresh indicator below a wrapped header throughout the gesture", () => {
  const { win, doc, byId } = setup();
  vi.spyOn(doc.querySelector(".orch-top")!, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 32, 390, 80));
  for (const [name, y] of [["touchstart", 0], ["touchmove", 20], ["touchmove", 160], ["touchend", 160]] as const) {
    win.dispatchEvent(Object.assign(new Event(name), { touches: [{ clientY: y }] }));
    const pill = byId("fwPullToRefreshPill");
    expect(pill.style.top).toContain("112px");
    expect(pill.style.transform).not.toMatch(/,\s*-/);
  }
  expect(win.location.reload).toHaveBeenCalledOnce();
});

it("renders local desktop previews above the prompt and removes them without changing metadata-only chips", async () => {
  function Composer() {
    const [state, dispatch] = useReducer(liveChatReducer, createInitialLiveChatState("test"));
    return <LiveChatComposerView state={state} dispatch={dispatch} />;
  }
  const { container } = render(<Composer />);
  fireEvent.change(container.querySelector("input[type=file]")!, { target: { files: [photo(), new File(["doc"], "notes.pdf")] } });
  const img = await screen.findByAltText("screen.jpg");
  expect(img.getAttribute("src")).toMatch(/^data:image\/jpeg;/);
  expect(img.closest(".lc-composer")).toBeTruthy();
  expect(img.compareDocumentPosition(screen.getByLabelText("Prompt")) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  fireEvent.click(screen.getByLabelText("Remove screen.jpg"));
  expect(screen.queryByAltText("screen.jpg")).toBeNull();
  expect(screen.getByText("notes.pdf")).toBeTruthy();
  const draft = screen.getByLabelText("Prompt");
  fireEvent.drop(draft, { dataTransfer: { files: [new File(["img"], "drop.png")] } });
  fireEvent.paste(draft, { clipboardData: { files: [new File(["img"], "paste.png")] } });
  expect(await screen.findByAltText("drop.png")).toBeTruthy();
  expect(await screen.findByAltText("paste.png")).toBeTruthy();
});
