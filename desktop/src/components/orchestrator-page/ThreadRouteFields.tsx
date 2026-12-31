export type RouteChoice = { model?: string; effort?: string };

/** Offered until the model catalog answers, or when it does not list the model. */
const COMMON_LEVELS = ["low", "medium", "high", "xhigh"];

export function ThreadRouteFields(p: {
  route?: RouteChoice;
  modelPinned?: boolean;
  /** The model's own levels. Undefined when they are unknown. */
  levels?: readonly string[];
  changeRoute: (patch: RouteChoice) => void;
}) {
  const levels = p.levels ?? COMMON_LEVELS;
  const chosen = p.route?.effort ?? "";
  return <>
    {!p.modelPinned && <input aria-label="Thread model" placeholder="Auto model" maxLength={80}
      value={p.route?.model ?? ""} onChange={e => p.changeRoute({ model: e.target.value })} />}
    <select aria-label="Thread effort" value={chosen}
      onChange={e => p.changeRoute({ effort: e.target.value })}>
      <option value="">Default effort</option>
      {levels.map(level => <option key={level}>{level}</option>)}
      {chosen && !levels.includes(chosen) && <option value={chosen} disabled={!!p.levels}>
        {p.levels ? `${chosen} (not supported, uses default)` : chosen}
      </option>}
    </select>
  </>;
}
