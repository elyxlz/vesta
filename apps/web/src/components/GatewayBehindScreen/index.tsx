import { useState } from "react";
import { LogOut } from "lucide-react";
import { NavbarLogoText } from "@/components/Logo/LogoText";
import { Navbar } from "@/components/Navbar";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { triggerGatewayUpdate } from "@vesta/core";
import { httpClient } from "@/api/client";
import { UpdateProgressScreen } from "@/components/UpdateProgressScreen";
import { useAuth } from "@/providers/AuthProvider/context";
import { useGateway } from "@/providers/GatewayProvider/context";
import {
  Empty,
  EmptyHeader,
  EmptyTitle,
  EmptyDescription,
  EmptyContent,
} from "@/components/ui/empty";

// Recoverable takeover shown when this app runs a newer release than the gateway (the /sync
// handshake raised "gateway_behind"). Drifting behind the gateway is fine (the served version
// window handles it); running ahead is not, so the app blocks until the gateway catches up. Unlike
// AppBehindScreen this needs no app restart: the "update gateway" button asks vestad to
// self-update, and the live sync socket re-hellos into "open" on its own once the gateway
// restarts newer (its reconnect backoff is the retry cadence). Impossible in a browser by
// construction: vestad serves this exact bundle, so their versions are always equal.
export function GatewayBehindScreen() {
  const { disconnect } = useAuth();
  const { gatewayOperation, updatedTo, isGuest } = useGateway();
  const [updating, setUpdating] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const handleUpdate = async () => {
    setUpdating(true);
    setError(null);
    const outcome = await triggerGatewayUpdate(httpClient);
    if (outcome.kind !== "started") {
      setError("gateway update request failed");
      setUpdating(false);
    }
  };

  // Once the requested update is running, vestad reports its phases on /sync even while this app is
  // still ahead, so hand the takeover to the same progress screen the in-window flow uses (it
  // self-heals when the gateway reconnects newer, and a relaunch mid-update lands straight on it).
  if (gatewayOperation !== null || updatedTo !== null) {
    return (
      <>
        <Navbar center={<NavbarLogoText />} />
        <UpdateProgressScreen />
      </>
    );
  }

  return (
    <>
      {/* no StatusPill: the socket is live here, so the pill would read "can't reach gateway" */}
      <Navbar center={<NavbarLogoText />} />
      <Empty>
        <EmptyHeader className="max-w-lg">
          <EmptyTitle>
            {isGuest ? "this gateway needs an update" : "gateway is behind"}
          </EmptyTitle>
          <EmptyDescription>
            {isGuest
              ? "contact the person who gave you your link."
              : `your app (v${__APP_VERSION__}) is newer than your gateway. update the gateway to reconnect.`}
          </EmptyDescription>
        </EmptyHeader>
        <EmptyContent className="relative">
          <div className="flex items-center gap-2">
            {!isGuest && (
              <Button
                onClick={() => {
                  void handleUpdate();
                }}
                disabled={updating}
              >
                {updating && <Spinner className="size-4" />}
                update gateway
              </Button>
            )}
            <Button
              variant="outline"
              size="icon"
              aria-label="disconnect"
              title="disconnect"
              onClick={() => disconnect()}
            >
              <LogOut />
            </Button>
          </div>
          {/* absolute so an error never shifts the buttons or header */}
          {error && (
            <p className="absolute top-full mt-4 w-full text-center text-xs text-destructive">
              {error}
            </p>
          )}
        </EmptyContent>
      </Empty>
    </>
  );
}
