import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { VisualizerPanel, type VisualizerPanelProps } from "./VisualizerPanel";
import { createSharedSpectrumClock } from "./sharedSpectrumClock";
import { DEFAULT_MODE, VISUALIZER_MODES, type VisualizerMode } from "./visualizerModel";

export const VISUALIZER_INSTANCES_KEY = "fw_desktop_viz_instances_v1";
const MAX_TILES = 6;

interface Tile {
  id: number;
  mode: VisualizerMode;
}

export function parseVisualizerInstances(raw: string | null, fallback: VisualizerMode): Tile[] {
  const defaults = [{ id: 0, mode: fallback }];
  if (raw === null) return defaults;
  try {
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed) || parsed.length > MAX_TILES) return defaults;
    const tiles: Tile[] = [];
    for (const tile of parsed) {
      if (!tile || !Number.isInteger(tile.id) || tile.id < 0 || tile.id >= MAX_TILES
        || tiles.some(({ id }) => id === tile.id) || !VISUALIZER_MODES.some(({ id }) => id === tile.mode)) return defaults;
      tiles.push({ id: tile.id, mode: tile.mode });
    }
    return tiles.some(({ id }) => id === 0) ? tiles : defaults;
  } catch {
    return defaults;
  }
}

export function MultiVisualizerDeck({ title = "Visualizer", initialMode = DEFAULT_MODE, ...panelProps }: VisualizerPanelProps) {
  const [tiles, setTiles] = useState(() => {
    try {
      return parseVisualizerInstances(window.localStorage.getItem(VISUALIZER_INSTANCES_KEY), initialMode);
    } catch {
      return parseVisualizerInstances(null, initialMode);
    }
  });
  const dragId = useRef<number | null>(null);
  const [spectrumClock] = useState(() => createSharedSpectrumClock({
    telemetry: panelProps.telemetry,
    fixedPhase: panelProps.spectrumPhase,
  }));
  const sharedPhase = useSyncExternalStore(spectrumClock.subscribe, spectrumClock.getPhase, spectrumClock.getPhase);
  const spectrumTileIdsKey = tiles
    .filter((tile) => tile.mode === "spectrum")
    .map((tile) => tile.id)
    .join(",");
  const hasSpectrumTile = spectrumTileIdsKey.length > 0;
  const sharedSpectrum = useMemo(
    () => (hasSpectrumTile ? spectrumClock.getSpectrum(panelProps.telemetry, panelProps.spectrumPhase) : undefined),
    [spectrumClock, hasSpectrumTile, panelProps.telemetry, panelProps.spectrumPhase, sharedPhase],
  );

  // eslint-disable-next-line no-restricted-syntax -- push telemetry into the shared spectrum clock.
  useEffect(() => {
    const spectrumTileIds = spectrumTileIdsKey ? spectrumTileIdsKey.split(",").map(Number) : [];
    spectrumClock.sync({
      telemetry: panelProps.telemetry,
      fixedPhase: panelProps.spectrumPhase,
      spectrumTileIds,
    });
  }, [spectrumClock, panelProps.telemetry, panelProps.spectrumPhase, spectrumTileIdsKey]);

  // eslint-disable-next-line no-restricted-syntax -- start the shared spectrum clock and stop it on cleanup.
  useEffect(() => {
    spectrumClock.start();
    return () => spectrumClock.stop();
  }, [spectrumClock]);

  // eslint-disable-next-line no-restricted-syntax -- write the tile layout to browser storage.
  useEffect(() => {
    try {
      window.localStorage.setItem(VISUALIZER_INSTANCES_KEY, JSON.stringify(tiles));
    } catch {
      // Tile controls remain usable when storage is disabled or full.
    }
  }, [tiles]);

  const duplicate = (source: Tile) => setTiles((current) => {
    if (current.length >= MAX_TILES) return current;
    const index = current.findIndex(({ id }) => id === source.id);
    if (index === -1) return current;
    const id = Array.from({ length: MAX_TILES }, (_, slot) => slot).find((slot) => !current.some((tile) => tile.id === slot))!;
    return [...current.slice(0, index + 1), { id, mode: current[index].mode }, ...current.slice(index + 1)];
  });

  const move = (id: number, targetId: number) => setTiles((current) => {
    const from = current.findIndex((tile) => tile.id === id);
    const to = current.findIndex((tile) => tile.id === targetId);
    if (from === -1 || to === -1 || from === to) return current;
    const next = [...current];
    next.splice(to, 0, ...next.splice(from, 1));
    return next;
  });

  return (
    <section className="viz-panel" aria-label={title}>
      <header className="viz-header"><h2>{title}</h2></header>
      <div className="viz-deck">
        {tiles.map((tile, index) => (
          <div className="viz-tile" key={tile.id} ref={spectrumClock.getTileRef(tile.id)}
            onDragOver={(event) => {
              if (dragId.current !== null && dragId.current !== tile.id) event.preventDefault();
            }}
            onDrop={(event) => {
              if (dragId.current === null) return;
              event.preventDefault();
              move(dragId.current, tile.id);
              dragId.current = null;
            }}
          >
            <VisualizerPanel {...panelProps} title={`${title} ${index + 1}`} mode={tile.mode} showHeader={false}
              sharedSpectrum={tile.mode === "spectrum" ? sharedSpectrum : undefined}
              onMode={(mode) => setTiles((current) => current.map((entry) => entry.id === tile.id ? { ...entry, mode } : entry))}
              actions={<>
                <button type="button" className="viz-btn" disabled={tiles.length >= MAX_TILES} onClick={() => duplicate(tile)}>+ Duplicate</button>
                {tile.id !== 0 && <button type="button" className="viz-btn" onClick={() => setTiles((current) => current.filter(({ id }) => id !== tile.id))}>× Remove</button>}
                {tiles.length > 1 && <>
                  <span className="viz-drag" draggable title="Drag to reorder" aria-hidden="true"
                    onDragStart={(event) => {
                      dragId.current = tile.id;
                      event.dataTransfer.effectAllowed = "move";
                      event.dataTransfer.setData("text/plain", String(tile.id));
                    }}
                    onDragEnd={() => { dragId.current = null; }}
                  >⠿</span>
                  <button type="button" className="viz-btn" aria-label="Move tile earlier" disabled={index === 0}
                    onClick={() => move(tile.id, tiles[index - 1].id)}>←</button>
                  <button type="button" className="viz-btn" aria-label="Move tile later" disabled={index === tiles.length - 1}
                    onClick={() => move(tile.id, tiles[index + 1].id)}>→</button>
                </>}
              </>}
            />
          </div>
        ))}
      </div>
    </section>
  );
}
