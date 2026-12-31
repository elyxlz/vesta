import { contextForModel } from "@vesta/core";
import type { ProviderCatalog, ProviderInfo } from "@vesta/core";

// The context window this agent runs with: its own choice, else its model's default, else null
// while neither is known.
export function contextTokens(
  provider: ProviderInfo,
  catalog: ProviderCatalog | undefined,
): number | null {
  if (provider.max_context_tokens !== null) return provider.max_context_tokens;
  if (provider.kind === "none" || provider.kind === "openrouter") return null;
  const fallback = contextForModel(
    catalog?.providers[provider.kind],
    provider.model ?? "",
  )?.default;
  return fallback !== undefined && fallback > 0 ? fallback : null;
}
