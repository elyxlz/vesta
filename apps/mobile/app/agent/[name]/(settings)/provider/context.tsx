import { Redirect, useLocalSearchParams } from "expo-router";
import { planContextOptions, planFromCredentials } from "@vesta/core";
import { useAgent } from "@/agent/AgentProvider";
import {
  useFinishSetup,
  useProviderChange,
  useProviderResource,
} from "@/agent/settings/provider-actions";
import { useProviderDraft } from "@/agent/settings/provider-draft";
import { contextPolicyToOffer } from "@/agent/settings/provider-model";
import {
  ContextList,
  ProviderStepScreen,
} from "@/agent/settings/provider-steps";
import { FormSectionSkeleton } from "@/components/ui/form-section-skeleton";
import { RouteExit } from "@/session/operator-only";
import { useRoster } from "@/session/RosterProvider";

// Setup's last step, or a change to the signed-in agent's window. Claude gates the larger
// windows on the plan: setup reads it from the fresh credentials, a change from the agent.
// A guest never sets a provider up, nor does the operator of a gateway set up for guests, so there
// every link is a change.
export default function ProviderContextScreen() {
  const { name } = useAgent();
  const { access, servesGuests } = useRoster();
  const changeOnly = access === "guest" || servesGuests;
  const parameters = useLocalSearchParams<{ change?: string }>();
  const change = changeOnly || parameters.change === "1";
  const { resource, signedInKind } = useProviderResource();
  const { draft } = useProviderDraft();
  const { finish, provision } = useFinishSetup();
  const apply = useProviderChange();
  const kind = change ? signedInKind : draft.kind;
  const provider = resource.data?.provider;
  const model = change ? (provider?.model ?? "") : draft.model;
  const policy =
    kind === null
      ? null
      : contextPolicyToOffer(
          kind,
          resource.data?.catalog.providers[kind],
          model,
        );

  if (access === undefined || (changeOnly && resource.isLoading)) {
    return (
      <ProviderStepScreen title="Context window">
        <FormSectionSkeleton rows={3} label="Loading context windows" />
      </ProviderStepScreen>
    );
  }
  if (kind === null || (resource.data && !policy)) {
    return changeOnly ? (
      <RouteExit />
    ) : (
      <Redirect
        href={{ pathname: "/agent/[name]/provider/choose", params: { name } }}
      />
    );
  }
  const plan = change
    ? (provider?.plan ?? null)
    : kind === "claude" && draft.credentials !== null
      ? planFromCredentials(draft.credentials)
      : null;
  const options = policy ? planContextOptions(policy, plan) : null;
  const pending = change
    ? apply.isPending && apply.variables.type === "context"
      ? apply.variables.tokens
      : null
    : provision.isPending && provision.variables.maxContextTokens !== undefined
      ? provision.variables.maxContextTokens
      : null;

  return (
    <ProviderStepScreen title="Context window">
      {options ? (
        <ContextList
          presets={options.presets}
          selected={
            change
              ? (provider?.max_context_tokens ?? options.initial)
              : options.initial
          }
          pending={pending}
          onPick={(tokens) => {
            if (change) apply.mutate({ type: "context", tokens });
            else finish(model, tokens);
          }}
        />
      ) : null}
    </ProviderStepScreen>
  );
}
