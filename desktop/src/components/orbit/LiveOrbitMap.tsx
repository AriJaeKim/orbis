import { useState } from "react";
import { LiveFeed } from "../../panelWorkbench/LiveFeed";
import { loadFleetGraph } from "../../panelS4Actions";
import { ORBIT_POLL_INTERVAL_MS, orbitGraph } from "../../panelS4Feeds";
import { OrbitConstellationPanel } from "./OrbitConstellationPanel";

export default function LiveOrbitMap({ perspective }: { perspective: boolean }) {
  const [rotation, setRotation] = useState(0);
  return (
    <>
      {perspective && (
        <label className="fw-map-mode">
          Rotate orbit
          <input type="range" min="-180" max="180" value={rotation}
            aria-valuetext={rotation + " degrees"}
            onChange={(event) => setRotation(event.target.valueAsNumber)} />
          <output>{rotation}°</output>
        </label>
      )}
      <LiveFeed source="Fleet peers and delegates" load={loadFleetGraph} pollMs={ORBIT_POLL_INTERVAL_MS}
        render={(feed) => {
          const graph = feed && orbitGraph(feed);
          return <OrbitConstellationPanel
            title={perspective ? "Orbit 3D" : "Orbit 2D"}
            subtitle="Select a node to inspect fleet status and routes."
            yaw={perspective ? rotation * Math.PI / 180 : undefined}
            nodes={graph?.nodes}
            routes={graph?.routes}
          />;
        }}
      />
    </>
  );
}
