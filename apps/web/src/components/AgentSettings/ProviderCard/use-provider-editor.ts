import { useState } from "react";
import {
  fetchAgentClaudeModels,
  setContextWindow,
  setModel,
} from "@vesta/core";
import { httpClient } from "@/api/client";
import { useClaudeModels } from "@/hooks/use-claude-models";
import { useProvider } from "@/hooks/use-provider";
import { errorMessage } from "@/lib/utils";
import { useSelectedAgent } from "@/providers/SelectedAgentProvider/context";

export type ProviderEditor = ReturnType<typeof useProviderEditor>;

// The selected agent's provider and the changes a card makes to it, one at a time: which dialog is
// open, whether its change is on its way, and why the last one failed.
export function useProviderEditor() {
  const { name, agent } = useSelectedAgent();
  // Revalidate on status change so a provider switch (which restarts the agent)
  // is reflected here without a manual reload.
  const { provider, catalog, refresh } = useProvider(name, agent.status);
  const [editing, setEditing] = useState<"model" | "context" | null>(null);
  const [applying, setApplying] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // The live Claude catalog for the change-model dialog, listed by the agent from its own
  // stored credentials while the card shows Claude, so the dialog opens ready.
  const claudeLiveModels = useClaudeModels(
    provider?.kind === "claude" && name ? name : null,
    (key) => fetchAgentClaudeModels(httpClient, key),
  );

  const run = async (action: () => Promise<void>, fallback: string) => {
    if (!name) return;
    setApplying(true);
    setError(null);
    try {
      await action();
      refresh();
    } catch (e) {
      setError(errorMessage(e, fallback));
    } finally {
      setApplying(false);
    }
  };

  const applyModel = (model: string) =>
    void run(async () => {
      await setModel(httpClient, name, model);
      setEditing(null);
    }, "failed to change model");

  const applyContext = (tokens: number) =>
    void run(async () => {
      await setContextWindow(httpClient, name, tokens);
      setEditing(null);
    }, "failed to change context window");

  const clearError = () => setError(null);
  const closeEditing = () => {
    setEditing(null);
    clearError();
  };

  return {
    name,
    provider,
    catalog,
    claudeLiveModels,
    editing,
    setEditing,
    closeEditing,
    applying,
    error,
    clearError,
    run,
    applyModel,
    applyContext,
  };
}
