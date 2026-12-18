// Lightweight Polaris Service Worker dedicated to autonomous notification delivery
// and click-to-focus routing. Does not hijack fetch caching.
self.addEventListener("install", () => {
  self.skipWaiting();
});

self.addEventListener("activate", (event) => {
  event.waitUntil(self.clients.claim());
});

self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  const data = event.notification.data || {};
  const taskId = typeof data.taskId === "string" && data.taskId ? data.taskId : null;
  const itemId = typeof data.itemId === "string" && data.itemId ? data.itemId : null;
  const targetUrl = new URL("./", self.registration.scope).href;

  event.waitUntil(
    self.clients.matchAll({ type: "window", includeUncontrolled: true }).then((clients) => {
      for (const client of clients) {
        if ("focus" in client) {
          if (taskId) {
            client.postMessage({ type: "polaris-open-task", taskId });
          } else {
            client.postMessage({ type: "polaris-open-autonomous-item", itemId });
          }
          return client.focus();
        }
      }
      if (self.clients.openWindow) {
        return self.clients.openWindow(targetUrl);
      }
      return undefined;
    }),
  );
});
