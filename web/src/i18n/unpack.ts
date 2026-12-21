// SPDX-License-Identifier: GPL-3.0-or-later
type Column = { keys: string; zh: string; tw: string; en: string; separator: string; repeat: string };
type Group = "messages" | "terms" | "errors";

export function unpackGroup<G extends Group>(catalog: Record<keyof Column, Record<G, string>>, group: G) {
  const { keys, zh, tw, en, separator, repeat } = catalog;
  return unpack({ keys: keys[group], zh: zh[group], tw: tw[group], en: en[group],
    separator: separator[group], repeat: repeat[group] });
}

export function unpack(data: Column) {
  const [keys, zh, tw, en] = [data.keys, data.zh, data.tw, data.en].map((column) => column.split(data.separator));
  return Object.fromEntries(keys.map((key, i) => {
    const text = zh[i];
    const base = Array.from(text);
    const paired = Array.from(tw[i], (c, j) => (c === data.repeat ? base[j] : c)).join("");
    return [key, [text, paired, en[i]]];
  }));
}
