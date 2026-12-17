// SPDX-License-Identifier: GPL-3.0-or-later
export function sshFingerprint(value: unknown): value is string {
  return typeof value === "string" && /^SHA256:[A-Za-z0-9+/]{43}$/.test(value);
}
