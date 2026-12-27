// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { FleetGraphPanel } from "../../FleetGraphPanel";
import { layoutOrbitConstellation } from "./orbitLayout";
import type { OrbitNode } from "./types";

const load = vi.hoisted(() => vi.fn(async () => ({
  peers: [{ host: "local", hostname: "Test host", online: true }], delegates: [],
})));
vi.mock("../../panelS4Actions", () => ({ loadFleetGraph: load }));

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

it("projects depth, rotates a real node and keeps flat layout deterministic", () => {
  const nodes: OrbitNode[] = [
    { id: "a", role: "provider", label: "A", status: "unknown", angleDeg: 0 },
    { id: "b", role: "provider", label: "B", status: "unknown", angleDeg: 180 },
  ];
  const flat = layoutOrbitConstellation(nodes, []);
  const perspective = layoutOrbitConstellation(nodes, [], 0);
  expect(flat.placedNodes[0].r).toBe(flat.placedNodes[1].r);
  expect(perspective.placedNodes[0].r).not.toBe(perspective.placedNodes[1].r);
  expect(layoutOrbitConstellation(nodes, [], Math.PI / 2).placedNodes[0].x)
    .not.toBe(perspective.placedNodes[0].x);
  expect(layoutOrbitConstellation(nodes, [])).toEqual(flat);
});

it("loads live peers only in Orbit, reacts to reduced motion and restores 3D", async () => {
  const media = Object.assign(new EventTarget(), { matches: false });
  vi.stubGlobal("matchMedia", () => media);
  const view = render(<FleetGraphPanel snap={null} source={null} />);
  const mode = screen.getByRole("combobox", { name: /Map/ }) as HTMLSelectElement;
  expect(mode.value).toBe("topology");
  expect(load).not.toHaveBeenCalled();
  fireEvent.change(mode, { target: { value: "3d" } });
  await screen.findByLabelText("3D Fleet Visualizer");
  await waitFor(() => expect(view.container.textContent).toContain("Test host"));
  expect(load).toHaveBeenCalledOnce();
  const slider = screen.getByRole("slider");
  fireEvent.change(slider, { target: { value: "90" } });
  expect(slider.getAttribute("aria-valuetext")).toBe("90 degrees");
  const setMotion = (matches: boolean) => act(() => {
    media.matches = matches;
    media.dispatchEvent(new Event("change"));
  });
  setMotion(true);
  expect(mode.value).toBe("2d");
  expect(screen.getByLabelText("2D Fleet Visualizer")).toBeTruthy();
  expect(view.container.querySelector("animateMotion")).toBeNull();
  expect(screen.queryByRole("slider")).toBeNull();
  setMotion(false);
  expect(mode.value).toBe("3d");
  expect(load).toHaveBeenCalledOnce();
  fireEvent.change(mode, { target: { value: "topology" } });
  expect(screen.queryByTestId("orbit-constellation-panel")).toBeNull();
});
