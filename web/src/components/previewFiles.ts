// SPDX-License-Identifier: GPL-3.0-or-later
type PreviewFile = { path: string; source: boolean; target: boolean };
const encoder = new TextEncoder();
const emptyBlobs = [
  "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391",
  "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813",
];

// Use the -z path as the identity. Check the printable headers against it in
// either core.quotePath setting; splitting these headers on spaces is ambiguous.
function labels(path: string, header: string) {
  if (
    path.length > 4096 || !/\.html?$/i.test(path) || header.length < 2 * path.length + 16 ||
    /[\p{Cc}\p{Bidi_Control}\u2028\u2029\ud800-\udfff\\:"<>|?*]/u.test(path) ||
    path.split("/").some((part) => !part || part.trim() !== part || part.endsWith(".") || /^(\.git|git~1)$/i.test(part))
  ) return;
  const bytes = encoder.encode(path);
  if (bytes.length > 4096) return;
  let a = `a/${path}`, b = `b/${path}`;
  if (header !== `diff --git ${a} ${b}`) {
    let escaped = "";
    for (const byte of bytes) escaped += byte < 128 ? String.fromCharCode(byte) : "\\" + byte.toString(8);
    if (escaped === path) return;
    a = `"a/${escaped}"`;
    b = `"b/${escaped}"`;
    if (header !== `diff --git ${a} ${b}`) return;
  }
  const tab = path.includes(" ") ? "\t" : "";
  return { a: a + tab, b: b + tab };
}

// Only consume patch framing. A second unprefixed diff header in this span
// belongs to a type change (one raw T record); reject the entire file.
function textHunks(lines: string[], i: number, end: number, { source, target }: PreviewFile) {
  if (i >= end) return false;
  while (i < end) {
    const h = /^@@ -(\d{1,10})(?:,(\d{1,10}))? \+(\d{1,10})(?:,(\d{1,10}))? @@(?: |$)/.exec(lines[i++]);
    if (!h) return false;
    let old = Number(h[2] ?? 1), next = Number(h[4] ?? 1);
    if (!target && (h[1] !== "0" || old || h[3] !== "1")) return false;
    if (!source && (h[3] !== "0" || next || h[1] !== "1")) return false;
    let changed = false;
    while (old || next) {
      if (i >= end) return false;
      const line = lines[i++];
      if (line.includes("\0") || !/^[ +\-]/.test(line)) return false;
      if (line[0] !== "+") old--;
      if (line[0] !== "-") next--;
      if (old < 0 || next < 0) return false;
      if (line[0] !== " ") changed = true;
      if (i < end && lines[i].startsWith("\\ ")) i++;
    }
    if (!changed || ((!source || !target) && i < end)) return false;
  }
  return true;
}

function preview(path: string, lines: string[], i: number, end: number): PreviewFile | undefined {
  const names = labels(path, lines[i++]);
  if (!names || i >= end) return;
  const added = /^new file mode 100(644|755)$/.test(lines[i]);
  const deleted = /^deleted file mode 100(644|755)$/.test(lines[i]);
  const file = { path, source: !deleted, target: !added };
  const modeChange = lines[i] === "old mode 100644" || lines[i] === "old mode 100755";
  if (modeChange) {
    const expected = lines[i] === "old mode 100644" ? "new mode 100755" : "new mode 100644";
    if (i + 1 >= end || lines[i + 1] !== expected) return;
    i += 2;
    if (i === end) return file; // chmod only
  } else if (added || deleted) i++;

  if (i >= end) return;
  const index = /^index ([0-9a-f]{4,64})\.\.([0-9a-f]{4,64})( 100(?:644|755))?$/.exec(lines[i++]);
  // Git includes a mode on the index line only when it is unchanged.
  const sameMode = !modeChange && !added && !deleted;
  if (!index || Boolean(index[3]) !== sameMode) return;
  if (/^0+$/.test(index[1]) !== added || /^0+$/.test(index[2]) !== deleted || index[1] === index[2]) return;
  if (i === end) {
    // Empty additions/deletions have no ---/+++ or hunks. Git abbreviates
    // the empty blob ID (SHA-1 or SHA-256) even with --binary.
    const blob = added ? index[2] : index[1];
    if ((added || deleted) && emptyBlobs.some((id) => id.startsWith(blob))) return file;
    return;
  }
  if (i + 2 >= end || lines[i] !== `--- ${added ? "/dev/null" : names.a}`) return;
  if (lines[i + 1] !== `+++ ${deleted ? "/dev/null" : names.b}`) return;
  if (textHunks(lines, i + 2, end, file)) return file;
}

/** For validDiffFiles output. review_diff.rs compares target (old) to source (new). */
export function previewFiles({ files, patch }: {
  files: { path: string; start: number; binary: boolean }[];
  patch: string;
}): PreviewFile[] {
  if (!files.length || patch.length > 2 * 1024 * 1024) return [];
  const lines = patch.split("\n");
  if (lines.at(-1) === "") lines.pop();
  const result: PreviewFile[] = [];
  for (const [i, file] of files.entries()) {
    if (file.binary) continue;
    const item = preview(file.path, lines, file.start, files[i + 1]?.start ?? lines.length);
    if (item) result.push(item);
  }
  return result;
}
