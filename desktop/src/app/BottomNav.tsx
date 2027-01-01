import { destinationOf, DESTINATIONS, type Route } from "../routeRegistry";
import { intentProps } from "../useIdlePreload";

interface BottomNavProps {
  destination: ReturnType<typeof destinationOf>;
  selectView: (id: Route) => void;
  onViewIntent: (id: Route) => void;
}

export function BottomNav({ destination, selectView, onViewIntent }: BottomNavProps) {
  return (
    <nav className="bottom-nav" aria-label="Mobile navigation">
      {DESTINATIONS.map((t) => {
        const selected = t.id === destination;
        return (
          <button
            key={t.id}
            type="button"
            className={`bottom-tab${selected ? " active" : ""}`}
            aria-current={selected ? "page" : undefined}
            onClick={() => selectView(t.id)}
            {...intentProps(() => onViewIntent(t.id))}
          >
            {t.label}
          </button>
        );
      })}
    </nav>
  );
}
