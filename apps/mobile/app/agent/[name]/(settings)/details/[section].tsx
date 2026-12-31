import type { ComponentType } from "react";
import { StyleSheet } from "react-native";
import { useLocalSearchParams } from "expo-router";
import { SheetTitle } from "@/components/sheet-title";
import { BackupsSection } from "@/agent/settings/BackupsSection";
import { FilesSection } from "@/agent/settings/FilesSection";
import { RenameAgentPanel } from "@/agent/settings/rename-agent-panel";
import { HostAccessSection } from "@/agent/settings/HostAccessSection";
import { NotificationsSection } from "@/agent/settings/NotificationsSection";
import { ProviderSection } from "@/agent/settings/ProviderSection";
import {
  findSection,
  sectionOpenToGuest,
  sectionTitle,
  type AgentSettingsSectionKey,
} from "@/agent/settings/sections-model";
import { VoiceSection } from "@/agent/settings/VoiceSection";
import { Screen } from "@/components/layout/Screen";
import { NativeSheetCloseButton } from "@/components/native-sheet-close-button";
import { SheetChrome } from "@/components/sheet-chrome";
import { Text } from "@/components/ui/Typography";
import { usePreferences } from "@/preferences/PreferencesProvider";
import { RouteExit } from "@/session/operator-only";
import { useRoster } from "@/session/RosterProvider";

const SECTION_CONTENT: Record<AgentSettingsSectionKey, ComponentType> = {
  name: RenameAgentPanel,
  provider: ProviderSection,
  voice: VoiceSection,
  notifications: NotificationsSection,
  files: FilesSection,
  "host-access": HostAccessSection,
  backups: BackupsSection,
};

export default function AgentDetailScreen() {
  const parameters = useLocalSearchParams<{ section?: string }>();
  const { colors } = usePreferences();
  const section =
    typeof parameters.section === "string" ? parameters.section : "general";
  const { access, servesGuests } = useRoster();
  const found = findSection(section);
  // General was folded into Settings, and a guest has no page for an operator's section, so both
  // links end on Settings.
  if (section === "general") return <RouteExit />;
  if (access === undefined) return null;
  if (access === "guest" && (!found || !sectionOpenToGuest(found))) {
    return <RouteExit />;
  }
  if (servesGuests && section === "host-access") return <RouteExit />;
  const title = sectionTitle(section, access);
  const Section = found ? SECTION_CONTENT[found.key] : null;
  return (
    <>
      {process.env.EXPO_OS === "ios" ? (
        <>
          <SheetTitle>{title}</SheetTitle>
          <NativeSheetCloseButton accessibilityLabel={`Close ${title}`} />
        </>
      ) : null}
      <SheetChrome title={title} closeLabel={`Close ${title}`} />
      <Screen contentStyle={styles.content}>
        {Section ? (
          <Section />
        ) : (
          <Text style={[styles.unknown, { color: colors.secondaryText }]}>
            This settings section does not exist.
          </Text>
        )}
      </Screen>
    </>
  );
}

const styles = StyleSheet.create({
  content: { paddingBottom: 80 },
  unknown: { textAlign: "center", padding: 30 },
});
