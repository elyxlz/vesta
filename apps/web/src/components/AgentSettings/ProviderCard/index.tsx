import { useState } from "react";
import {
  MoreHorizontal,
  RefreshCw,
  LogOut,
  Plug,
  SlidersHorizontal,
  Unplug,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/DropdownMenu";
import { Skeleton } from "@/components/ui/skeleton";
import { providerMeta } from "@/components/ProviderPicker/providers";
import type { ProviderKind, ProviderCatalog, ProviderInfo } from "@vesta/core";
import { formatTokens } from "@/lib/format";
import { useGateway } from "@/providers/GatewayProvider/context";
import { useDialogs } from "@/stores/use-dialogs";
import { useUsage } from "./use-usage";
import { contextTokens } from "./context-tokens";
import { ProviderDialogs, SignOutDialog } from "./dialogs";
import { GuestModelCard } from "./guest-model-card";
import { useProviderEditor } from "./use-provider-editor";
import { UsageSection } from "./usage";
import { hostSignInLine, signOutProvider } from "@vesta/core";
import { httpClient } from "@/api/client";

function LoadingCard() {
  return (
    <Card size="sm">
      <CardContent className="flex items-center gap-3">
        <Skeleton className="size-11 shrink-0 rounded-2xl" />
        <div className="flex min-w-0 flex-1 flex-col gap-1.5">
          <Skeleton className="h-3 w-20" />
          <Skeleton className="h-4 w-32" />
        </div>
      </CardContent>
    </Card>
  );
}

// Unprovisioned: no provider chosen yet (fresh agent, or signed out). Offer to connect one.
// On a gateway set up for guests there is no `onSetup`, and one line says where it is done.
function NotConnectedCard({
  name,
  onSetup,
}: {
  name: string;
  onSetup: (() => void) | undefined;
}) {
  return (
    <Card size="sm">
      <CardContent className="flex flex-col gap-3">
        <div className="flex items-center gap-3">
          <div className="flex size-11 shrink-0 items-center justify-center rounded-2xl bg-muted [corner-shape:squircle]">
            <Unplug className="size-6 text-muted-foreground" />
          </div>
          <div className="flex min-w-0 flex-col gap-0.5">
            <span className="text-sm text-muted-foreground">provider</span>
            <span className="truncate text-base font-medium">
              not connected
            </span>
          </div>
        </div>
        <p className="text-sm text-muted-foreground">
          {onSetup
            ? `${name} needs a provider before it can respond. connect one to get started.`
            : hostSignInLine(name)}
        </p>
        {onSetup && (
          <Button size="sm" className="self-start" onClick={onSetup}>
            <Plug className="size-4" />
            set up provider
          </Button>
        )}
      </CardContent>
    </Card>
  );
}

// The header row: provider logo, display name, active model, and context badge.
// `kind` is the chosen provider ("none" is handled by NotConnectedCard).
function ProviderIdentity({
  provider,
  kind,
  catalog,
  ready,
}: {
  provider: ProviderInfo;
  kind: ProviderKind;
  catalog: ProviderCatalog | undefined;
  ready: boolean;
}) {
  const isClaude = kind === "claude";
  const { Logo } = providerMeta(kind);
  const tokens = contextTokens(provider, catalog);
  const contextLabel =
    tokens !== null
      ? `${formatTokens(tokens)} context`
      : kind === "openrouter"
        ? "model context"
        : "default context";

  return (
    <div className="flex items-center gap-3">
      <div
        className={`flex size-11 shrink-0 items-center justify-center rounded-2xl [corner-shape:squircle] ${
          isClaude ? "bg-[#D97757]/10" : "bg-muted"
        }`}
      >
        <Logo className="size-6" />
      </div>
      <div className="flex min-w-0 flex-col gap-0.5">
        <span className="text-sm text-muted-foreground">
          {catalog?.providers[kind]?.display ?? kind}
        </span>
        <div className="flex min-w-0 items-center gap-2">
          <span
            className="truncate text-base font-medium"
            title={provider.model ?? "unknown"}
          >
            {provider.model ?? "unknown"}
          </span>
          <Badge variant="secondary" className="shrink-0">
            {ready ? contextLabel : "signed out"}
          </Badge>
        </div>
      </div>
    </div>
  );
}

// A guest sees the model and the context window; the provider, its usage, and its account belong to
// the gateway's owner.
export function ProviderCard() {
  const { isGuest } = useGateway();
  return isGuest ? <GuestModelCard /> : <OperatorProviderCard />;
}

// What the operator does next with the chosen provider: change it, or sign in again. With no
// `onSignIn` (a gateway set up for guests) the sign-in half is not offered.
function ProviderButtons({
  ready,
  onSignIn,
  onChangeModel,
}: {
  ready: boolean;
  onSignIn: (() => void) | undefined;
  onChangeModel: () => void;
}) {
  if (!ready) {
    return (
      onSignIn && (
        <Button size="sm" className="flex-1" onClick={onSignIn}>
          <RefreshCw className="size-4" />
          sign in again
        </Button>
      )
    );
  }
  return (
    <>
      {onSignIn && (
        <Button
          variant="outline"
          size="sm"
          className="flex-1"
          onClick={onSignIn}
        >
          change provider
        </Button>
      )}
      <Button
        variant="outline"
        size="sm"
        className="flex-1"
        onClick={onChangeModel}
      >
        change model
      </Button>
    </>
  );
}

function OperatorProviderCard() {
  const openDialog = useDialogs((s) => s.setOpen);
  const { servesGuests } = useGateway();
  const onSignIn = servesGuests
    ? undefined
    : () => openDialog("providerAuth", true);
  const editor = useProviderEditor();
  const { name, provider, catalog, applying, error, run } = editor;
  const [signOutOpen, setSignOutOpen] = useState(false);

  const {
    usage,
    loading: usageLoading,
    error: usageError,
    refresh: refreshUsage,
  } = useUsage(name);

  // The card always renders; its content reflects the provider state. While the first fetch is in
  // flight, show a skeleton rather than collapsing the layout.
  if (!provider) return <LoadingCard />;

  if (provider.kind === "none") {
    return <NotConnectedCard name={name} onSetup={onSignIn} />;
  }

  // From here a provider IS chosen. `ready` means its credential is valid; otherwise the card shows a
  // re-authenticate state (credential expired/rejected) instead of model/usage controls.
  const ready = provider.authed;

  const handleSignOut = () =>
    run(async () => {
      await signOutProvider(httpClient, name);
      setSignOutOpen(false);
    }, "failed to sign out");

  return (
    <Card size="sm">
      <CardHeader>
        <CardTitle>
          <Plug className="size-4 text-muted-foreground" />
          provider
        </CardTitle>
        <CardDescription>
          the model {name} runs on, plus your plan usage and account.
        </CardDescription>
      </CardHeader>
      <CardContent className="flex flex-col gap-5">
        <ProviderIdentity
          provider={provider}
          kind={provider.kind}
          catalog={catalog}
          ready={ready}
        />

        {ready ? (
          <UsageSection
            usage={usage}
            loading={usageLoading}
            error={usageError}
            onRefresh={refreshUsage}
          />
        ) : (
          <p className="text-sm text-muted-foreground">
            {servesGuests
              ? hostSignInLine(name)
              : `${name}'s credentials expired or were rejected. sign in again to reconnect.`}
          </p>
        )}

        <div className="flex items-center gap-2">
          <ProviderButtons
            ready={ready}
            onSignIn={onSignIn}
            onChangeModel={() => editor.setEditing("model")}
          />
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button
                variant="outline"
                size="icon-sm"
                aria-label="more actions"
              >
                <MoreHorizontal className="size-4" />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              {ready && provider.kind !== "openrouter" && (
                <DropdownMenuItem onClick={() => editor.setEditing("context")}>
                  <SlidersHorizontal className="size-4" />
                  change context
                </DropdownMenuItem>
              )}
              <DropdownMenuItem
                variant="destructive"
                onClick={() => setSignOutOpen(true)}
              >
                <LogOut className="size-4" />
                sign out
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        </div>
      </CardContent>

      <ProviderDialogs editor={editor} provider={provider} />

      <SignOutDialog
        open={signOutOpen}
        onClose={() => {
          setSignOutOpen(false);
          editor.clearError();
        }}
        applying={applying}
        error={error}
        name={name}
        onConfirm={() => void handleSignOut()}
      />
    </Card>
  );
}
