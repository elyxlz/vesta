import {
  createContext,
  use,
  useCallback,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from "react";
import { AppState } from "react-native";
import { useQueryClient } from "@tanstack/react-query";
import { connectWithKey, resumeGatewaySession } from "@/api/auth";
import { createApiClient, type ApiClient } from "@/api/client";
import { parseConnectLink } from "@/api/connection-link";
import type { ConnectionConfig } from "@vesta/core";
import {
  clearConnection as clearStoredConnection,
  readConnection,
  writeConnection,
} from "@/storage/connection";
import type { RecentGateway } from "@/storage/recent-gateway-model";
import {
  forgetRecentGateway as forgetStoredRecentGateway,
  readRecentGatewayCredential,
  readRecentGateways,
  saveRecentGateway,
} from "@/storage/recent-gateways";
import {
  createConnectionStore,
  rotatedStoredConnection,
} from "@/session/session-model";

type SessionStatus = "booting" | "disconnected" | "connected";

interface SessionValue {
  status: SessionStatus;
  connection: ConnectionConfig | null;
  // What per-gateway state is keyed by; see `connectionKeyOf`.
  connectionKey: string | null;
  // The gateway refused this device's session, so the connect screen says why the user is there.
  sessionEnded: boolean;
  api: ApiClient;
  recentGateways: RecentGateway[] | null;
  refreshAccessToken: () => Promise<boolean>;
  connectLink: (link: string) => Promise<void>;
  connectRecentGateway: (id: string) => Promise<void>;
  forgetRecentGateway: (id: string) => Promise<void>;
  disconnect: () => Promise<void>;
}

const SessionContext = createContext<SessionValue | null>(null);

export function SessionProvider({ children }: { children: ReactNode }) {
  const queryClient = useQueryClient();
  const [status, setStatus] = useState<SessionStatus>("booting");
  const [connection, setConnection] = useState<ConnectionConfig | null>(null);
  const [connectionKey, setConnectionKey] = useState<string | null>(null);
  const [sessionEnded, setSessionEnded] = useState(false);
  const [recentGateways, setRecentGateways] = useState<RecentGateway[] | null>(
    null,
  );
  const [connectionStore] = useState(createConnectionStore);

  // Shows what the store holds now, so the connection and its key always move together.
  const publish = useCallback(() => {
    const current = connectionStore.read();
    setConnection(current);
    setConnectionKey(connectionStore.key());
    setStatus(current ? "connected" : "disconnected");
  }, [connectionStore]);

  const rememberGateway = useCallback(
    (
      next: ConnectionConfig,
      options: { connectKey?: string; touch: boolean },
    ) => {
      void saveRecentGateway(next, options)
        .then(setRecentGateways)
        .catch((cause: unknown) =>
          console.warn("Could not save recent gateway:", cause),
        );
    },
    [],
  );

  const rotateConnection = useCallback(
    async (next: ConnectionConfig): Promise<void> => {
      await writeConnection(next);
      connectionStore.write(next);
      publish();
      rememberGateway(next, { touch: false });
    },
    [connectionStore, publish, rememberGateway],
  );

  // A connect by the user drops every answer the last credential got, on the same gateway too.
  const signIn = useCallback(
    async (next: ConnectionConfig, connectKey?: string): Promise<void> => {
      await writeConnection(next);
      queryClient.clear();
      connectionStore.signIn(next);
      setSessionEnded(false);
      publish();
      rememberGateway(next, { connectKey, touch: true });
    },
    [connectionStore, publish, queryClient, rememberGateway],
  );

  const disconnect = useCallback(async (): Promise<void> => {
    queryClient.clear();
    connectionStore.write(null);
    setSessionEnded(false);
    publish();
    await clearStoredConnection();
  }, [connectionStore, publish, queryClient]);

  const endSession = useCallback(async (): Promise<void> => {
    const cleared = disconnect();
    setSessionEnded(true);
    await cleared;
  }, [disconnect]);

  const api = useMemo(
    () =>
      createApiClient({
        getConnection: () => connectionStore.read(),
        getConnectionKey: () => connectionStore.key(),
        onConnectionChange: rotateConnection,
        onSessionExpired: endSession,
      }),
    [connectionStore, endSession, rotateConnection],
  );

  useEffect(() => {
    let active = true;

    const restoreSession = async () => {
      let stored: ConnectionConfig | null = null;
      try {
        stored = await readConnection();
      } catch (cause) {
        console.warn("Could not load the active gateway:", cause);
      }
      if (!active) return;

      connectionStore.write(stored);
      publish();

      try {
        const recent = stored
          ? await saveRecentGateway(stored, { touch: false })
          : await readRecentGateways();
        if (active) setRecentGateways(recent);
      } catch (cause) {
        console.warn("Could not load recent gateways:", cause);
        if (active) setRecentGateways([]);
      }
    };

    void restoreSession();
    return () => {
      active = false;
    };
  }, [connectionStore, publish]);

  // The background device-context poll may refresh the session and write SecureStore while the app
  // is suspended; adopt those tokens on foreground so the next in-app refresh presents the live one.
  useEffect(() => {
    const adopt = async () => {
      const rotated = rotatedStoredConnection(
        connectionStore.read(),
        await readConnection(),
      );
      if (!rotated) return;
      connectionStore.write(rotated);
      publish();
    };
    const sub = AppState.addEventListener("change", (state) => {
      if (state === "active") void adopt();
    });
    return () => sub.remove();
  }, [connectionStore, publish]);

  const connectLink = useCallback(
    async (link: string): Promise<void> => {
      const parsed = parseConnectLink(link);
      if (!parsed.ok) throw new Error(parsed.message);
      await signIn(await connectWithKey(parsed.url, parsed.key), parsed.key);
    },
    [signIn],
  );

  const connectRecentGateway = useCallback(
    async (id: string): Promise<void> => {
      const credential = await readRecentGatewayCredential(id);
      if (!credential) {
        setRecentGateways(await forgetStoredRecentGateway(id));
        throw new Error("This saved gateway is no longer available.");
      }
      let next = credential.connection;
      if (credential.connectKey && !credential.connection.hosted) {
        next = await connectWithKey(
          credential.connection.url,
          credential.connectKey,
        );
      } else {
        next = await resumeGatewaySession(credential.connection);
      }
      await signIn(next, credential.connectKey);
    },
    [signIn],
  );

  const forgetRecentGateway = useCallback(async (id: string): Promise<void> => {
    setRecentGateways(await forgetStoredRecentGateway(id));
  }, []);

  const value = useMemo<SessionValue>(
    () => ({
      status,
      connection,
      connectionKey,
      sessionEnded,
      api,
      recentGateways,
      refreshAccessToken: api.forceRefresh,
      connectLink,
      connectRecentGateway,
      forgetRecentGateway,
      disconnect,
    }),
    [
      status,
      connection,
      connectionKey,
      sessionEnded,
      api,
      recentGateways,
      connectLink,
      connectRecentGateway,
      forgetRecentGateway,
      disconnect,
    ],
  );

  return (
    <SessionContext.Provider value={value}>{children}</SessionContext.Provider>
  );
}

export function useSession(): SessionValue {
  const value = use(SessionContext);
  if (!value) throw new Error("useSession must be used within SessionProvider");
  return value;
}
