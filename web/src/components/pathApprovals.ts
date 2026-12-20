// SPDX-License-Identifier: GPL-3.0-or-later
export type PathApproval = {
  pattern: string;
  username: string;
  platform: boolean;
  approved: boolean;
  signed_by?: string;
};

const name = (s: string) => typeof s === "string" && /^[\w.-]{1,100}$/.test(s) && s !== "." && s !== "..";

export function teamName(value: string) {
  const parts = value.split("/");
  return parts.length === 2 && parts.every(name);
}

export function policyReviewer(value: string, organization?: string) {
  return name(value) || (!!organization && value.startsWith(`${organization}/`) && teamName(value));
}

export function validApproval(item: PathApproval) {
  return (
    typeof item?.pattern === "string" &&
    !!item.pattern &&
    typeof item.platform === "boolean" &&
    typeof item.approved === "boolean" &&
    typeof item.username === "string" &&
    (name(item.username) || (item.platform && teamName(item.username))) &&
    (item.approved && teamName(item.username) ? name(item.signed_by ?? "") : item.signed_by === undefined)
  );
}
