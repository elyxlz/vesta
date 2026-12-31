import { gatewayServesGuests } from "../api/gateway";
import type { GatewayAccess } from "../protocol/tree";
import type { HttpClient } from "../transport/http";
import { useResource } from "./use-resource";

const RETRY_MS = 30_000;

// Whether this operator's gateway is set up for guests. There, sign-in is done on the host, and the
// operator's link opens no dashboard and no host folder. Asked once for each `connection`, which is
// null until the gateway answered. Always false for a guest, whose access says what they may do.
export function useServesGuests(
  http: HttpClient | null,
  connection: string | null,
  access: GatewayAccess | undefined,
): boolean {
  const ask = http !== null && access === "operator" ? connection : null;
  const answer = useResource(
    ask,
    () => (http ? gatewayServesGuests(http) : Promise.resolve(false)),
    { retryMs: RETRY_MS },
  );
  return answer.data === true;
}
