import { use, useState } from "react";
import { Linking, StyleSheet, View } from "react-native";
import { LoadingSpinner } from "@/components/loading-spinner";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useRouter } from "expo-router";
import {
  checkForGatewayUpdate,
  splitSelfDevice,
  triggerGatewayRestart,
  triggerGatewayUpdate,
  type DeviceInfo,
  type ReleaseChannel,
  GatewayEndpointInfo,
  GatewaySettings,
} from "@vesta/core";
import {
  fetchGatewayInfo,
  fetchGatewaySettings,
  updateGatewaySettings,
} from "@vesta/core";
import { Screen } from "@/components/layout/Screen";
import { ConfirmDialog } from "@/components/confirm-dialog";
import { NativeSheetCloseButton } from "@/components/native-sheet-close-button";
import { SheetChrome } from "@/components/sheet-chrome";
import { useToast } from "@/components/native-toast";
import { OptionPicker } from "@/components/option-picker";
import type { OptionPickerOption } from "@/components/option-picker.types";
import {
  SegmentedControl,
  type SegmentedOption,
} from "@/components/ui/segmented-control";
import { AppearancePreview } from "@/components/appearance-preview";
import { Button, ButtonGroup } from "@/components/ui/Button";
import { Card } from "@/components/ui/Card";
import {
  FormGroup,
  FormRow,
  FormSection,
  SwitchRow,
} from "@/components/ui/Form";
import { Text } from "@/components/ui/Typography";
import { ControllerContext } from "@/controller/context";
import { requestLocationSharing } from "@/device-context/location-consent";
import { unregisterCurrentMobileDevice } from "@/notifications/PushCoordinator";
import {
  usePreferences,
  type ThemePreference,
} from "@/preferences/PreferencesProvider";
import { usePrivacy } from "@/privacy/privacy-provider";
import { lastSeenLabel, titleCaseChannel } from "@/session/device-label-model";
import { useRoster } from "@/session/RosterProvider";
import { useSession } from "@/session/SessionProvider";

const themeOptions: readonly SegmentedOption<ThemePreference>[] = [
  {
    value: "system",
    label: "System",
    preview: <AppearancePreview theme="system" />,
  },
  {
    value: "light",
    label: "Light",
    preview: <AppearancePreview theme="light" />,
  },
  { value: "dark", label: "Dark", preview: <AppearancePreview theme="dark" /> },
];
const channelOptions: readonly OptionPickerOption<ReleaseChannel>[] = [
  { value: "stable", label: "Stable" },
  { value: "beta", label: "Beta" },
];
type ActivePicker = "channel" | null;
type ActiveConfirm =
  "restart" | "disconnect" | "location-settings" | "location-always" | null;
type GatewayQueryData = {
  info: GatewayEndpointInfo;
  settings: GatewaySettings;
};

// The device's reported place and zone, falling back to the gateway's IP-derived location.
function deviceContextLine(device: DeviceInfo): string | undefined {
  const place = device.position?.place;
  const placeLabel =
    place && (place.city ?? place.region)
      ? [place.city ?? place.region, place.country].filter(Boolean).join(", ")
      : undefined;
  const parts = [placeLabel, device.timezone].filter(
    (part): part is string => typeof part === "string" && part.length > 0,
  );
  return parts.length > 0 ? parts.join(" · ") : undefined;
}

export default function SettingsScreen() {
  const router = useRouter();
  const queryClient = useQueryClient();
  const session = useSession();
  const roster = useRoster();
  const operator = roster.access === "operator";
  const controller = use(ControllerContext);
  const { self: thisDevice, others: otherDevices } = splitSelfDevice(
    roster.devices,
    controller?.getDevice()?.id ?? null,
  );
  const preferences = usePreferences();
  const colors = preferences.colors;
  const privacy = usePrivacy();
  const { showError } = useToast();
  const gatewayQueryKey = ["gateway", session.connection?.url] as const;
  const [privacySaving, setPrivacySaving] = useState(false);
  const [activePicker, setActivePicker] = useState<ActivePicker>(null);
  const [activeConfirm, setActiveConfirm] = useState<ActiveConfirm>(null);
  const gateway = useQuery({
    queryKey: gatewayQueryKey,
    queryFn: async () => {
      const [info, settings] = await Promise.all([
        fetchGatewayInfo(session.api),
        fetchGatewaySettings(session.api),
      ]);
      return { info, settings };
    },
    enabled: session.status === "connected" && operator,
  });
  // The check just asks vestad to refresh; the fresh updateAvailable/latestVersion land in the
  // replica (roster) as a /sync gateway delta, so the UI reads them from there, never the POST body.
  const updateCheck = useMutation({
    mutationFn: () => checkForGatewayUpdate(session.api),
    onError: (error) => showError(error, "Could not check for updates"),
  });
  const gatewayUpdate = useMutation({
    mutationFn: () => triggerGatewayUpdate(session.api),
    onError: (error) => showError(error, "Could not update the gateway"),
  });
  // A restart drops every agent connection briefly like an update; the live socket self-heals on
  // its own once the gateway comes back, so nothing forces a reconnect here.
  const gatewayRestart = useMutation({
    mutationFn: () => triggerGatewayRestart(session.api),
    onError: (error) => showError(error, "Could not restart the gateway"),
  });
  const gatewaySettings = useMutation({
    mutationFn: (
      patch: Partial<Pick<GatewaySettings, "auto_update" | "channel">>,
    ) => updateGatewaySettings(session.api, patch),
    onMutate: async (patch) => {
      await queryClient.cancelQueries({ queryKey: gatewayQueryKey });
      const previous =
        queryClient.getQueryData<GatewayQueryData>(gatewayQueryKey);
      queryClient.setQueryData<GatewayQueryData>(gatewayQueryKey, (current) =>
        current
          ? {
              ...current,
              settings: { ...current.settings, ...patch },
            }
          : current,
      );
      return { previous };
    },
    onError: (error, _patch, context) => {
      if (context?.previous) {
        queryClient.setQueryData(gatewayQueryKey, context.previous);
      }
      showError(error, "Could not update the gateway");
    },
    onSuccess: (settings, patch) => {
      queryClient.setQueryData<GatewayQueryData>(gatewayQueryKey, (current) =>
        current ? { ...current, settings } : current,
      );
      if (patch.channel) {
        void checkForGatewayUpdate(session.api).catch((error: unknown) =>
          console.warn("[settings] update check failed:", error),
        );
      }
    },
    onSettled: () =>
      queryClient.invalidateQueries({ queryKey: gatewayQueryKey }),
  });
  const updateAvailable = roster.updateAvailable;
  const gatewayControlsDisabled =
    !gateway.data || !roster.reachable || gatewaySettings.isPending;

  const confirmGatewayRestart = () => {
    setActiveConfirm("restart");
  };

  const selectTheme = (theme: ThemePreference) => {
    void preferences.update({ theme });
  };

  const changeAppLock = async (enabled: boolean) => {
    setPrivacySaving(true);
    try {
      await privacy.setAppLockEnabled(enabled);
    } catch (error) {
      showError(error, "App Lock is unavailable");
    } finally {
      setPrivacySaving(false);
    }
  };

  const changeShareLocation = async (enabled: boolean) => {
    try {
      // The OS prompts once per install; any answer after that is changed in system settings.
      const grant = enabled ? await requestLocationSharing() : "denied";
      if (enabled && grant === "denied") {
        setActiveConfirm("location-settings");
        return;
      }
      await preferences.update({ shareLocation: enabled });
      if (grant === "when-in-use") setActiveConfirm("location-always");
    } catch (error) {
      showError(error, "Location sharing is unavailable");
    }
  };

  const selectReleaseChannel = (channel: ReleaseChannel) => {
    setActivePicker(null);
    if (channel !== gateway.data?.settings.channel) {
      gatewaySettings.mutate({ channel });
    }
  };

  return (
    <>
      <SheetChrome title="Settings" closeLabel="Close settings" />
      <Screen contentStyle={styles.content}>
        <NativeSheetCloseButton
          accessibilityLabel="Close settings"
          visibleFromDetentIndex={1}
        />
        <OptionPicker
          visible={activePicker === "channel"}
          title="Release channel"
          message="Beta gives you new features early. Stable waits until they are ready for everyone."
          options={channelOptions}
          selectedValue={gateway.data?.settings.channel}
          onSelect={selectReleaseChannel}
          onDismiss={() => setActivePicker(null)}
        />
        <ConfirmDialog
          visible={activeConfirm === "restart"}
          title="Restart gateway?"
          message="Agent connections drop briefly and reconnect on their own."
          confirmLabel="Restart"
          onConfirm={() => {
            setActiveConfirm(null);
            gatewayRestart.mutate();
          }}
          onDismiss={() => setActiveConfirm(null)}
        />
        <ConfirmDialog
          visible={activeConfirm === "location-settings"}
          title="Location is off for Vesta"
          message="Allow location for Vesta in Settings to share where you are."
          confirmLabel="Open Settings"
          onConfirm={() => {
            setActiveConfirm(null);
            void Linking.openSettings();
          }}
          onDismiss={() => setActiveConfirm(null)}
        />
        <ConfirmDialog
          visible={activeConfirm === "location-always"}
          title="Share location in the background?"
          message="Vesta knows where you are while the app is open. Set Location to Always in Settings to keep sharing when it is closed."
          confirmLabel="Open Settings"
          onConfirm={() => {
            setActiveConfirm(null);
            void Linking.openSettings();
          }}
          onDismiss={() => setActiveConfirm(null)}
        />
        <ConfirmDialog
          visible={activeConfirm === "disconnect"}
          title="Disconnect from Vesta?"
          message="You can reconnect with your gateway link at any time."
          confirmLabel="Disconnect"
          destructive
          onConfirm={() => {
            setActiveConfirm(null);
            void unregisterCurrentMobileDevice(session.api)
              .catch(() => undefined)
              .then(() => session.disconnect())
              .then(() => router.replace("/connect"));
          }}
          onDismiss={() => setActiveConfirm(null)}
        />
        <FormSection title="Privacy">
          <SwitchRow
            label="App Lock"
            detail={`Require ${privacy.authenticationName} when returning to Vesta.`}
            value={privacy.appLockEnabled}
            disabled={!privacy.hydrated || privacySaving}
            onValueChange={(value) => void changeAppLock(value)}
          />
          <SwitchRow
            label="Share device location"
            detail="Let Vesta know where you are, to help you wherever you go."
            value={preferences.shareLocation}
            onValueChange={(value) => void changeShareLocation(value)}
          />
        </FormSection>

        <FormGroup>
          <FormSection title="Notifications">
            <SwitchRow
              label="Allow notifications"
              detail="Hear from Vesta even when the app is closed."
              value={preferences.remoteNotifications}
              onValueChange={(value) =>
                void preferences.update({ remoteNotifications: value })
              }
            />
          </FormSection>

          <FormSection>
            <SwitchRow
              label="Chat replies"
              detail="Get notified when Vesta replies."
              value={
                preferences.remoteNotifications && preferences.pushChatReplies
              }
              disabled={!preferences.remoteNotifications}
              onValueChange={(value) =>
                void preferences.update({ pushChatReplies: value })
              }
            />
            <SwitchRow
              label="Show message content"
              detail="Preview the message on your lock screen."
              value={
                preferences.remoteNotifications &&
                preferences.pushChatReplies &&
                preferences.notificationPreviews
              }
              disabled={
                !preferences.remoteNotifications || !preferences.pushChatReplies
              }
              onValueChange={(value) =>
                void preferences.update({ notificationPreviews: value })
              }
            />
          </FormSection>
        </FormGroup>

        <FormGroup>
          <FormSection title="Gateway">
            <FormRow
              label="Status"
              value={roster.reachable ? "connected" : "reconnecting"}
            />
            {operator ? (
              <FormRow
                label="Host"
                value={
                  session.connection
                    ? new URL(session.connection.url).hostname
                    : ""
                }
              />
            ) : null}
            <FormRow
              label="Version"
              value={roster.gatewayVersion ?? "unknown"}
            />
            {operator ? (
              <>
                <FormRow
                  label="Release channel"
                  detail="Choose Stable releases or opt into prerelease builds."
                  value={titleCaseChannel(gateway.data?.settings.channel)}
                  trailing={
                    gatewaySettings.isPending &&
                    gatewaySettings.variables?.channel ? (
                      <LoadingSpinner size="small" />
                    ) : undefined
                  }
                  onPress={
                    gatewayControlsDisabled
                      ? undefined
                      : () => setActivePicker("channel")
                  }
                />
                <SwitchRow
                  label="Automatic updates"
                  detail="Install new gateway releases automatically in the background."
                  value={gateway.data?.settings.auto_update ?? false}
                  disabled={gatewayControlsDisabled}
                  onValueChange={(auto_update) =>
                    gatewaySettings.mutate({ auto_update })
                  }
                />
              </>
            ) : null}
          </FormSection>
          <FormSection
            actions={
              <ButtonGroup>
                {!operator ? null : updateAvailable ? (
                  <Card style={styles.updateCard}>
                    <View style={styles.updateCardText}>
                      <Text
                        family="heading"
                        style={[styles.updateTitle, { color: colors.text }]}
                      >
                        Update available
                      </Text>
                      <Text
                        style={[styles.updateVersion, { color: colors.accent }]}
                      >
                        {roster.latestVersion
                          ? `v${roster.latestVersion}`
                          : "New version"}
                      </Text>
                      <Text
                        style={[
                          styles.updateNote,
                          { color: colors.secondaryText },
                        ]}
                      >
                        Agents will briefly restart.
                      </Text>
                    </View>
                    <Button
                      variant="primary"
                      size="large"
                      loading={gatewayUpdate.isPending}
                      onPress={() => gatewayUpdate.mutate()}
                    >
                      Update
                    </Button>
                  </Card>
                ) : (
                  <Button
                    variant="card"
                    loading={updateCheck.isPending}
                    onPress={() => updateCheck.mutate()}
                  >
                    {updateCheck.isPending
                      ? "Checking for updates"
                      : updateCheck.isError
                        ? "Retry update check"
                        : updateCheck.isSuccess
                          ? "Check again for updates"
                          : "Check for updates"}
                  </Button>
                )}
                {operator ? (
                  <Button
                    variant="card"
                    onPress={() => router.push("/gateway-logs")}
                  >
                    View gateway logs
                  </Button>
                ) : null}
                <Button
                  variant="card"
                  onPress={() => router.push("/switch-gateway")}
                >
                  Switch gateway
                </Button>
                {operator ? (
                  <Button
                    variant="card"
                    loading={gatewayRestart.isPending}
                    onPress={confirmGatewayRestart}
                  >
                    Restart gateway
                  </Button>
                ) : null}
              </ButtonGroup>
            }
          />
        </FormGroup>

        {roster.devices.length > 0 ? (
          <FormSection title="Devices">
            {thisDevice ? (
              <FormRow
                key={thisDevice.id}
                label={thisDevice.descriptor ?? "Unnamed device"}
                labelNote="This device"
                detail={deviceContextLine(thisDevice)}
                value={
                  thisDevice.present
                    ? "present now"
                    : lastSeenLabel(thisDevice.lastSeen)
                }
                valueTone={thisDevice.present ? "positive" : undefined}
              />
            ) : null}
            {otherDevices.map((device) => (
              <FormRow
                key={device.id}
                label={device.descriptor ?? "Unnamed device"}
                detail={deviceContextLine(device)}
                value={
                  device.present
                    ? "present now"
                    : lastSeenLabel(device.lastSeen)
                }
                valueTone={device.present ? "positive" : undefined}
              />
            ))}
          </FormSection>
        ) : null}

        <FormSection title="Appearance">
          <View style={styles.appearanceRow}>
            <SegmentedControl
              accessibilityLabel="Appearance"
              options={themeOptions}
              selectedValue={preferences.theme}
              onSelect={selectTheme}
            />
          </View>
        </FormSection>

        <FormSection
          title="Support"
          actions={
            <>
              <Button variant="card" onPress={() => router.push("/debug")}>
                Diagnostics
              </Button>
              <Button variant="card" onPress={() => router.push("/whats-new")}>
                What’s new
              </Button>
            </>
          }
        />

        <FormSection
          actions={
            <Button
              variant="cardDanger"
              onPress={() => {
                setActiveConfirm("disconnect");
              }}
            >
              Disconnect
            </Button>
          }
        />
      </Screen>
    </>
  );
}

const styles = StyleSheet.create({
  appearanceRow: { paddingVertical: 10 },
  content: { gap: 24 },
  updateCard: { gap: 16 },
  updateCardText: { gap: 2 },
  updateTitle: { fontSize: 17, fontWeight: "600" },
  updateVersion: { fontSize: 15, fontWeight: "600" },
  updateNote: { fontSize: 13, marginTop: 4 },
});
