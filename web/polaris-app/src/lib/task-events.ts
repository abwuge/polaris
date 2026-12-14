import type { Event } from "./protocol/generated";

// Store::recent_events keeps both verdicts and QA activity outside the live tail.
function review({ kind }: Event): boolean {
  return kind.type === "quality_review" ||
    (kind.type === "role_activity" && kind.role === "quality_gate");
}

export function recentEvents(events: Event[], limit: number): Event[] {
  const start = events.length - limit;
  return start <= 0 ? events : events.filter((item, index) => index >= start || review(item));
}

export function appendTaskEvent(events: Event[], incoming: Event, limit: number): Event[] {
  let index = events.length;
  while (index > 0 && events[index - 1].seq > incoming.seq) index--;
  if (events[index - 1]?.seq === incoming.seq) return events;
  if (index < events.length) {
    const next = events.slice();
    next.splice(index, 0, incoming);
    return recentEvents(next, limit);
  }
  // In-order delivery moves just one event beyond the window.
  const expired = events.length - limit;
  const next = events.slice();
  if (expired >= 0 && !review(events[expired])) next.splice(expired, 1);
  next.push(incoming);
  return next;
}
