// SPDX-License-Identifier: GPL-3.0-or-later
import type { Translator } from "../i18n";

export type Origin = {
  source_provider?: string;
  original_number?: string;
  original_login?: string;
  local_author?: string;
  source_url?: string;
  author?: string;
};
export function attribution(row: Origin, tr: Translator["tr"]) {
  return row.source_provider
    ? `${row.source_provider} · @${row.original_login} · ${row.local_author ? tr("linkedAuthor", row.local_author) : tr("unclaimed")}`
    : row.author;
}
