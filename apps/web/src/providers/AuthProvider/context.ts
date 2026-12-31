import { createContext, useContext } from "react";
import type { ConnectionConfig } from "@/lib/connection";
import type { ConnectNotice } from "./connect-notice";

export interface AuthContextValue {
  loading: boolean;
  initialized: boolean;
  connected: boolean;
  /** Why the user is back at the connect screen: the gateway ended the stored session, or it
   * refused the link that opened this page. Null when there is nothing to say. */
  notice: ConnectNotice | null;
  setLoading: (loading: boolean) => void;
  connect: (url: string, apiKey: string) => Promise<void>;
  connectSavedGateway: (connection: ConnectionConfig) => void;
  disconnect: () => void;
}

export const AuthContext = createContext<AuthContextValue | null>(null);

export function useAuth() {
  const context = useContext(AuthContext);
  if (!context) {
    throw new Error("useAuth must be used within AuthProvider");
  }
  return context;
}
