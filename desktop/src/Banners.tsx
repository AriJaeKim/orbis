// Shared status banners: demo data when truly offline, and a live error that keeps the last live data on screen.

export function OfflineBanner({ reason }: { reason: string | null }) {
  if (!reason) return null;
  return <div className="banner" role="status" aria-live="polite"><strong>Demo data.</strong> {reason}</div>;
}

export function ErrorBanner({ error, hasLiveData, subject }: { error: string | null; hasLiveData: boolean; subject: string }) {
  if (!error) return null;
  return (
    <div className="banner error" role="alert" aria-live="polite">
      <strong>{hasLiveData ? "Refresh failed." : `Could not load ${subject}.`}</strong> {error}
      {hasLiveData ? ` Showing last live ${subject}.` : ""}
    </div>
  );
}
