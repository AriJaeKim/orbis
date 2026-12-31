// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AutoTaskRoutingSettings } from "./AutoTaskRoutingSettings";
import { type StoredRule, type RoutingSettings } from "./autoTaskRoutingClient";

afterEach(cleanup);

function fixture() {
  let settings: RoutingSettings = {
    toggles: {
      auto_routing_rules: [
        { id: "custom-1", task_match: "docs", primary: "codex", fallbacks: ["gemini"] },
        { id: "light", label: "Light", tier: "light", model: "auto", effort: "low", match_keywords: ["docs"], enabled: true },
        { id: "standard", label: "Standard", tier: "standard", model: "auto", effort: "medium", match_keywords: ["test"], enabled: true },
        { id: "complex", label: "Complex", tier: "complex", model: "auto", effort: "high", match_keywords: ["auth"], enabled: true },
      ],
    },
    auto_routing_models: {
      light: ["auto", "gpt-6-luna"],
      standard: ["auto", "claude-sonnet-5-5"],
      complex: ["auto", "claude-opus-5-5"],
    },
  };
  return {
    load: vi.fn(async () => settings),
    save: vi.fn(async (rules: StoredRule[]) => {
      settings = { ...settings, toggles: { auto_routing_rules: rules } };
      return settings;
    }),
  };
}

describe("Auto-Mode Task Routing", () => {
  it.each([0, 2])("keeps the draft without writing when saved rule %i changes elsewhere", async (index) => {
    const client = fixture();
    render(<AutoTaskRoutingSettings client={client} />);
    const light = within(await screen.findByRole("group", { name: "Light" }));
    const keywords = light.getByLabelText<HTMLTextAreaElement>(/Keywords/);
    fireEvent.change(keywords, { target: { value: "draft" } });
    const current = await fixture().load();
    const rules = current.toggles.auto_routing_rules;
    rules[index] = index === 0 ? { ...rules[0], task_match: "changed" } : { ...rules[2], enabled: false };
    client.load.mockResolvedValue(current);
    fireEvent.click(screen.getByRole("button", { name: "Save routing rules" }));
    expect((await screen.findByRole("alert")).textContent).toMatch(/changed/i);
    expect(keywords.value).toBe("draft");
    expect(keywords.matches(":disabled")).toBe(false);
    expect(client.save).not.toHaveBeenCalled();
  });

  it("discards a conflicted draft only on explicit reload and allows editing the fresh rules", async () => {
    const client = fixture();
    render(<AutoTaskRoutingSettings client={client} />);
    const first = within(await screen.findByRole("group", { name: "Light" }));
    fireEvent.change(first.getByLabelText(/Keywords/), { target: { value: "local" } });
    const latest = await fixture().load();
    const light = latest.toggles.auto_routing_rules[1];
    light.match_keywords = ["remote"];
    client.load.mockResolvedValue(latest);
    fireEvent.click(screen.getByRole("button", { name: "Save routing rules" }));
    await screen.findByRole("alert");
    expect(screen.getByDisplayValue("local")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Discard draft and reload" }));
    const keywords = await screen.findByDisplayValue("remote");
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.queryByRole("button", { name: "Discard draft and reload" })).toBeNull();
    expect(client.save).not.toHaveBeenCalled();
    fireEvent.change(keywords, { target: { value: "merged" } });
    fireEvent.click(screen.getByRole("button", { name: "Save routing rules" }));
    await screen.findByText("Routing rules saved.");
    expect(client.save).toHaveBeenCalledOnce();
  });

  it("saves editable tier settings, adds a custom rule, and removes it after reloading", async () => {
    const client = fixture();
    const { unmount } = render(<AutoTaskRoutingSettings client={client} />);
    const standard = within(await screen.findByRole("group", { name: "Standard" }));
    fireEvent.change(standard.getByLabelText("Model"), { target: { value: "claude-sonnet-5-5" } });
    fireEvent.change(standard.getByLabelText("Effort"), { target: { value: "low" } });
    fireEvent.change(standard.getByLabelText(/Keywords/), { target: { value: "review\n  integration tests  " } });
    fireEvent.click(standard.getByLabelText("Enabled"));
    fireEvent.click(screen.getByRole("button", { name: "+ Add Custom Rule" }));

    const custom = within(screen.getByRole("group", { name: "Custom rule" }));
    fireEvent.change(custom.getByLabelText("Label"), { target: { value: "Theme edits" } });
    fireEvent.change(custom.getByLabelText("Tier"), { target: { value: "light" } });
    fireEvent.change(custom.getByLabelText("Model"), { target: { value: "gpt-6-luna" } });
    fireEvent.change(custom.getByLabelText(/Keywords/), { target: { value: "palette" } });
    fireEvent.click(screen.getByRole("button", { name: "Save routing rules" }));
    await screen.findByText("Routing rules saved.");
    expect(client.save.mock.calls[0][0]).toEqual(expect.arrayContaining([
      { id: "custom-1", task_match: "docs", primary: "codex", fallbacks: ["gemini"] },
      { id: "standard", label: "Standard", tier: "standard", model: "claude-sonnet-5-5", effort: "low", match_keywords: ["review", "integration tests"], enabled: false },
      { id: "custom-2", label: "Theme edits", tier: "light", model: "gpt-6-luna", effort: "low", match_keywords: ["palette"], enabled: true },
    ]));

    unmount();
    render(<AutoTaskRoutingSettings client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: "Delete Theme edits rule" }));
    fireEvent.click(screen.getByRole("button", { name: "Save routing rules" }));
    await screen.findByText("Routing rules saved.");
    expect(client.save.mock.calls[1][0].map((rule) => rule.id)).toEqual(["light", "standard", "complex", "custom-1"]);
  });

  it("keeps the draft and offers another save after a daemon error", async () => {
    const client = fixture();
    client.save.mockRejectedValueOnce(new Error("Keywords must be unique."));
    render(<AutoTaskRoutingSettings client={client} />);
    const light = within(await screen.findByRole("group", { name: "Light" }));
    const keywords = light.getByLabelText<HTMLTextAreaElement>(/Keywords/);
    fireEvent.change(keywords, { target: { value: "docs\nDocs" } });
    fireEvent.click(screen.getByRole("button", { name: "Save routing rules" }));
    expect((await screen.findByRole("alert")).textContent).toBe("Keywords must be unique.");
    expect(keywords.value).toBe("docs\nDocs");
    expect(screen.getByRole<HTMLButtonElement>("button", { name: "Save routing rules" }).disabled).toBe(false);
  });
});
