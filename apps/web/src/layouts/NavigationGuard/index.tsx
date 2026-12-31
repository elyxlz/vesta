import { matchPath, Navigate, Outlet, useLocation } from "react-router-dom";
import { useAuth } from "@/providers/AuthProvider/context";
import {
  useGateway,
  type GatewayContextValue,
} from "@/providers/GatewayProvider/context";
import { NotificationsPillProvider } from "@/providers/NotificationsPillProvider";
import type { AgentRow } from "@/lib/types";
import { loadOnboarding } from "@/lib/onboarding-progress";

// The only routes an update leaves reachable: home, which renders the update itself, and settings,
// which is where a user goes when an update looks stuck.
const REACHABLE_WHILE_UPDATING = ["/", "/settings"];

function isOnboardingAgentPath(pathname: string, agentName: string): boolean {
  const root = `/agent/${encodeURIComponent(agentName)}`;
  return pathname === root || pathname.startsWith(`${root}/`);
}

// Where a guest lands instead of a page the gateway keeps for its operator: the logs of an agent
// open its settings, and a new agent opens home.
function guestRedirect(pathname: string): string | null {
  if (pathname === "/new") return "/";
  const logs = matchPath("/agent/:name/logs", pathname);
  if (logs === null) return null;
  return `/agent/${encodeURIComponent(logs.params.name ?? "")}/settings`;
}

// An agent whose onboarding is not finished stays behind the new-agent page.
function onboardingRedirect(
  pathname: string,
  agents: AgentRow[],
): string | null {
  const onboarding = loadOnboarding();
  if (
    onboarding === null ||
    !isOnboardingAgentPath(pathname, onboarding.agentName)
  ) {
    return null;
  }
  const agent = agents.find(
    (candidate) => candidate.name === onboarding.agentName,
  );
  return agent?.status !== "alive" || agent.booting !== false ? "/new" : null;
}

// The dashboards of a gateway set up for guests are theirs alone: the operator gets the chat.
function dashboardRedirect(pathname: string): string | null {
  const dashboard = matchPath("/agent/:name", pathname);
  if (dashboard === null) return null;
  return `/agent/${encodeURIComponent(dashboard.params.name ?? "")}/chat`;
}

function pageRedirect(
  pathname: string,
  { agents, isGuest, servesGuests }: GatewayContextValue,
): string | null {
  if (isGuest) return guestRedirect(pathname);
  return (
    onboardingRedirect(pathname, agents) ??
    (servesGuests ? dashboardRedirect(pathname) : null)
  );
}

export function NavigationGuard() {
  const { initialized, connected } = useAuth();
  const gateway = useGateway();
  const { agentsFetched, agents, gatewayOperation, isGuest } = gateway;
  const location = useLocation();

  if (!initialized) return null;
  if (!connected) return <Navigate to="/connect" replace />;

  // A gateway update takes over the app: agent pages are unavailable while it runs (their agent may
  // be mid-backup, and the gateway is about to restart), so everything else routes to home, which
  // renders the update.
  if (
    gatewayOperation !== null &&
    !REACHABLE_WHILE_UPDATING.includes(location.pathname)
  ) {
    return <Navigate to="/" replace />;
  }

  const redirect = pageRedirect(location.pathname, gateway);
  if (redirect !== null) return <Navigate to={redirect} replace />;

  // Not while an update runs: /new is unreachable then, so this redirect would ping-pong with the
  // one above, and home is the update screen regardless of the roster.
  if (
    gatewayOperation === null &&
    agentsFetched &&
    !isGuest &&
    agents.length === 0 &&
    location.pathname !== "/new"
  ) {
    return <Navigate to="/new" replace />;
  }

  // The pill provider lives here, above the per-route layouts, so its state
  // (queue, history cache, open surfaces) survives page navigation while the
  // navbars, and the pill they render, remount per layout.
  return (
    <NotificationsPillProvider>
      <Outlet />
    </NotificationsPillProvider>
  );
}
