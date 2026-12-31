import { useEffect, type ReactNode } from "react";
import { useLocalSearchParams, useRouter } from "expo-router";
import { LoadingState } from "@/components/ui/States";
import { useRoster } from "@/session/RosterProvider";

// Leaves a route for the page that owns it: the agent's settings on an agent route, else home.
// Both are the anchors a direct link already has beneath it, so this never stacks a second copy.
export function RouteExit() {
  const router = useRouter();
  const { name } = useLocalSearchParams<{ name?: string }>();
  useEffect(() => {
    router.dismissTo(
      name ? { pathname: "/agent/[name]/settings", params: { name } } : "/",
    );
  }, [name, router]);
  return null;
}

// A route only the gateway's operator may open. Its content mounts after the gateway says who this
// client is, so a guest who follows a link sees none of it and sends no request from it.
export function OperatorOnly({ children }: { children: ReactNode }) {
  const { access } = useRoster();
  if (access === undefined) return <LoadingState />;
  return access === "operator" ? children : <RouteExit />;
}

// A step of the agent's sign-in. A gateway set up for guests refuses it to its operator too, since
// sign-in is done on the host there.
export function SignInOnly({ children }: { children: ReactNode }) {
  const { servesGuests } = useRoster();
  return <OperatorOnly>{servesGuests ? <RouteExit /> : children}</OperatorOnly>;
}
