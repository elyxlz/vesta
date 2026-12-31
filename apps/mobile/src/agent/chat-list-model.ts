import {
  chatMessageSide,
  startsNewBubbleGroup,
  type ChatMessage,
  type ChatMessageSide,
  type GatewayAccess,
} from "@vesta/core";

export interface EventChatRow {
  kind: "event";
  key: string;
  event: ChatMessage;
  startsNewBubbleGroup: boolean;
  endsBubbleGroup: boolean;
}

export interface TypingChatRow {
  kind: "typing";
  key: "typing-indicator";
  startsNewBubbleGroup: boolean;
}

export interface DateChatRow {
  kind: "date";
  key: string;
  timestamp: string | null;
}

export type ChatRow = EventChatRow | TypingChatRow | DateChatRow;

function calendarDay(timestamp: string | undefined): string | null {
  if (!timestamp) return null;
  const date = new Date(timestamp);
  if (Number.isNaN(date.getTime())) return null;
  return [
    date.getFullYear(),
    String(date.getMonth() + 1).padStart(2, "0"),
    String(date.getDate()).padStart(2, "0"),
  ].join("-");
}

// The usage limit is the operator's, so nobody else reads an old mention of it in the transcript.
function eventRows(
  events: ChatMessage[],
  access: GatewayAccess | undefined,
): EventChatRow[] {
  const visible = events.filter(
    (event) =>
      event.type === "user" ||
      event.type === "chat" ||
      event.type === "error" ||
      (event.type === "rate_limited" && access === "operator"),
  );
  const seen = new Map<string, number>();
  let previousSided: ChatMessage | null = null;
  const rows = visible.map((event) => {
    const base = `${event.ts ?? "live"}-${event.type}`;
    const count = seen.get(base) ?? 0;
    seen.set(base, count + 1);
    const startsNew = startsNewBubbleGroup(previousSided, event);
    if (chatMessageSide(event)) previousSided = event;
    return {
      kind: "event" as const,
      key: count === 0 ? base : `${base}#${count}`,
      event,
      startsNewBubbleGroup: startsNew,
      endsBubbleGroup: false,
    };
  });

  let nextBubbleType: "user" | "chat" | null = null;
  let nextBubbleDay: string | null = null;
  let nextBubbleStartsNewGroup = false;
  for (let index = rows.length - 1; index >= 0; index -= 1) {
    const row = rows[index];
    if (!row) continue;
    const bubbleType =
      row.event.type === "user" || row.event.type === "chat"
        ? row.event.type
        : null;
    if (!bubbleType) continue;
    const bubbleDay = calendarDay(row.event.ts);
    row.endsBubbleGroup =
      nextBubbleType === null ||
      bubbleType !== nextBubbleType ||
      bubbleDay !== nextBubbleDay ||
      nextBubbleStartsNewGroup;
    nextBubbleType = bubbleType;
    nextBubbleDay = bubbleDay;
    nextBubbleStartsNewGroup = row.startsNewBubbleGroup;
  }
  return rows;
}

function addDateRows(rows: EventChatRow[]): ChatRow[] {
  const datedRows: ChatRow[] = [];
  let previousBucket: string | null = null;

  for (const row of rows) {
    const day = calendarDay(row.event.ts);
    const bucket = day ?? "unknown";
    if (bucket !== previousBucket) {
      row.startsNewBubbleGroup = false;
      datedRows.push({
        kind: "date",
        key: day ? `date-${day}` : `date-unknown-${row.key}`,
        timestamp: day && row.event.ts ? row.event.ts : null,
      });
    }
    datedRows.push(row);
    previousBucket = bucket;
  }

  return datedRows;
}

export function createInvertedChatRows(
  events: ChatMessage[],
  isTyping: boolean,
  access: GatewayAccess | undefined,
): ChatRow[] {
  const rows = addDateRows(eventRows(events, access));
  if (isTyping) {
    let latestSide: ChatMessageSide | null = null;
    for (let index = rows.length - 1; index >= 0; index -= 1) {
      const row = rows[index];
      if (!row || row.kind !== "event") continue;
      const side = chatMessageSide(row.event);
      if (side) {
        latestSide = side;
        if (row.event.type === "chat") row.endsBubbleGroup = false;
        break;
      }
    }
    rows.push({
      kind: "typing",
      key: "typing-indicator",
      startsNewBubbleGroup: latestSide === "user",
    });
  }

  return rows.reverse();
}
