import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import { FleetTelemetryBar } from "./FleetTelemetryBar";
import {
  RAM_HALT_PCT,
  RAM_WARN_PCT,
  UNKNOWN_TEXT,
  UNLIMITED_TEXT,
  buildFleetTelemetryModel,
  formatCount,
  ramLevelFor,
  refillStateFor,
  type FleetTelemetryInput,
} from "./fleetTelemetryBarModel";

const FLEET: FleetTelemetryInput = {
  hosts: [
    {
      id: "local",
      label: "Local PC",
      kind: "local",
      ramPct: 60,
      agents: [
        { id: "a1", label: "TCB1", active: true },
        { id: "a2", label: "TCB2", active: false },
      ],
    },
    {
      id: "desk",
      label: "Linked desktop",
      kind: "remote",
      linked: true,
      ramPct: 70,
      agents: [
        { id: "a1", label: "TCB1", active: true },
        { id: "a3", label: "CO3-C1", active: true },
      ],
    },
  ],
  activeStreams: 3,
  minActiveStreams: 2,
  burnMode: true,
};

const html = (t: FleetTelemetryInput | null | undefined) => renderToStaticMarkup(<FleetTelemetryBar telemetry={t} />);

describe("model: agents", () => {
  it("counts distinct active agents across local and remote hosts", () => {
    const m = buildFleetTelemetryModel(FLEET);
    expect(m.agents.count).toBe(2);
    expect(m.agents.partial).toBe(false);
    expect(m.agents.names).toEqual(["CO3-C1", "TCB1"]);
    expect(m.hosts.map((h) => h.activeAgents)).toEqual([1, 2]);
  });

  it("is unknown (null, not 0) when no host reported agents", () => {
    expect(buildFleetTelemetryModel(null).agents.count).toBeNull();
    expect(buildFleetTelemetryModel({ hosts: [{ id: "x", agents: null }] }).agents.count).toBeNull();
    expect(buildFleetTelemetryModel({ hosts: [] }).agents.count).toBeNull();
  });

  it("reports a real zero only when a host says every agent is idle", () => {
    const m = buildFleetTelemetryModel({ hosts: [{ id: "x", agents: [{ id: "a", active: false }] }] });
    expect(m.agents.count).toBe(0);
    expect(m.agents.partial).toBe(false);
  });

  it("marks the count partial when a host or an agent state is unknown", () => {
    const hostUnknown = buildFleetTelemetryModel({
      hosts: [{ agents: [{ id: "a", active: true }] }, { id: "r", kind: "remote", agents: null }],
    });
    expect(hostUnknown.agents).toMatchObject({ count: 1, partial: true });
    const agentUnknown = buildFleetTelemetryModel({ hosts: [{ agents: [{ id: "a", active: null }] }] });
    expect(agentUnknown.agents).toMatchObject({ count: 0, partial: true });
    expect(agentUnknown.hosts[0]).toMatchObject({ activeAgents: 0, unknownAgents: 1 });
  });

  it("tolerates null hosts and null agents without throwing", () => {
    const m = buildFleetTelemetryModel({ hosts: [null, { agents: [null] }] });
    expect(m.hosts).toHaveLength(2);
    expect(m.agents.partial).toBe(true);
  });
});

describe("model: agent identity and host kind", () => {
  it("marks the count partial when an active agent has a missing, null or empty id", () => {
    for (const id of [undefined, null, "", "  "]) {
      const m = buildFleetTelemetryModel({ hosts: [{ id: "h", agents: [{ id, active: true }] }] });
      expect(m.agents).toMatchObject({ count: 1, partial: true });
      expect(formatCount(m.agents.count, m.agents.partial)).toBe("1+");
    }
  });

  it("keeps fallback keys from colliding with real ids like 0:0", () => {
    const m = buildFleetTelemetryModel({
      hosts: [{ id: "h", agents: [{ id: "0:0", active: true }, { id: null, active: true }] }],
    });
    expect(m.agents).toMatchObject({ count: 2, partial: true });
    expect(m.hosts[0].activeAgents).toBe(2);
  });

  it("keeps anonymous slot-0 fallback key disjoint from a reported id of anon:0:0", () => {
    const m = buildFleetTelemetryModel({
      hosts: [{ id: "h", agents: [{ id: null, active: true }, { id: "anon:0:0", active: true }] }],
    });
    expect(m.agents).toMatchObject({ count: 2, partial: true });
    expect(formatCount(m.agents.count, m.agents.partial)).toBe("2+");
    expect(m.hosts[0].activeAgents).toBe(2);
  });

  it("never classifies an unknown host kind as local", () => {
    for (const kind of [undefined, null, "bogus" as never]) {
      const m = buildFleetTelemetryModel({ hosts: [{ kind, agents: [] }] });
      expect(m.hosts[0].kind).toBe("unknown");
      expect(m.hosts[0].label).not.toBe("Local PC");
      expect(html({ hosts: [{ kind, agents: [] }] })).not.toContain("Local PC");
    }
    expect(buildFleetTelemetryModel({ hosts: [{ kind: "local" }] }).hosts[0].kind).toBe("local");
  });
});

describe("model: streams and refill floor", () => {
  it("flags below-floor, at-floor and above-floor", () => {
    expect(refillStateFor(1, 2)).toBe("below-floor");
    expect(refillStateFor(2, 2)).toBe("ok");
    expect(refillStateFor(5, 2)).toBe("ok");
  });

  it("never says ok or below-floor when either side is unknown", () => {
    expect(refillStateFor(null, 2)).toBe("unknown");
    expect(refillStateFor(2, null)).toBe("unknown");
    expect(refillStateFor(null, null)).toBe("unknown");
  });

  it("defaults max to unlimited, keeps null as unknown and finite caps", () => {
    expect(buildFleetTelemetryModel(FLEET).streams.max).toBe("unlimited");
    expect(buildFleetTelemetryModel({ maxActiveStreams: "unlimited" }).streams.max).toBe("unlimited");
    expect(buildFleetTelemetryModel({ maxActiveStreams: null }).streams.max).toBeNull();
    expect(buildFleetTelemetryModel({ maxActiveStreams: 8 }).streams.max).toBe(8);
  });

  it("rejects negative, fractional and non-finite counts as unknown", () => {
    for (const bad of [-1, 1.5, Number.NaN, Number.POSITIVE_INFINITY]) {
      const s = buildFleetTelemetryModel({ activeStreams: bad, minActiveStreams: bad, maxActiveStreams: bad }).streams;
      expect(s).toMatchObject({ active: null, min: null, max: null, refill: "unknown" });
    }
  });
});

describe("model: RAM thresholds", () => {
  it("warns at >= 85 and halts at >= 90", () => {
    expect(ramLevelFor(RAM_WARN_PCT - 0.1)).toBe("ok");
    expect(ramLevelFor(RAM_WARN_PCT)).toBe("warn");
    expect(ramLevelFor(RAM_HALT_PCT - 0.1)).toBe("warn");
    expect(ramLevelFor(RAM_HALT_PCT)).toBe("halt");
    expect(ramLevelFor(100)).toBe("halt");
    expect(ramLevelFor(null)).toBe("unknown");
  });

  it("uses the worst host", () => {
    const m = buildFleetTelemetryModel({ hosts: [{ ramPct: 40 }, { ramPct: 91 }] });
    expect(m.ram).toMatchObject({ pct: 91, level: "halt", partial: false });
  });

  it("never reports ok while any host RAM is unknown, but still surfaces a known warning", () => {
    expect(buildFleetTelemetryModel({ hosts: [{ ramPct: 40 }, { ramPct: null }] }).ram).toMatchObject({
      pct: 40,
      level: "unknown",
      partial: true,
    });
    expect(buildFleetTelemetryModel({ hosts: [{ ramPct: 86 }, {}] }).ram.level).toBe("warn");
    expect(buildFleetTelemetryModel({ hosts: [{ ramPct: 95 }, {}] }).ram.level).toBe("halt");
  });

  it("treats out-of-range or non-numeric RAM as unknown", () => {
    for (const bad of [-5, 101, Number.NaN, "90" as unknown as number]) {
      expect(buildFleetTelemetryModel({ hosts: [{ ramPct: bad }] }).ram.level).toBe("unknown");
    }
  });
});

describe("model: burn mode", () => {
  it("maps true, false and null/missing", () => {
    expect(buildFleetTelemetryModel({ burnMode: true }).burn).toBe("on");
    expect(buildFleetTelemetryModel({ burnMode: false }).burn).toBe("off");
    expect(buildFleetTelemetryModel({ burnMode: null }).burn).toBe("unknown");
    expect(buildFleetTelemetryModel({}).burn).toBe("unknown");
  });
});

describe("FleetTelemetryBar view", () => {
  it("renders agents, hosts, streams, floor, unlimited max, RAM badge and burn pill", () => {
    const out = html(FLEET);
    expect(out).toContain('data-testid="ftb-agent-count">2<');
    expect(out).toContain("Local PC");
    expect(out).toContain("Linked desktop");
    expect(out).toContain("linked");
    expect(out).toContain('data-testid="ftb-streams">3<');
    expect(out).toContain("Min 2");
    expect(out).toContain(`Max ${UNLIMITED_TEXT}`);
    expect(out).toContain('data-refill="ok"');
    expect(out).toContain('data-level="ok"');
    expect(out).toContain("70%");
    expect(out).toContain('data-burn="on"');
  });

  it("shows the refill indicator when streams are below the floor", () => {
    const out = html({ ...FLEET, activeStreams: 1, minActiveStreams: 3 });
    expect(out).toContain('data-testid="ftb-refill" data-refill="below-floor"');
    expect(out).toContain("Below floor: refilling");
  });

  it("shows warning and halt RAM badges", () => {
    expect(html({ hosts: [{ ramPct: 85 }] })).toContain('data-testid="ftb-ram" data-level="warn"');
    expect(html({ hosts: [{ ramPct: 90 }] })).toContain('data-testid="ftb-ram" data-level="halt"');
  });

  it("fails closed on null, undefined and empty telemetry: dashes, never 0", () => {
    for (const input of [null, undefined, {}]) {
      const out = html(input);
      expect(out).toContain(`data-testid="ftb-agent-count">${UNKNOWN_TEXT}<`);
      expect(out).toContain(`data-testid="ftb-streams">${UNKNOWN_TEXT}<`);
      expect(out).toContain(`Min ${UNKNOWN_TEXT}`);
      expect(out).toContain('data-refill="unknown"');
      expect(out).toContain('data-testid="ftb-ram" data-level="unknown"');
      expect(out).toContain('data-burn="unknown"');
      expect(out).not.toMatch(/>0</);
      expect(out).not.toContain("0%");
    }
  });

  it("fails closed when every field is explicitly null", () => {
    const out = html({
      hosts: [{ id: "h", label: "Host", agents: null, ramPct: null, linked: null, kind: "remote" }],
      activeStreams: null,
      minActiveStreams: null,
      maxActiveStreams: null,
      burnMode: null,
    });
    expect(out).toContain(`Max ${UNKNOWN_TEXT}`);
    expect(out).toContain("link unknown");
    expect(out).not.toMatch(/>0</);
    expect(out).not.toContain(UNLIMITED_TEXT);
  });

  it("marks a lower-bound agent count with a plus", () => {
    expect(formatCount(2, true)).toBe("2+");
    expect(html({ hosts: [{ agents: [{ id: "a", active: true }] }, { kind: "remote", agents: null }] })).toContain(
      'data-testid="ftb-agent-count">1+<',
    );
  });

  it("renders no raw HTML attributes and no links", () => {
    const out = html(FLEET);
    expect(out).not.toMatch(/<a\s|href=|src=/i);
  });

  it("escapes host labels instead of injecting markup", () => {
    const out = html({ hosts: [{ label: "<img src=x onerror=1>", agents: [] }] });
    expect(out).not.toContain("<img");
    expect(out).toContain("&lt;img");
  });
});
