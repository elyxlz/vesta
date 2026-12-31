import { Cpu } from "lucide-react";
import {
  agentIsDown,
  guestChatLine,
  resolveProviderIdentity,
} from "@vesta/core";
import { Button } from "@/components/ui/button";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import { Skeleton } from "@/components/ui/skeleton";
import { formatTokens } from "@/lib/format";
import { useSelectedAgent } from "@/providers/SelectedAgentProvider/context";
import { contextTokens } from "./context-tokens";
import { ProviderDialogs } from "./dialogs";
import { useProviderEditor, type ProviderEditor } from "./use-provider-editor";

// What a guest may see and change of the provider: the model and the context window.
export function GuestModelCard() {
  const { agent } = useSelectedAgent();
  const editor = useProviderEditor();
  const { name, provider } = editor;

  return (
    <Card size="sm">
      <CardHeader>
        <CardTitle>
          <Cpu className="size-4 text-muted-foreground" />
          model
        </CardTitle>
        <CardDescription>
          the model {name} runs on, and how much {name} keeps in mind.
        </CardDescription>
      </CardHeader>
      <CardContent className="flex flex-col gap-4">
        <GuestModelRows editor={editor} down={agentIsDown(agent.status)} />
      </CardContent>
      {provider && <ProviderDialogs editor={editor} provider={provider} />}
    </Card>
  );
}

function GuestModelRows({
  editor,
  down,
}: {
  editor: ProviderEditor;
  down: boolean;
}) {
  const { name, provider, catalog, setEditing } = editor;

  // Only a running agent can say which model it is on.
  if (!provider) {
    return down ? (
      <Notice>start {name} to see and change the model.</Notice>
    ) : (
      <>
        <Skeleton className="h-9 w-full rounded-xl" />
        <Skeleton className="h-9 w-full rounded-xl" />
      </>
    );
  }

  const identity = resolveProviderIdentity(provider, catalog);
  if (identity === null) {
    return <Notice>{guestChatLine(name, "not_authenticated", null)}</Notice>;
  }

  // The OpenRouter model list comes from a sign-in route, which is the gateway owner's.
  const canChange = identity.kind !== "openrouter";
  const tokens = contextTokens(provider, catalog);
  return (
    <>
      <GuestModelRow
        label="model"
        value={identity.modelName ?? "default"}
        onChange={canChange ? () => setEditing("model") : undefined}
      />
      <GuestModelRow
        label="context"
        value={tokens !== null ? `${formatTokens(tokens)} tokens` : "default"}
        onChange={canChange ? () => setEditing("context") : undefined}
      />
    </>
  );
}

function GuestModelRow({
  label,
  value,
  onChange,
}: {
  label: string;
  value: string;
  onChange?: () => void;
}) {
  return (
    <div className="flex min-h-9 items-center justify-between gap-3">
      <div className="flex min-w-0 flex-col gap-0.5">
        <span className="text-sm text-muted-foreground">{label}</span>
        <span className="truncate text-base font-medium" title={value}>
          {value}
        </span>
      </div>
      {onChange && (
        <Button
          variant="outline"
          size="sm"
          className="shrink-0"
          onClick={onChange}
        >
          change {label}
        </Button>
      )}
    </div>
  );
}

function Notice({ children }: { children: React.ReactNode }) {
  return <p className="text-sm text-muted-foreground">{children}</p>;
}
