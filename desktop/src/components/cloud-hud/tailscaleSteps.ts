export interface TailscaleChecklistStep {
  readonly id: string;
  readonly stepNumber: number;
  readonly title: string;
  readonly detail: string;
  readonly command: string;
}

function port(value: string | undefined, fallback: number): number {
  if (value === undefined) return fallback;
  const parsed = Number(value);
  if (!/^[0-9]+$/.test(value) || parsed < 1 || parsed > 65535) throw new Error("Invalid Tailscale or daemon port");
  return parsed;
}

export function onboardingSteps(serve?: string, daemon?: string): readonly TailscaleChecklistStep[] {
  const servePort = port(serve, 8444);
  const daemonPort = port(daemon, 39180);
  return [
    {
      id: "enable_tailscale",
      stepNumber: 1,
      title: "Enable Tailscale on workstation & phones",
      detail: "Sign every team workstation and companion phone into the same private Tailscale Tailnet.",
      command: "tailscale up --accept-routes",
    },
    {
      id: "share_acl_tag",
      stepNumber: 2,
      title: "Share Tailnet / ACL tag tag:fleet-watch",
      detail: "Apply the ACL tag so only authorized Fleet Watch team devices can reach the daemon.",
      command: "tailscale set --advertise-tags=tag:fleet-watch",
    },
    {
      id: "serve_magicdns_8444",
      stepNumber: 3,
      title: `Serve private MagicDNS HTTPS :${servePort}`,
      detail: "Expose the local Fleet Watch daemon privately inside your Tailnet over MagicDNS TLS.",
      command: `tailscale serve --https=${servePort} http://127.0.0.1:${daemonPort}`,
    },
    {
      id: "verify_zero_funnel",
      stepNumber: 4,
      title: "Verify zero public Funnel exposure",
      detail: "Confirm Tailscale Funnel is disabled so no Fleet Watch endpoint is reachable from the public internet.",
      command: "tailscale funnel status",
    },
  ];
}

const env = (import.meta as ImportMeta & { env?: Record<string, string> }).env;
export const TAILSCALE_ONBOARDING_STEPS = onboardingSteps(
  env?.VITE_TAILSCALE_SERVE_PORT,
  env?.VITE_DAEMON_PORT,
);
