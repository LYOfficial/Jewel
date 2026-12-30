// SPDX-License-Identifier: GPL-3.0-or-later
export type Stats = {
  cpu: number | null;
  memory: number | null;
  limit: number | null;
  rx: number;
  tx: number;
  read: number;
  write: number;
};
export type Sample = { sampled_at: string; stats: Stats };
type Counter = "rx" | "tx" | "read" | "write";

function count(value: number) {
  return Number.isSafeInteger(value) && value >= 0;
}

export function validStats(stats: Stats) {
  return (
    stats != null &&
    Object.keys(stats).length === 7 &&
    (stats.cpu === null || (Number.isFinite(stats.cpu) && stats.cpu >= 0)) &&
    (stats.memory === null || count(stats.memory)) &&
    (stats.limit === null || count(stats.limit)) &&
    [stats.rx, stats.tx, stats.read, stats.write].every(count)
  );
}

// The server orders by UTC second and insertion sequence, newest first. Keep
// equal timestamps separate and never span a reset when computing an average.
export function trendPoints(items: Sample[]) {
  const times = items.map((item) => Date.parse(item.sampled_at.replace(" ", "T") + "Z") / 1000);
  const first = times[times.length - 1];
  const span = times[0] - first;
  return items.map(({ sampled_at, stats }, index) => {
    const seconds = times[index] - times[index + 1];
    function rate(key: Counter) {
      if (!(seconds > 0)) return null;
      const prior = items[index + 1].stats[key];
      const now = stats[key];
      return count(prior) && count(now) && now >= prior ? (now - prior) / seconds : null;
    }
    return {
      sampled_at,
      x: span > 0 ? (times[index] - first) / span : 0.5,
      cpu: stats.cpu,
      memory: stats.memory,
      seconds: seconds > 0 ? seconds : null,
      rx: rate("rx"),
      tx: rate("tx"),
      read: rate("read"),
      write: rate("write"),
    };
  });
}

export const sampleLimit = 12;
export const sampleInterval = 10;

function delay(signal: AbortSignal) {
  return new Promise<void>((resolve) => {
    function end() {
      window.clearTimeout(timer);
      signal.removeEventListener("abort", end);
      resolve();
    }
    const timer = window.setTimeout(end, sampleInterval * 1000);
    signal.addEventListener("abort", end, { once: true });
  });
}

// Only the foreground user action starts a batch. Space requests after
// completion so a slow SSH operation cannot create overlapping requests.
export async function sampleSeries(
  signal: AbortSignal,
  collect: (number: number) => Promise<void>,
  wait = delay,
) {
  for (let number = 1; number <= sampleLimit; number++) {
    signal.throwIfAborted();
    if (number > 1) await wait(signal);
    signal.throwIfAborted();
    await collect(number);
  }
}
