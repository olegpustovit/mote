import type { QueryClient } from "@tanstack/react-query";

/** Reads again when the server says something changed, and after a reconnect. */
export function liveUpdates(client: QueryClient) {
  const events = new EventSource("/api/events");
  const refresh = () => void client.invalidateQueries();
  events.onopen = refresh;
  events.onmessage = refresh;
  // The browser retries a dropped stream by itself, but gives up for good on an error status,
  // such as a proxy's 502 while the app restarts.
  events.onerror = () => {
    if (events.readyState === EventSource.CLOSED) setTimeout(liveUpdates, 1000 + Math.random() * 2000, client);
  };
}
