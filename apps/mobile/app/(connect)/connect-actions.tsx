import { useRouter } from "expo-router";
import { StyleSheet } from "react-native";
import { SESSION_ENDED } from "@/api/connection-link";
import { AuthSheet } from "@/components/auth-sheet";
import { Button } from "@/components/ui/Button";
import { Text } from "@/components/ui/Typography";
import { usePreferences } from "@/preferences/PreferencesProvider";
import { useSession } from "@/session/SessionProvider";

export default function ConnectActionsScreen() {
  const router = useRouter();
  const { recentGateways, sessionEnded } = useSession();
  const { colors } = usePreferences();
  const hasRecentGateways = Boolean(recentGateways?.length);

  return (
    <AuthSheet gap={10}>
      {sessionEnded ? (
        <Text
          accessibilityRole="alert"
          style={[styles.notice, { color: colors.secondaryText }]}
        >
          {SESSION_ENDED}
        </Text>
      ) : null}
      <Button
        accessibilityLabel="Connect to Vesta"
        onPress={() => router.push("/connect-link")}
      >
        Connect to Vesta
      </Button>
      {hasRecentGateways ? (
        <Button
          variant="secondary"
          accessibilityLabel="Recent gateways"
          onPress={() => router.push("/recent-gateways")}
        >
          Recent gateways
        </Button>
      ) : null}
    </AuthSheet>
  );
}

const styles = StyleSheet.create({
  notice: {
    fontSize: 15,
    lineHeight: 21,
    textAlign: "center",
    marginBottom: 10,
  },
});
