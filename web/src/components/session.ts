// SPDX-License-Identifier: GPL-3.0-or-later
import { MessageError } from "../i18n";

// The user can decline a storage-triggered reload to copy an unsaved draft.
// Never run that document's requests with a different tab's new identity.
let bound: string | null | undefined;

export function sessionToken() {
  const stored = localStorage.getItem("jewel_token");
  if (bound === undefined) bound = stored;
  if (bound !== stored) throw new MessageError("sessionChanged");
  return bound;
}

export function saveSession(token: string | null) {
  sessionToken();
  if (token === null) localStorage.removeItem("jewel_token");
  else localStorage.setItem("jewel_token", token);
  bound = token;
}
