import { useState } from "react";
import { StyleSheet, View } from "react-native";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import {
  guestChatLine,
  hostSignInLine,
  resolveProviderIdentity,
  signOutProvider,
} from "@vesta/core";
import { useAgent } from "@/agent/AgentProvider";
import {
  useOpenProviderStep,
  useProviderResource,
} from "@/agent/settings/provider-actions";
import { useProviderDraft } from "@/agent/settings/provider-draft";
import {
  contextLabel,
  contextPolicyToOffer,
} from "@/agent/settings/provider-model";
import { ProviderChoiceList } from "@/agent/settings/provider-steps";
import { ConfirmDialog } from "@/components/confirm-dialog";
import { useToast } from "@/components/native-toast";
import { ProviderLogo } from "@/components/ProviderLogo";
import { FormRow, FormSection } from "@/components/ui/Form";
import { FormSectionSkeleton } from "@/components/ui/form-section-skeleton";
import { EmptyState, ErrorState } from "@/components/ui/States";
import { useRoster } from "@/session/RosterProvider";
import { useSession } from "@/session/SessionProvider";

// An agent that needs a provider opens straight on the provider choice. A signed-in agent shows
// what it runs on, and each row pushes the one step that changes it. A guest
// gets the model and the context window alone. On a gateway set up for guests, sign-in is done on the
// host, so its operator changes no provider here.
export function ProviderSection() {
  const queryClient = useQueryClient();
  const { api } = useSession();
  const { name } = useAgent();
  const { access, servesGuests } = useRoster();
  const guest = access === "guest";
  const { showError } = useToast();
  const { resource, signedInKind } = useProviderResource();
  const { start } = useProviderDraft();
  const openStep = useOpenProviderStep();
  const [confirmingSignOut, setConfirmingSignOut] = useState(false);
  const signOut = useMutation({
    mutationFn: () => signOutProvider(api, name),
    onSuccess: () =>
      void queryClient.invalidateQueries({ queryKey: ["provider", name] }),
    onError: (error) => showError(error, "Could not sign out"),
  });

  if (resource.isLoading) {
    return (
      <FormSectionSkeleton
        title={guest ? undefined : "Provider"}
        rows={guest ? 2 : 3}
        label={guest ? "Loading model" : "Loading provider"}
      />
    );
  }
  const provider = resource.data?.provider;
  const catalog = resource.data?.catalog;
  if (!provider || !catalog) {
    return (
      <ErrorState
        message={
          guest ? "Could not load the model." : "Could not load the provider."
        }
        retry={() => void resource.refetch()}
      />
    );
  }

  if (signedInKind === null) {
    if (guest || servesGuests) {
      return (
        <EmptyState
          title="Not available right now"
          detail={
            guest
              ? guestChatLine(name, "not_authenticated", null)
              : hostSignInLine(name)
          }
        />
      );
    }
    return (
      <ProviderChoiceList
        catalog={catalog}
        onPick={(kind) => {
          start(kind);
          openStep("sign-in");
        }}
      />
    );
  }

  const entry = catalog.providers[signedInKind];
  const policy = contextPolicyToOffer(
    signedInKind,
    entry,
    provider.model ?? entry?.default_model ?? "",
  );
  const identity = resolveProviderIdentity(provider, catalog);
  return (
    <View style={styles.summary}>
      <FormSection>
        {guest ? null : (
          <FormRow
            leading={<ProviderLogo kind={signedInKind} size={24} />}
            label="Provider"
            value={identity?.providerName ?? signedInKind}
            onPress={servesGuests ? undefined : () => openStep("choose")}
          />
        )}
        <FormRow
          label="Model"
          value={identity?.modelName ?? "Default"}
          onPress={() => openStep("model", true)}
        />
        {policy ? (
          <FormRow
            label="Context window"
            value={contextLabel(
              provider.max_context_tokens ?? policy.default,
              policy,
            )}
            onPress={() => openStep("context", true)}
          />
        ) : null}
      </FormSection>
      {guest ? null : (
        <FormSection>
          <FormRow
            label="Sign out"
            icon="log-out-outline"
            destructive
            onPress={() => setConfirmingSignOut(true)}
          />
        </FormSection>
      )}
      <ConfirmDialog
        visible={confirmingSignOut}
        title="Sign out of the provider?"
        message={`${name} stops responding until a provider is connected again.`}
        confirmLabel="Sign out"
        destructive
        onConfirm={() => {
          setConfirmingSignOut(false);
          signOut.mutate();
        }}
        onDismiss={() => setConfirmingSignOut(false)}
      />
    </View>
  );
}

const styles = StyleSheet.create({
  summary: { gap: 24 },
});
