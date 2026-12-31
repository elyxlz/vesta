import { Collapsible, CollapsibleContent } from "@/components/ui/collapsible";
import { Field } from "@/components/ui/field";
import {
  Card,
  CardAction,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import { Switch } from "@/components/ui/switch";
import { useState } from "react";
import { voiceUsageSummary, type VoiceDomain } from "@vesta/core";
import { useGateway } from "@/providers/GatewayProvider/context";
import { fetchVoiceUsage, type SettingDef, type VoiceUsage } from "@/lib/voice";
import { CollapsibleChevronButton } from "./collapsible-chevron-button";
import { DynamicSettings, OptionList } from "./setting-controls";

// The account of a role's provider, asked when the user opens it. Key it by the provider, so a
// switch to another one asks again.
export function UsageCollapsible({
  agentName,
  domain,
}: {
  agentName: string | null;
  domain: "stt" | "tts";
}) {
  const [usage, setUsage] = useState<VoiceUsage | null>(null);
  return (
    <Collapsible
      onOpenChange={(isOpen) => {
        if (isOpen && agentName)
          fetchVoiceUsage(agentName, domain).then(setUsage).catch(console.warn);
      }}
    >
      <CollapsibleChevronButton>usage</CollapsibleChevronButton>
      <CollapsibleContent>
        <p className="text-sm text-foreground tabular-nums px-6 pt-2">
          {voiceUsageSummary(usage)}
        </p>
      </CollapsibleContent>
    </Collapsible>
  );
}

// --- Domain section ---

interface DomainBodyProps {
  provider: string | null;
  // The providers connected to this role. With two or more, the card offers the switch.
  connected: string[];
  onUseProvider: (provider: string) => void;
  settings?: SettingDef[];
  domain: VoiceDomain;
  agentName: string | null;
  onSettingChange: (settings: SettingDef[]) => void;
  usageContent: React.ReactNode;
}

// What a role that is on shows below its header. The account behind a role belongs to the gateway's
// owner, so a guest sees neither its usage nor the switch to another one.
function DomainBody({
  provider,
  connected,
  onUseProvider,
  settings = [],
  domain,
  agentName,
  onSettingChange,
  usageContent,
}: DomainBodyProps) {
  const { isGuest } = useGateway();
  const showSwitch = !isGuest && connected.length > 1;
  const usage = isGuest ? null : usageContent;
  if (!showSwitch && !usage && settings.length === 0) return null;
  return (
    <CardContent>
      <Field orientation="vertical" className="gap-3">
        {showSwitch && (
          <OptionList
            label="provider"
            selected={provider}
            options={connected.map((name) => ({ value: name, label: name }))}
            onChange={onUseProvider}
          />
        )}
        {usage}
        {settings.length > 0 && (
          <DynamicSettings
            settings={settings}
            section={domain}
            agentName={agentName}
            onSettingChange={onSettingChange}
          />
        )}
      </Field>
    </CardContent>
  );
}

export function DomainSection({
  icon,
  title,
  description,
  configured,
  enabled,
  onToggleEnabled,
  ...body
}: DomainBodyProps & {
  icon: React.ReactNode;
  title: string;
  // What the role does, for a role that is not self-evident. A role with none shows a
  // warning while it is not configured.
  description?: string;
  configured: boolean;
  enabled: boolean;
  onToggleEnabled: (v: boolean) => void;
}) {
  return (
    <Card size="sm">
      <CardHeader>
        <CardTitle>
          {icon}
          {title}
          {body.provider && (
            <span className="text-sm text-muted-foreground font-normal">
              {body.provider}
            </span>
          )}
        </CardTitle>
        {description ? (
          <CardDescription>{description}</CardDescription>
        ) : (
          !configured && (
            <CardDescription className="text-warning">
              not configured, ask the agent to set it up
            </CardDescription>
          )
        )}
        <CardAction>
          <Switch
            checked={enabled && configured}
            disabled={!configured}
            onCheckedChange={onToggleEnabled}
          />
        </CardAction>
      </CardHeader>
      {configured && enabled && <DomainBody {...body} />}
    </Card>
  );
}
