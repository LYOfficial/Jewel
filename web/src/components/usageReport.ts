// SPDX-License-Identifier: GPL-3.0-or-later
export type UsageCost = {
  settled_requests: number;
  reserved_requests: number;
  unpriced_requests: number;
  settled_microcents: string;
  reserved_microcents: string;
};
export type Bucket = { label: string; requests: number; input_tokens: number; output_tokens: number; cost: UsageCost };
export type Report = { as_of: string; days: Bucket[]; repositories: Bucket[]; models: Bucket[] };

export const tokens = (b: Bucket) => b.input_tokens + b.output_tokens;
const count = (n: number) => Number.isSafeInteger(n) && n >= 0;
const amount = (s: string) => typeof s === "string" && /^(0|[1-9]\d{0,29})$/.test(s);
const day = 86400000;
const date = (ms: number) => new Date(ms).toISOString().slice(0, 10);

export function usd(microcents: string) {
  // The server sends millionths of a cent. Keep all eight decimal places
  // when needed, without routing an amount through a binary float.
  const digits = microcents.padStart(9, "0");
  return "USD " + digits.slice(0, -8) + "." + digits.slice(-8).replace(/0+$/, "").padEnd(2, "0");
}

function validBucket(b: Bucket) {
  const c = b?.cost;
  return typeof b?.label === "string" && !!b.label && !!c &&
    [b.requests, b.input_tokens, b.output_tokens, tokens(b), c.settled_requests, c.reserved_requests, c.unpriced_requests].every(count) &&
    c.settled_requests + c.reserved_requests + c.unpriced_requests === b.requests &&
    (b.requests > 0 || tokens(b) === 0) &&
    amount(c.settled_microcents) && amount(c.reserved_microcents) &&
    (c.settled_requests > 0 || c.settled_microcents === "0") &&
    (c.reserved_requests > 0 || c.reserved_microcents === "0") &&
    BigInt(c.settled_microcents) + BigInt(c.reserved_microcents) <= BigInt(tokens(b)) * BigInt(10000000);
}

export function costTotal(rows: Bucket[]): UsageCost {
  const total = { settled_requests: 0, reserved_requests: 0, unpriced_requests: 0 };
  let settled = BigInt(0), reserved = BigInt(0);
  for (const { cost } of rows) {
    total.settled_requests += cost.settled_requests;
    total.reserved_requests += cost.reserved_requests;
    total.unpriced_requests += cost.unpriced_requests;
    settled += BigInt(cost.settled_microcents);
    reserved += BigInt(cost.reserved_microcents);
  }
  return { ...total, settled_microcents: String(settled), reserved_microcents: String(reserved) };
}

export function validMonth(month: string) {
  return /^\d{4}-(0[1-9]|1[0-2])$/.test(month) && month >= "1970-01";
}

export function validReport(value: Report, month: string) {
  const asOf = value?.as_of;
  if (typeof asOf !== "string" || !/^\d{4}-\d\d-\d\d$/.test(asOf) || asOf < "1970-01-01") return false;
  const today = Date.parse(asOf);
  if (!Number.isFinite(today) || date(today) !== asOf) return false;
  if (month && (!validMonth(month) || month > asOf.slice(0, 7))) return false;
  const start = month ? Date.parse(month + "-01") : today - 29 * day;
  const end = month ? Math.min(today, Date.UTC(Number(month.slice(0, 4)), Number(month.slice(5)), 0)) : today;
  const { days, models, repositories } = value;
  if (!Array.isArray(days) || days.length !== (end - start) / day + 1 ||
      !days.every((b, i) => validBucket(b) && b.label === date(start + i * day))) return false;
  if (!count(days.reduce((n, b) => n + b.requests, 0)) || !count(days.reduce((n, b) => n + tokens(b), 0))) return false;
  const total = costTotal(days);
  return [models, repositories].every((ranking) => {
    if (!Array.isArray(ranking) || ranking.length > 10 ||
        !ranking.every((b, i) => validBucket(b) && b.requests > 0 && (!i || tokens(b) <= tokens(ranking[i - 1]))))
      return false;
    // A ranking can omit rows beyond the first ten, but cannot exceed the window.
    const shown = costTotal(ranking);
    return shown.settled_requests <= total.settled_requests && shown.reserved_requests <= total.reserved_requests &&
      shown.unpriced_requests <= total.unpriced_requests &&
      BigInt(shown.settled_microcents) <= BigInt(total.settled_microcents) &&
      BigInt(shown.reserved_microcents) <= BigInt(total.reserved_microcents) &&
      (["input_tokens", "output_tokens"] as const).every((key) =>
        ranking.reduce((n, b) => n + b[key], 0) <= days.reduce((n, b) => n + b[key], 0));
  });
}
