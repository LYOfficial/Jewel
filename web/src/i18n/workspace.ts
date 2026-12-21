// SPDX-License-Identifier: GPL-3.0-or-later
import catalog from "./catalog.generated.json";
import { unpackGroup } from "./unpack";

export const messages = unpackGroup(catalog, "messages");
export const terms = unpackGroup(catalog, "terms");
