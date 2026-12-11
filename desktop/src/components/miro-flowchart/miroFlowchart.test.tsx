import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { MiroFlowchartCanvas } from "./MiroFlowchartCanvas";
import { CONTENT_BOUNDS, DEFAULT_STAGES, INITIAL_TRANSFORM, fitAll, pan, pinch, zoomAt } from "./miroFlowchartModel";

describe("flowchart transform", () => {
  it("pans freely on both axes without changing scale", () => {
    expect(pan(INITIAL_TRANSFORM, { x: -3000, y: 4000 })).toEqual({ tx: -3000, ty: 4000, scale: 1 });
    expect(INITIAL_TRANSFORM).toEqual({ tx: 0, ty: 0, scale: 1 });
  });

  it("keeps the cursor's world point fixed at both zoom limits", () => {
    const start = { tx: 20, ty: -30, scale: 1 };
    const anchor = { x: 140, y: 90 };
    for (const [factor, expected] of [[8, 2], [0.01, 0.2]]) {
      const result = zoomAt(start, anchor, factor);
      expect(result.scale).toBe(expected);
      expect((anchor.x - result.tx) / result.scale).toBeCloseTo(120);
      expect((anchor.y - result.ty) / result.scale).toBeCloseTo(120);
    }
  });

  it("keeps the world point under a moving pinch midpoint", () => {
    expect(pinch(INITIAL_TRANSFORM, [{ x: 0, y: 10 }, { x: 50, y: 10 }], [
      { x: 20, y: 60 }, { x: 120, y: 60 },
    ])).toEqual({ tx: 20, ty: 40, scale: 2 });
  });

  it("pans through a coincident pinch without a jump in zoom", () => {
    const start = [{ x: 10, y: 20 }, { x: 10, y: 20 }];
    const end = [{ x: 10, y: 20 }, { x: 30, y: 40 }];
    expect(pinch(INITIAL_TRANSFORM, start, end)).toEqual({ tx: 10, ty: 10, scale: 1 });
  });

  it.each([NaN, Infinity, -Infinity])("leaves invalid gestures unchanged (%s)", value => {
    const transform = { tx: 10, ty: 20, scale: 1 };
    const point = { x: 3, y: 4 };
    const points = [point, { x: 8, y: 12 }];
    for (const invalidPoint of [{ ...point, x: value }, { ...point, y: value }]) {
      expect(pan(transform, invalidPoint)).toBe(transform);
      expect(zoomAt(transform, invalidPoint, 2)).toBe(transform);
      expect(pinch(transform, [invalidPoint, point], points)).toBe(transform);
      expect(pinch(transform, points, [point, invalidPoint])).toBe(transform);
    }
    expect(zoomAt(transform, point, value)).toBe(transform);
    for (const invalidTransform of [
      { ...transform, tx: value }, { ...transform, ty: value }, { ...transform, scale: value },
    ]) {
      expect(pan(invalidTransform, point)).toBe(invalidTransform);
      expect(zoomAt(invalidTransform, point, 2)).toBe(invalidTransform);
      expect(pinch(invalidTransform, points, points)).toBe(invalidTransform);
    }
  });

  it("ignores nonpositive zoom scales and incomplete pinches", () => {
    const point = { x: 0, y: 0 };
    const points = [point, { x: 10, y: 10 }];
    for (const scale of [0, -1]) {
      const transform = { ...INITIAL_TRANSFORM, scale };
      expect(zoomAt(transform, point, 2)).toBe(transform);
      expect(zoomAt(INITIAL_TRANSFORM, point, scale)).toBe(INITIAL_TRANSFORM);
    }
    expect(pinch(INITIAL_TRANSFORM, [point], points)).toBe(INITIAL_TRANSFORM);
    expect(pinch(INITIAL_TRANSFORM, points, [])).toBe(INITIAL_TRANSFORM);
  });

  it.each([0, -1, NaN, Infinity, -Infinity])("rejects invalid fit dimensions (%s)", value => {
    const viewport = { width: 480, height: 240 };
    for (const axis of ["width", "height"] as const) {
      expect(fitAll({ ...viewport, [axis]: value }, CONTENT_BOUNDS)).toBe(INITIAL_TRANSFORM);
      expect(fitAll(viewport, { ...CONTENT_BOUNDS, [axis]: value })).toBe(INITIAL_TRANSFORM);
    }
  });

  it.each([NaN, Infinity, -Infinity])("rejects non-finite bounds offsets (%s)", value => {
    const viewport = { width: 480, height: 240 };
    expect(fitAll(viewport, { ...CONTENT_BOUNDS, x: value })).toBe(INITIAL_TRANSFORM);
    expect(fitAll(viewport, { ...CONTENT_BOUNDS, y: value })).toBe(INITIAL_TRANSFORM);
  });

  it("fits the full five-stage width with symmetric padding", () => {
    const view = fitAll({ width: 480, height: 240 }, CONTENT_BOUNDS);
    expect(view.tx).toBeCloseTo(24);
    expect(view.tx + CONTENT_BOUNDS.width * view.scale).toBeCloseTo(456);
    expect(view.ty + CONTENT_BOUNDS.height * view.scale / 2).toBeCloseTo(120);
  });

  it("fits offset bounds against the limiting viewport height", () => {
    const view = fitAll({ width: 500, height: 200 }, { x: -50, y: 80, width: 100, height: 400 });
    expect(view.scale).toBeCloseTo(0.38);
    expect(view.tx).toBeCloseTo(250);
    expect(view.ty + 80 * view.scale).toBeCloseTo(24);
  });
});

describe("MiroFlowchartCanvas", () => {
  it("renders five workflow stages and a fit button", () => {
    const markup = renderToStaticMarkup(<MiroFlowchartCanvas />);
    expect(markup.match(/<li /g)).toHaveLength(5);
    for (const stage of DEFAULT_STAGES) expect(markup).toContain(stage);
    expect(markup).toContain('<button type="button">Fit all</button>');
  });

  it("renders supplied labels as text", () => {
    const markup = renderToStaticMarkup(<MiroFlowchartCanvas stages={["<b>Intake</b>", "Plan", "Do", "Review", "Ship"]} />);
    expect(markup).toContain("&lt;b&gt;Intake&lt;/b&gt;");
  });
});
