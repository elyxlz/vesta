import { KeyRound, SlidersHorizontal } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import { AgentActions } from "@/components/AgentActions";
import { useIsMobile } from "@/hooks/use-mobile";
import { useGateway } from "@/providers/GatewayProvider/context";
import { useDialogs } from "@/stores/use-dialogs";
import { useSelectedAgent } from "@/providers/SelectedAgentProvider/context";
import { agentIsDown, agentNeedsUser } from "@vesta/core";

export function ActionsCard() {
  const { agent, isBusy, start, stop, restart } = useSelectedAgent();
  const openDialog = useDialogs((s) => s.setOpen);

  const isRunning = !agentIsDown(agent.status);
  const showAliveActions = agent.status === "alive";
  const isAuthenticated = !agentNeedsUser(agent.status);

  // On mobile (no navbar sign-in button) an agent that needs auth is an urgent
  // action: lift "sign in" to a primary button at the top and drop the routine
  // auth row from the list below. Desktop keeps it as a normal list row. Auth is
  // only offered when the gateway is reachable — signing in is moot while offline.
  const isMobile = useIsMobile();
  const { reachable, isGuest, canSignIn } = useGateway();
  const showTopSignIn = isMobile && !isAuthenticated && reachable && canSignIn;

  return (
    <Card size="sm">
      <CardHeader>
        <CardTitle>
          <SlidersHorizontal className="size-4 text-muted-foreground" />
          agent
        </CardTitle>
        <CardDescription>
          {isGuest
            ? "start, stop, or restart this agent."
            : "start, restart, or back up this agent."}
        </CardDescription>
      </CardHeader>
      <CardContent>
        {showTopSignIn && (
          <Button
            variant="default"
            size="lg"
            className="mb-4 w-full"
            onClick={() => openDialog("providerAuth", true)}
          >
            <KeyRound data-icon="inline-start" />
            sign in
          </Button>
        )}
        <AgentActions
          isRunning={isRunning}
          showAliveActions={showAliveActions}
          isBusy={isBusy}
          onToggle={() => {
            if (isRunning) stop();
            else start();
          }}
          onRestart={() => void restart()}
          onBackup={isGuest ? undefined : () => openDialog("backups", true)}
        />
      </CardContent>
    </Card>
  );
}
