import { useContext, useState } from "react";
import { useLocation, useNavigate } from "react-router-dom";
import { MoreVertical } from "lucide-react";
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
} from "@/components/Dialog";
import { Button } from "@/components/ui/button";
import { useNavLayout } from "@/hooks/use-nav-layout";
import { NotificationsPillContext } from "@/providers/NotificationsPillProvider/context";
import { useSelectedAgent } from "@/providers/SelectedAgentProvider/context";
import { useGateway } from "@/providers/GatewayProvider/context";
import { useDialogs } from "@/stores/use-dialogs";
import { AgentServicesList } from "@/components/AgentServices";
import type { MenuState } from "./types";
import { MobileMenu } from "./MobileMenu";
import { DesktopMenu } from "./DesktopMenu";
import { agentNeedsUser } from "@vesta/core";

export function AgentMenu() {
  const navigate = useNavigate();
  const location = useLocation();
  // Re-selecting the current page must not push a duplicate history entry:
  // the navbar's back button pops one entry per press, and a duplicate makes
  // the first press a visible no-op.
  const goTo = (path: string) => {
    if (location.pathname !== path) void navigate(path);
  };
  const { name, agent, isBusy, start, stop, restart } = useSelectedAgent();
  const gateway = useGateway();
  const openDialog = useDialogs((s) => s.setOpen);

  const [open, setOpen] = useState(false);
  const [servicesOpen, setServicesOpen] = useState(false);
  const navLayout = useNavLayout();
  const pill = useContext(NotificationsPillContext);

  const isRunning =
    agent.status !== "stopped" &&
    agent.status !== "dead" &&
    agent.status !== "not_found";

  const state: MenuState = {
    name,
    isRunning,
    showAliveActions: agent.status === "alive",
    isBusy,
    onToggle: () => {
      if (isRunning) stop();
      else start();
    },
    onLogs: gateway.isGuest
      ? undefined
      : () => goTo(`/agent/${encodeURIComponent(name)}/logs`),
    onServices: () => setServicesOpen(true),
    onAppSettings: () => {
      void navigate("/settings");
    },
    onAgentSettings: () => goTo(`/agent/${encodeURIComponent(name)}/settings`),
    onSwitchGateway: () => openDialog("switchGateway", true),
    onRestart: () => void restart(),
    onBackup: gateway.isGuest ? undefined : () => openDialog("backups", true),
    onAuthenticate:
      gateway.reachable && gateway.canSignIn
        ? () => openDialog("providerAuth", true)
        : undefined,
    isAuthenticated: !agentNeedsUser(agent.status),
    onDelete: () => openDialog("deleteAgent", true),
    // A narrow mouse window drops the navbar bell, so its history opens here.
    onNotifications:
      pill && navLayout === "mouse-narrow"
        ? () => pill.showSurface("dialog")
        : undefined,
  };

  const trigger = (
    <Button size="icon-lg" variant="outline" aria-label="agent actions">
      <MoreVertical />
    </Button>
  );

  return (
    <>
      {navLayout === "touch-narrow" ? (
        <MobileMenu
          state={state}
          open={open}
          onOpenChange={setOpen}
          trigger={trigger}
        />
      ) : (
        <DesktopMenu
          state={state}
          open={open}
          onOpenChange={setOpen}
          trigger={trigger}
        />
      )}
      <Dialog open={servicesOpen} onOpenChange={setServicesOpen}>
        <DialogContent className="max-w-md" aria-describedby={undefined}>
          <DialogHeader>
            <DialogTitle>services</DialogTitle>
          </DialogHeader>
          <AgentServicesList />
        </DialogContent>
      </Dialog>
    </>
  );
}
