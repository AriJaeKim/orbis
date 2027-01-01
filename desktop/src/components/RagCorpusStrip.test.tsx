// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { RagCorpusStrip } from "./RagCorpusStrip";
import { RagDirectoryPanel } from "./rag-directory/RagDirectoryPanel";

afterEach(() => {
  cleanup();
});

describe("RagCorpusStrip", () => {
  it("renders proportional language segments from { python: 942, script: 237 } without Unknown", () => {
    const { container } = render(
      <RagCorpusStrip
        repoCount={3}
        files={1179}
        chunks={4820}
        vectors={4820}
        vectorCollections={[
          { name: "symbols", vectors: 3400 },
          { name: "lessons", vectors: 1420 },
        ]}
        diskMb={14.2}
        freshnessAgeSeconds={180}
        languages={{ python: 942, script: 237 }}
      />,
    );

    expect(container.textContent).not.toContain("Unknown");
    expect(container.textContent).toContain("3 repos");
    expect(container.textContent).toContain("1,179");
    expect(container.textContent).toContain("4,820");
    expect(container.textContent).toContain("2 (symbols: 3,400, lessons: 1,420)");
    expect(container.textContent).toContain("14.2 MB");
    expect(container.textContent).toContain("3m ago");

    const bar = screen.getByRole("img", { name: "Indexed languages breakdown" });
    expect(bar.getAttribute("data-baseline")).toBe("0");

    const segments = Array.from(
      container.querySelectorAll(".fw-rag-bar-seg"),
    ) as HTMLElement[];
    expect(segments).toHaveLength(2);
    expect(segments[0].getAttribute("data-language")).toBe("python");
    expect(segments[1].getAttribute("data-language")).toBe("script");
    // 942 / (942 + 237) = 79.898...%
    expect(parseFloat(segments[0].style.width)).toBeCloseTo(79.9, 1);
    expect(parseFloat(segments[1].style.width)).toBeCloseTo(20.1, 1);
  });

  it("accepts array input for languages", () => {
    const { container } = render(
      <RagCorpusStrip
        languages={[
          { language: "typescript", count: 300 },
          { language: "rust", count: 100 },
        ]}
      />,
    );

    const segments = Array.from(
      container.querySelectorAll(".fw-rag-bar-seg"),
    ) as HTMLElement[];
    expect(segments).toHaveLength(2);
    expect(parseFloat(segments[0].style.width)).toBeCloseTo(75, 1);
    expect(parseFloat(segments[1].style.width)).toBeCloseTo(25, 1);
  });

  it("triggers onReindex when Re-index button is clicked", () => {
    const onReindex = vi.fn();
    const { rerender } = render(
      <RagCorpusStrip languages={{ python: 10 }} onReindex={onReindex} />,
    );

    const btn = screen.getByRole("button", { name: "Re-index" });
    fireEvent.click(btn);
    expect(onReindex).toHaveBeenCalledTimes(1);

    rerender(
      <RagCorpusStrip
        languages={{ python: 10 }}
        onReindex={onReindex}
        reindexing={true}
      />,
    );
    const busyBtn = screen.getByRole("button", { name: "Re-indexing…" }) as HTMLButtonElement;
    expect(busyBtn.disabled).toBe(true);
  });

  it("renders honest muted dash (never 0) for null metrics", () => {
    const { container } = render(
      <RagCorpusStrip
        files={null}
        chunks={null}
        vectors={null}
        vectorCollections={null}
        diskMb={null}
        freshnessAgeSeconds={null}
        languages={null}
      />,
    );

    expect(container.querySelector(".fw-rag-bar")).toBeNull();
    const dashes = container.querySelectorAll(".fw-rag-unknown");
    // 1 for languages + 6 for metrics
    expect(dashes.length).toBe(7);
    expect(container.textContent).not.toContain("0 MB");
    expect(container.textContent).not.toContain("0s ago");
  });
});

describe("RagCorpusStrip in the RAG directory panel", () => {
  it("shows document, chunk and language totals from the indexed tree", () => {
    render(<RagDirectoryPanel documents={[
      { path: "src/a.ts", chunkCount: 3, byteSize: 10, language: "TypeScript", status: "ready" },
      { path: "src/b.ts", chunkCount: 4, byteSize: 10, language: "TypeScript", status: "ready" },
    ]} />);
    const strip = screen.getByLabelText("RAG Corpus");
    expect(strip.textContent).toContain("TypeScript");
    expect(strip.textContent).toContain("7");
    expect(strip.querySelector(".fw-rag-bar")).toBeTruthy();
    // No vector, repository or disk source here, so those stay unknown.
    expect(strip.querySelectorAll(".fw-rag-unknown").length).toBeGreaterThan(0);
  });
});
