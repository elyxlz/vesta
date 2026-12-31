import { useNavigate } from "react-router-dom";
import { Plus } from "lucide-react";
import { useGateway } from "@/providers/GatewayProvider/context";
import { Button } from "@/components/ui/button";
import {
  Empty,
  EmptyContent,
  EmptyDescription,
  EmptyHeader,
  EmptyTitle,
} from "@/components/ui/empty";

export function EmptyState() {
  const navigate = useNavigate();
  const { isGuest } = useGateway();

  if (isGuest) {
    return (
      <div className="flex h-full w-full items-center justify-center">
        <Empty className="border-none">
          <EmptyHeader>
            <EmptyTitle>there is no agent here yet</EmptyTitle>
            <EmptyDescription>
              contact the person who gave you your link.
            </EmptyDescription>
          </EmptyHeader>
        </Empty>
      </div>
    );
  }

  return (
    <div className="flex h-full w-full items-center justify-center">
      <Empty className="border-none">
        <EmptyHeader>
          <EmptyTitle>no agents yet</EmptyTitle>
          <EmptyDescription>create an agent to get started</EmptyDescription>
        </EmptyHeader>
        <EmptyContent>
          <Button
            onClick={() => {
              void navigate("/new");
            }}
          >
            <Plus data-icon="inline-start" />
            new agent
          </Button>
        </EmptyContent>
      </Empty>
    </div>
  );
}
