// SPDX-License-Identifier: GPL-3.0-or-later
import { useSyncExternalStore } from "react";

function subscribe(update: () => void) {
  window.addEventListener("offline", update);
  window.addEventListener("online", update);
  return () => {
    window.removeEventListener("offline", update);
    window.removeEventListener("online", update);
  };
}

// The browser can report a lost connection. Only a response from Jewel can
// confirm reachability. Never replay an authentication request on reconnect.
export function useOffline() {
  return useSyncExternalStore(subscribe, () => navigator.onLine === false, () => false);
}
