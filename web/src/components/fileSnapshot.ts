// SPDX-License-Identifier: GPL-3.0-or-later
export const bytes = (s: string) => new TextEncoder().encode(s).length;

export function snapshotText(value: string) {
  return typeof value === "string" && !value.includes("\0") && bytes(value) <= 128 * 1024;
}

export async function verifyFile(file: { path: string; content: string; sha256: string }, path: string) {
  if (
    file?.path !== path ||
    !snapshotText(file.content) ||
    typeof file.sha256 !== "string" ||
    !/^[a-f0-9]{64}$/.test(file.sha256)
  )
    return false;
  // Plain HTTP installations lack Web Crypto. The worker and server also check the exact bytes.
  if (!crypto.subtle) return true;
  const hash = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(file.content));
  return Array.from(new Uint8Array(hash), (b) => b.toString(16).padStart(2, "0")).join("") === file.sha256;
}
