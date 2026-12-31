import { useCallback, useEffect, useState, type ReactNode } from "react";
import { mintConnection } from "@vesta/core";
import { sessionEnded } from "@/api/client";
import {
  clearConnection,
  getConnection,
  initConnection,
  parseConnectKey,
  restoreConnection,
  type ConnectionConfig,
} from "@/lib/connection";
import { rememberGatewayAfterConnect } from "@/lib/recent-gateways";
import { usePreferences } from "@/stores/use-preferences";
import { isRejectedLink, type ConnectNotice } from "./connect-notice";
import { AuthContext } from "./context";

function hasStoredConnection(): boolean {
  return getConnection() !== null;
}

/** Read the one-click connect key that `vestad status` embeds in the URL
 * fragment (`#k=...`), then strip it so the key never lingers in the address
 * bar, history, or a shared screenshot. Fragments are never sent to the
 * server, so the key stays out of request logs. Returns null when absent. */
function consumeConnectKey(): string | null {
  const key = parseConnectKey(window.location.hash);
  if (!key) return null;
  history.replaceState(
    null,
    "",
    window.location.pathname + window.location.search,
  );
  return key;
}

// Exchange a connect key for a session (core owns the wire flow), store it, and remember the
// gateway for the switcher.
async function connectToServer(url: string, apiKey: string): Promise<void> {
  const connection = await mintConnection(
    (input, init) => fetch(input, init),
    url,
    apiKey,
  );
  // A new link can make the user someone else on the same gateway.
  usePreferences.getState().update({ gatewayAccess: null });
  restoreConnection(connection);
  await rememberGatewayAfterConnect(connection);
}

export function AuthProvider({ children }: { children: ReactNode }) {
  const [loading, setLoading] = useState(true);
  const [initialized, setInitialized] = useState(false);
  const [connected, setConnected] = useState(false);
  const [notice, setNotice] = useState<ConnectNotice | null>(null);

  useEffect(() => {
    const init = async () => {
      await initConnection();

      // One-click connect: a key in the URL fragment (from `vestad status`)
      // takes priority so a freshly opened link always re-pairs. Origin is the
      // vestad that served this bundle, which is exactly where the link points.
      const keyFromLink = consumeConnectKey();
      if (keyFromLink) {
        try {
          await connectToServer(window.location.origin, keyFromLink);
          setConnected(true);
          setInitialized(true);
          return;
        } catch (error) {
          // Fall back to a stored session. Without one, the connect screen says why.
          if (isRejectedLink(error)) setNotice("link_rejected");
        }
      }

      if (hasStoredConnection()) {
        setConnected(true);
      }

      setInitialized(true);
    };

    void init();
  }, []);

  const connect = async (url: string, apiKey: string) => {
    await connectToServer(url, apiKey);
    setNotice(null);
    setConnected(true);
  };

  const connectSavedGateway = useCallback((connection: ConnectionConfig) => {
    restoreConnection(connection);
    setNotice(null);
    setConnected(true);
  }, []);

  const disconnect = () => {
    clearConnection();
    setNotice(null);
    setConnected(false);
  };

  useEffect(() => {
    const onEnded = () => {
      clearConnection();
      setNotice("session_ended");
      setConnected(false);
    };
    sessionEnded.addEventListener("ended", onEnded);
    return () => sessionEnded.removeEventListener("ended", onEnded);
  }, []);

  const value = {
    loading,
    initialized,
    connected,
    notice,
    setLoading,
    connect,
    connectSavedGateway,
    disconnect,
  };

  return <AuthContext.Provider value={value}>{children}</AuthContext.Provider>;
}
