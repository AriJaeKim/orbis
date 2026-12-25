import { createContext, memo, useContext, useEffect, useRef, type ReactNode } from "react";

/// Keeps a visited view mounted and hidden, so switching back is a style change instead of a rebuild.
/// A hidden view ignores parent re-renders. A visible one with `deps` re-renders only when they change.

export const ViewActive = createContext(true);

export function useViewActive(): boolean {
  return useContext(ViewActive);
}

type FrozenProps = { active: boolean; deps?: readonly unknown[]; children: ReactNode };

const Frozen = memo(
  ({ children }: FrozenProps) => <>{children}</>,
  (previous, next) => !next.active || (
    previous.active && next.deps !== undefined && previous.deps !== undefined
    && next.deps.every((dep, index) => Object.is(dep, previous.deps?.[index]))
  ),
);

export function KeepAlive({ active, deps, children }: FrozenProps) {
  const seen = useRef(active);
  seen.current ||= active;
  if (!seen.current) return null;
  return (
    <ViewActive.Provider value={active}>
      <div className="fw-view" hidden={!active}>
        <Frozen active={active} deps={deps}>{children}</Frozen>
      </div>
    </ViewActive.Provider>
  );
}

/// Runs `revalidate` each time a retained view is shown again.
export function useOnReshow(revalidate: () => void): void {
  const active = useContext(ViewActive);
  const was = useRef(active);
  // eslint-disable-next-line no-restricted-syntax -- external sync: re-read daemon data when a hidden view returns.
  useEffect(() => {
    const reshown = active && !was.current;
    was.current = active;
    if (reshown) revalidate();
  });
}
