// SPDX-License-Identifier: GPL-3.0-or-later
type Column = { keys: string; zh: string; en: string; separator: string; repeat: string };

export function unpack(data: Column) {
  const [keys, zh, en] = [data.keys, data.zh, data.en].map((column) => column.split(data.separator));
  return Object.fromEntries(keys.map((key, i) => {
    const text = zh[2 * i];
    const base = Array.from(text);
    const paired = Array.from(zh[2 * i + 1], (c, j) => (c === data.repeat ? base[j] : c)).join("");
    return [key, [text, paired, en[i]]];
  }));
}
