export type RouteChoice = { model?: string; effort?: string };

export function ThreadRouteFields(p: {
  route?: RouteChoice;
  modelPinned?: boolean;
  changeRoute: (patch: RouteChoice) => void;
}) {
  return <>
    {!p.modelPinned && <input aria-label="Thread model" placeholder="Auto model" maxLength={80}
      value={p.route?.model ?? ""} onChange={e => p.changeRoute({ model: e.target.value })} />}
    <select aria-label="Thread effort" value={p.route?.effort ?? ""}
      onChange={e => p.changeRoute({ effort: e.target.value })}>
      <option value="">Default effort</option>
      {["low", "medium", "high", "xhigh"].map(level => <option key={level}>{level}</option>)}
    </select>
  </>;
}
