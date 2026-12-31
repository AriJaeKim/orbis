    return {
      root,
      update(data, isDemo) {
        const switched = demo !== isDemo;
        demo = isDemo;
        demoBadge.hidden = !demo;
        if (switched) {
          graph = undefined;
          staleSince = undefined;
          expanded.clear();
          if (drawer.open) drawer.close();
        }
        fwStopInterval(staleTimer);
        stale.hidden = Boolean(data);
        if (!data) {
          staleSince ??= Date.now();
          const updateStale = () => {
            if (!root.isConnected) {
              fwStopInterval(staleTimer);
              return;
            }
            stale.textContent = graph
              ? "Stale data · fetch failed " + Math.floor((Date.now() - staleSince) / 1000) + "s ago"
              : "Snapshot unavailable";
          };
          updateStale();
          if (graph) {
            const STALE_CLOCK_MS = 1000;
            staleTimer = fwVisibleInterval(updateStale, STALE_CLOCK_MS);
            return;
          }
        } else {
          staleSince = undefined;
        }

        const next = buildGraph(data || {});
        const pulses = diffGraphs(graph, next);
        const entering = !graph;
        // Ignore clock-only changes, but retain the latest generation for the next graph diff.
        next.signature = JSON.stringify([next.stages, next.edges.map(edge => edge.key), next.mergedCount,
          next.completed, Boolean(win.__fwOrchPromptActive), win.__fwOrchSubagents?.runningCount,
          pulses.forward.size, pulses.shipped]);
        const unchanged = graph?.signature === next.signature;
        graph = data ? next : undefined;
        if (!data) {
          grid.replaceChildren();
          return;
        }
        if (unchanged) return;
        renderGraph(pulses);
        if (entering) playEntrance();
        if (drawer.open) {
          const node = graph.nodes.get(selected);
          if (node) renderDetails(node);
          else drawer.close();
        }
      },
    };
  }

  window.renderOrbisFlowchart = function renderOrbisFlowchart(containerEl, liveData, isDemo = false) {
    if (!containerEl) return;
    let view = views.get(containerEl);
    if (!view || view.root.parentNode !== containerEl) {
      view = makeView(containerEl);
      views.set(containerEl, view);
    }
    view.update(liveData, Boolean(isDemo));
  };
})();
