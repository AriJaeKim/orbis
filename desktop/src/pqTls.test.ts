// @vitest-environment jsdom
import { expect, it, vi } from "vitest";

it("saves native TLS policy and reports only verified groups", async () => {
  const fsMod = "node:fs";
  const fs = await import(/* @vite-ignore */ fsMod);
  const html: string = fs.readFileSync("../web/index.html", "utf8");
  document.body.innerHTML = html.match(/<details [^>]*id="settingsTls"[\s\S]*?<\/details>/)![0];
  const script = html.match(/<script id="pqTlsSettings">([\s\S]*?)<\/script>/)![1];
  const fetcher = vi.fn().mockResolvedValueOnce({
    ok: true, json: async () => ({ toggles: { pq_tls: "hybrid_preferred" } })
  }).mockResolvedValueOnce({
    ok: true, json: async () => ({ toggles: { pq_tls: "hybrid_required" }, tls_group: "X25519" })
  }).mockResolvedValueOnce({ ok: false });
  new Function("fetch", script)(fetcher);
  const mode = document.querySelector<HTMLSelectElement>("#pqTlsMode")!;
  const group = document.querySelector("#pqTlsGroup")!;
  await vi.waitFor(() => expect(mode.disabled).toBe(false));
  expect(Array.from(mode.options, o => o.text)).toEqual(["Hybrid PQ (Preferred)", "Hybrid PQ (Required)", "Standard TLS"]);
  expect(mode.value).toBe("hybrid_preferred");
  expect(group.textContent).toBe("Unknown");
  mode.value = "hybrid_required";
  mode.dispatchEvent(new Event("change"));
  await vi.waitFor(() => expect(mode.disabled).toBe(false));
  expect(fetcher).toHaveBeenCalledWith("/api/toggles", expect.objectContaining({
    method: "POST", body: JSON.stringify({ pq_tls: "hybrid_required" })
  }));
  expect(group.textContent).toBe("X25519");
  for (const value of ["X25519MLKEM768", "secp256r1", "hybrid_required", undefined]) {
    window.dispatchEvent(new CustomEvent("fw:live-connected", { detail: { tls_group: value } }));
    expect(group.textContent).toBe(value === "hybrid_required" || !value ? "Unknown" : value);
  }
  mode.value = "standard";
  mode.dispatchEvent(new Event("change"));
  await vi.waitFor(() => expect(mode.value).toBe("hybrid_required"));
  expect(document.querySelector("#pqTlsStatus")?.textContent).toContain("unconfirmed");
});
