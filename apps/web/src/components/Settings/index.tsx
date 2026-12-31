import { useState } from "react";
import { useNavigate } from "react-router-dom";
import {
  Settings as SettingsIcon,
  LogOut,
  ScrollText,
  ArrowLeftRight,
} from "lucide-react";
import { AppearancePicker } from "@/components/Settings/AppearancePicker";
import { Button } from "@/components/ui/button";
import { Card, CardContent } from "@/components/ui/card";
import { MenuSection } from "@/components/ui/menu-section";
import { useTheme } from "@/providers/ThemeProvider/context";
import { useAuth } from "@/providers/AuthProvider/context";
import { useGateway } from "@/providers/GatewayProvider/context";
import { connectionHostname } from "@/lib/connection";
import { StatusPill } from "@/components/StatusPill";
import {
  Field,
  FieldContent,
  FieldDescription,
  FieldLabel,
} from "@/components/ui/field";
import { useDialogs } from "@/stores/use-dialogs";
import { KeybindsCard } from "@/components/Settings/KeybindsSection";
import { DevicesCard } from "@/components/Settings/DevicesCard";
import { UpdatesCard } from "@/components/Settings/UpdatesCard";
import { StartupCard } from "@/components/Settings/StartupCard";
import { CredentialStorageCard } from "@/components/Settings/CredentialStorageCard";
import { GetAppsCard } from "@/components/GetApps";
import { ConnectionControls } from "@/components/ConnectionControls";
import { GatewayRestart } from "@/components/GatewayRestart";
import { useGatewaySetup } from "@/components/Settings/use-gateway-setup";
import { GatewayLogsViewer } from "@/components/GatewayLogsViewer";

// The app-level settings surface, rendered as a page at /settings. App/client +
// gateway concerns only; per-agent config lives at /agent/:name/settings.
export function AppSettings() {
  const { theme, setTheme } = useTheme();
  const { disconnect } = useAuth();
  const { reachable, gatewayVersion, isOperator } = useGateway();
  const hostname = connectionHostname();
  const openDialog = useDialogs((s) => s.setOpen);
  const [showLogs, setShowLogs] = useState(false);
  const canOperate = reachable && isOperator;

  return (
    <div className="mx-auto mt-4 grid w-full max-w-[48rem] grid-cols-1 gap-4 pb-6 md:auto-rows-min md:grid-cols-2">
      <CredentialStorageCard />

      <Card size="sm">
        <CardContent>
          <MenuSection title="appearance">
            <AppearancePicker value={theme} onChange={setTheme} />
          </MenuSection>
        </CardContent>
      </Card>

      <KeybindsCard />

      <UpdatesCard />

      <StartupCard />

      {/* The updates card is not there for a guest in a browser, so this one takes its place too. */}
      <GetAppsCard className={isOperator ? undefined : "md:col-span-2"} />

      <Card size="sm" className="md:col-span-2">
        <CardContent>
          <MenuSection
            title="gateway"
            trailing={
              gatewayVersion && (
                <span className="shrink-0 text-sm font-medium text-muted-foreground">
                  v{gatewayVersion}
                </span>
              )
            }
          >
            <div className="mt-2 flex flex-col gap-3">
              <div className="flex min-w-0 items-center gap-2 text-base leading-none">
                <StatusPill showHostname={false} />
                {isOperator ? (
                  <span className="flex min-w-0 flex-1 items-baseline gap-1">
                    <span className="shrink-0 text-muted-foreground">
                      {reachable ? "connected to" : "can't reach"}
                    </span>
                    <span className="min-w-0 truncate font-medium text-foreground">
                      {hostname}
                    </span>
                  </span>
                ) : (
                  <span className="text-muted-foreground">
                    {reachable ? "connected" : "can't reach the gateway"}
                  </span>
                )}
              </div>
              <div className="flex flex-col gap-2 sm:flex-row sm:flex-wrap sm:justify-end">
                {canOperate && (
                  <Button
                    variant="outline"
                    className="w-full shrink-0 whitespace-nowrap sm:w-auto"
                    onClick={() => setShowLogs(true)}
                  >
                    <ScrollText data-icon="inline-start" />
                    view logs
                  </Button>
                )}
                {canOperate && <GatewayRestart />}
                <Button
                  variant="outline"
                  className="w-full shrink-0 whitespace-nowrap sm:w-auto"
                  onClick={() => openDialog("switchGateway", true)}
                >
                  <ArrowLeftRight data-icon="inline-start" />
                  switch gateway
                </Button>
                <Button
                  variant="destructive"
                  className="w-full shrink-0 whitespace-nowrap sm:w-auto"
                  onClick={() => disconnect()}
                >
                  <LogOut data-icon="inline-start" />
                  disconnect
                </Button>
              </div>
            </div>
            {isOperator && (
              <>
                <ConnectionControls />
                <GatewaySetupFields />
              </>
            )}
          </MenuSection>
        </CardContent>
      </Card>

      <DevicesCard />

      {isOperator && (
        <GatewayLogsViewer open={showLogs} onOpenChange={setShowLogs} />
      )}
    </div>
  );
}

// The read-only daemon setup rows (lan, tunnel) of the gateway card.
function GatewaySetupFields() {
  const setup = useGatewaySetup();
  if (!setup) return null;
  return (
    <div className="mt-4 flex flex-col gap-3">
      <Field orientation="horizontal" className="items-center justify-between">
        <FieldContent>
          <FieldLabel className="text-base">lan access</FieldLabel>
          <FieldDescription>
            whether other devices on your network can reach this gateway
          </FieldDescription>
        </FieldContent>
        <span className="shrink-0 text-base text-muted-foreground">
          {setup.info.lan.exposed
            ? (setup.info.lan.url ?? "enabled")
            : "disabled"}
        </span>
      </Field>
      <Field orientation="horizontal" className="items-center justify-between">
        <FieldContent>
          <FieldLabel className="text-base">remote access</FieldLabel>
          <FieldDescription>
            secure tunnel address for reaching this gateway from anywhere
          </FieldDescription>
        </FieldContent>
        <span className="min-w-0 shrink-0 truncate text-base text-muted-foreground">
          {setup.info.tunnel_url ?? "not set"}
        </span>
      </Field>
    </div>
  );
}

// The gear button. Navigates to the app settings page.
export function SettingsButton() {
  const navigate = useNavigate();

  return (
    <Button
      variant="outline"
      size="icon-lg"
      aria-label="settings"
      onClick={() => {
        void navigate("/settings");
      }}
    >
      <SettingsIcon />
    </Button>
  );
}
