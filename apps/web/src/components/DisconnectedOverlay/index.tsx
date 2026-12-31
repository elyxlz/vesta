import { motion } from "motion/react";
import { LogOut } from "lucide-react";
import { connectionHostname } from "@/lib/connection";
import { useGatewayAccess } from "@/hooks/use-gateway-access";
import { useOptionalController } from "@/providers/ControllerProvider/context";
import { useAuth } from "@/providers/AuthProvider/context";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import {
  Empty,
  EmptyHeader,
  EmptyTitle,
  EmptyDescription,
  EmptyContent,
} from "@/components/ui/empty";

export function DisconnectedOverlay() {
  const { disconnect } = useAuth();
  // The address is the operator's business: a guest reads the state alone.
  const isOperator = useGatewayAccess(useOptionalController()) === "operator";

  return (
    <motion.div
      role="alertdialog"
      aria-modal="true"
      aria-label="disconnected from gateway"
      initial={{ opacity: 0 }}
      animate={{ opacity: 1 }}
      className="fixed inset-0 z-50 flex items-center justify-center bg-muted/85"
    >
      <Empty className="border-none">
        <EmptyHeader className="max-w-md">
          <Spinner className="size-6" />
          <EmptyTitle>disconnected from gateway</EmptyTitle>
          <EmptyDescription>
            {isOperator
              ? `attempting to reconnect to ${connectionHostname()}...`
              : "attempting to reconnect..."}
          </EmptyDescription>
        </EmptyHeader>
        <EmptyContent>
          <Button variant="outline" onClick={() => disconnect()}>
            <LogOut data-icon="inline-start" />
            disconnect
          </Button>
        </EmptyContent>
      </Empty>
    </motion.div>
  );
}
