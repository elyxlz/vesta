import { use, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import {
  createBackup,
  deleteAgent,
  getProvider,
  hostSignInLine,
  resolveProviderIdentity,
  restartAgent,
  startAgent,
  stopAgent,
} from "@vesta/core";
import { useAgentRequest } from "@vesta/core/react";
import { Pressable, StyleSheet } from "react-native";
import { useRouter } from "expo-router";
import { useAgent } from "@/agent/AgentProvider";
import { sectionTitle } from "@/agent/settings/sections-model";
import { AgentTechnicalDetails } from "@/agent/settings/agent-technical-details";
import {
  agentActionRequest,
  type AgentAction,
} from "@/agent/agent-action-model";
import { ControllerContext } from "@/controller/context";
import { AgentIdentityCard } from "@/components/agent-identity-card";
import { ProviderPill } from "@/components/ProviderPill";
import { Screen } from "@/components/layout/Screen";
import { ConfirmDialog } from "@/components/confirm-dialog";
import { NativeSheetCloseButton } from "@/components/native-sheet-close-button";
import { SheetChrome } from "@/components/sheet-chrome";
import { useToast } from "@/components/native-toast";
import { Button, ButtonGroup } from "@/components/ui/Button";
import {
  FormGroup,
  FormRow,
  FormSection,
  SwitchRow,
} from "@/components/ui/Form";
import { Text } from "@/components/ui/Typography";
import { usePreferences } from "@/preferences/PreferencesProvider";
import { useRoster } from "@/session/RosterProvider";
import { useSession } from "@/session/SessionProvider";

function AgentSettingsContent() {
  const router = useRouter();
  const queryClient = useQueryClient();
  const { api } = useSession();
  const { name, agent, activityState } = useAgent();
  const { access, servesGuests } = useRoster();
  const operator = access === "operator";
  const preferences = usePreferences();
  const { colors } = preferences;
  const { showError } = useToast();
  const [confirmingDelete, setConfirmingDelete] = useState(false);
  const stopped = agent?.status === "stopped";
  // This client's own request on the agent: held from the tap until the gateway answers and shown
  // on the orb app-wide; after that the roster carries the move. Work vestad is running counts
  // even when this phone did not start it.
  const controller = use(ControllerContext);
  const { request } = useAgentRequest(controller, name);
  const busy = request !== "idle" || (agent?.operation ?? null) !== null;
  const providerResource = useQuery({
    queryKey: ["provider", name],
    queryFn: () => getProvider(api, name),
  });
  const provider = providerResource.data?.provider ?? null;
  const providerIdentity = resolveProviderIdentity(
    provider,
    providerResource.data?.catalog,
  );
  // Only a loaded answer can say the agent needs a provider, so a slow fetch never flashes it.
  const needsProvider = provider !== null && providerIdentity === null;
  const action = useMutation({
    mutationFn: async (operation: AgentAction) => {
      if (operation === "start") await startAgent(api, name);
      if (operation === "stop") await stopAgent(api, name);
      if (operation === "restart") await restartAgent(api, name);
      if (operation === "backup") await createBackup(api, name);
      if (operation === "delete") await deleteAgent(api, name);
      return operation;
    },
    onMutate: (operation) => {
      controller?.requests.set(name, agentActionRequest(operation));
    },
    // A delete hands off to the agent's disappearance, not to a new status: it holds "deleting"
    // until the controller drops the request when the agent leaves the roster.
    onSuccess: (operation) => {
      void queryClient.invalidateQueries({ queryKey: ["backups", name] });
      if (operation === "delete") {
        router.replace("/");
        return;
      }
      controller?.requests.clear(name);
    },
    onError: (error) => {
      controller?.requests.set(
        name,
        "idle",
        error instanceof Error ? error.message : "The action failed",
      );
      showError(error, "The action failed");
    },
  });
  const starting = action.variables === "start";
  const open = (section: string) =>
    router.push({
      pathname: "/agent/[name]/details/[section]",
      params: { name, section },
    });
  const openPage = (page: "notifications" | "logs") =>
    router.push({
      pathname:
        page === "notifications"
          ? "/agent/[name]/notifications"
          : "/agent/[name]/logs",
      params: { name },
    });

  return (
    <Screen contentStyle={styles.content}>
      <AgentIdentityCard
        name={name}
        status={agent?.status ?? "not_found"}
        activityState={activityState}
        operation={agent?.operation ?? null}
        booting={agent?.booting}
        rateLimited={agent?.rateLimited ?? null}
        caption={
          !operator ? null : providerIdentity ? (
            <Pressable
              accessibilityRole="button"
              accessibilityLabel={`${sectionTitle("provider")}, ${providerIdentity.providerName}`}
              hitSlop={6}
              onPress={() => open("provider")}
              style={({ pressed }) => ({ opacity: pressed ? 0.7 : 1 })}
            >
              <ProviderPill identity={providerIdentity} />
            </Pressable>
          ) : needsProvider && servesGuests ? (
            <Text style={[styles.hostLine, { color: colors.secondaryText }]}>
              {hostSignInLine(name)}
            </Text>
          ) : needsProvider ? (
            <Button icon="flash-outline" onPress={() => open("provider")}>
              {provider?.kind === "none"
                ? "Set up a provider"
                : "Sign in again"}
            </Button>
          ) : null
        }
        style={styles.identityCard}
      />
      <FormGroup>
        {operator || !needsProvider ? (
          <FormSection title="Agent">
            {operator ? (
              <FormRow label="Name" value={name} onPress={() => open("name")} />
            ) : null}
            {needsProvider ? null : (
              <FormRow
                label={sectionTitle("provider", access)}
                onPress={() => open("provider")}
              />
            )}
          </FormSection>
        ) : null}
        <FormSection title={operator || !needsProvider ? undefined : "Agent"}>
          <FormRow
            label={sectionTitle("voice")}
            onPress={() => open("voice")}
          />
        </FormSection>
      </FormGroup>
      <FormGroup>
        <FormSection title="Activity">
          <FormRow
            label="Notifications"
            onPress={() => openPage("notifications")}
          />
        </FormSection>
        {operator ? (
          <>
            <FormSection>
              <FormRow label="Logs" onPress={() => openPage("logs")} />
            </FormSection>
            <AgentTechnicalDetails />
          </>
        ) : null}
      </FormGroup>
      <FormSection title="Pages">
        {servesGuests ? null : (
          <SwitchRow
            label="Dashboard"
            detail="Tasks, reminders, and more."
            value={preferences.showDashboardPage}
            onValueChange={(value) =>
              void preferences.update({ showDashboardPage: value })
            }
          />
        )}
        <SwitchRow
          label="Notifications"
          detail="Everything this agent was told."
          value={preferences.showNotificationsPage}
          onValueChange={(value) =>
            void preferences.update({ showNotificationsPage: value })
          }
        />
        {operator ? (
          <SwitchRow
            label="Logs"
            detail="Live output from this agent."
            value={preferences.showLogsPage}
            onValueChange={(value) =>
              void preferences.update({ showLogsPage: value })
            }
          />
        ) : null}
      </FormSection>
      <FormSection title="Chat">
        <SwitchRow
          label="Natural pacing"
          detail="Let this agent's replies arrive with a more human rhythm."
          value={preferences.naturalChatPacingForAgent(name)}
          onValueChange={(value) =>
            void preferences.setNaturalChatPacingForAgent(name, value)
          }
        />
      </FormSection>
      {operator ? (
        <>
          <FormSection title="Access">
            <FormRow
              label={sectionTitle("files")}
              onPress={() => open("files")}
            />
            {servesGuests ? null : (
              <FormRow
                label={sectionTitle("host-access")}
                onPress={() => open("host-access")}
              />
            )}
          </FormSection>
          <FormSection
            title="Backups"
            actions={
              <ButtonGroup>
                <Button variant="card" onPress={() => open("backups")}>
                  Manage backups
                </Button>
                <Button
                  variant="card"
                  disabled={busy}
                  loading={request === "backing-up"}
                  loadingLabel="Backing up…"
                  onPress={() => action.mutate("backup")}
                >
                  Back up now
                </Button>
              </ButtonGroup>
            }
          />
        </>
      ) : null}
      <FormSection
        actions={
          <ButtonGroup>
            <Button
              variant="card"
              disabled={busy}
              loading={
                request === "stopping" ||
                (request === "starting" && action.variables === "start")
              }
              loadingLabel={starting ? "Starting…" : "Stopping…"}
              onPress={() => action.mutate(stopped ? "start" : "stop")}
            >
              {stopped ? "Start agent" : "Stop agent"}
            </Button>
            <Button
              variant="card"
              disabled={busy}
              loading={request === "starting" && action.variables === "restart"}
              loadingLabel="Restarting…"
              onPress={() => action.mutate("restart")}
            >
              Restart agent
            </Button>
          </ButtonGroup>
        }
      />
      {operator ? (
        <FormSection
          actions={
            <Button
              variant="cardDanger"
              disabled={action.isPending}
              loading={action.isPending && action.variables === "delete"}
              onPress={() => {
                setConfirmingDelete(true);
              }}
            >
              Delete agent
            </Button>
          }
        />
      ) : null}
      <ConfirmDialog
        visible={confirmingDelete}
        title={`Delete ${name}?`}
        message="This permanently deletes the agent and their local state."
        confirmLabel="Delete"
        destructive
        onConfirm={() => {
          setConfirmingDelete(false);
          action.mutate("delete");
        }}
        onDismiss={() => setConfirmingDelete(false)}
      />
    </Screen>
  );
}

export default function AgentSettingsScreen() {
  return (
    <>
      {process.env.EXPO_OS === "ios" ? (
        <NativeSheetCloseButton accessibilityLabel="Close agent settings" />
      ) : null}
      <SheetChrome title="Settings" closeLabel="Close agent settings" />
      <AgentSettingsContent />
    </>
  );
}

const styles = StyleSheet.create({
  content: { gap: 24, paddingBottom: 80 },
  identityCard: { paddingVertical: 20 },
  hostLine: { fontSize: 15, lineHeight: 21, textAlign: "center" },
});
