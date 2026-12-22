// SPDX-License-Identifier: GPL-3.0-or-later
import { defaultTreeAdapter, html, parse, type DefaultTreeAdapterTypes } from "parse5";

const maxBytes = 128 * 1024;
const maxNodes = 4096;
const maxDepth = 64;
const maxTagLength = 8192;

const elements = new Set([
  "article", "aside", "div", "footer", "header", "main", "nav", "section",
  "h1", "h2", "h3", "h4", "h5", "h6", "p", "blockquote", "pre", "figure", "figcaption",
  "ol", "ul", "li", "dl", "dt", "dd",
  "table", "caption", "thead", "tbody", "tfoot", "tr", "th", "td",
  "span", "strong", "em", "b", "i", "u", "s", "small", "sub", "sup", "mark",
  "code", "kbd", "samp", "var", "cite", "abbr", "time", "del", "ins",
]);
const voidElements = new Set(["br", "hr", "wbr"]);

const start = `<!doctype html><html><head><meta http-equiv="Content-Security-Policy" content="default-src 'none';style-src 'unsafe-inline';base-uri 'none';form-action 'none';script-src 'none';object-src 'none';frame-src 'none'">
<meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<style>
*{box-sizing:border-box}
body{margin:auto;padding:clamp(8px,4vw,24px);max-width:72ch;background:#fff;color:#202632;font:1rem/1.6 system-ui,sans-serif;overflow-wrap:anywhere}
h1,h2,h3,h4,h5,h6{line-height:1.25}
figure,blockquote,dd{margin-inline:0}
ol,ul{padding-inline-start:min(1.6em,8%)}
blockquote{border-inline-start:3px solid #ccd3dc;padding-inline-start:3%}
pre,code,kbd,samp{font-family:ui-monospace,monospace;background:#f1f4f8}
pre{white-space:pre-wrap;padding:3%;overflow:auto}
table{display:block;max-width:100%;overflow-x:auto;border-collapse:collapse}
th,td{border:1px solid #ccd3dc;padding:.25em .5em;text-align:start}
</style></head><body>`;

function withinBudget(source: string) {
  // Reject unpaired surrogates before UTF-8 encoding can replace them.
  if (typeof source !== "string" || source.length > maxBytes || /[\0\uD800-\uDFFF]/u.test(source)) return false;
  if (new TextEncoder().encode(source).length > maxBytes) return false;

  // Cheap, conservative work limits before tokenization, including unfinished tags
  // and long lists of attributes (parse5 checks duplicate names by linear scan).
  let markers = 0;
  let tagStart = -1;
  let quote = "";
  for (let i = 0; i < source.length; i++) {
    const ch = source[i];
    if (ch === "<" && ++markers > 2 * maxNodes) return false;
    if (tagStart < 0) {
      if (ch === "<" && /[a-z/]/i.test(source.charAt(i + 1))) tagStart = i;
    } else if (i - tagStart >= maxTagLength) return false;
    else if (quote) {
      if (ch === quote) quote = "";
    } else if (ch === '"' || ch === "'") quote = ch;
    else if (ch === ">") tagStart = -1;
  }
  return true;
}

function escapeText(text: string) {
  return text.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;").replace(/'/g, "&#39;");
}

/** Rebuild an inert srcdoc for a sandboxed iframe. Never serialize input markup or attributes. */
export function staticDocument(source: string): string | null {
  try {
    if (!withinBudget(source)) return null;

    // Bound the parser itself: even discarded templates or formatting elements
    // can grow its stack or generate additional nodes during error recovery.
    let open = 0;
    let created = 0;
    const document = parse(source, {
      treeAdapter: {
        ...defaultTreeAdapter,
        onItemPush() {
          if (++open > maxDepth) throw new RangeError("Preview nesting limit");
        },
        onItemPop() {
          open--;
        },
        onElementCreated() {
          if (++created > maxNodes) throw new RangeError("Preview element limit");
        },
      },
    });

    const output = [start];
    let hasText = false;
    let visited = 0;

    // Check the repaired tree independently, counting text, comments and hidden subtrees too.
    function visit(node: DefaultTreeAdapterTypes.ChildNode, depth: number, visible: boolean) {
      if (++visited > maxNodes || depth > maxDepth) throw new RangeError("Preview tree limit");
      if (defaultTreeAdapter.isTextNode(node)) {
        if (visible) {
          hasText ||= /[^\s\p{Cc}\p{Default_Ignorable_Code_Point}]/u.test(node.value);
          output.push(escapeText(node.value));
        }
        return;
      }
      if (!defaultTreeAdapter.isElementNode(node)) return;

      const tag = node.tagName;
      const allowed = visible && node.namespaceURI === html.NS.HTML;
      const paired = allowed && elements.has(tag);
      // Only the document wrappers and link labels pass through without a tag.
      const showChildren = paired || (allowed && (tag === "html" || tag === "body" || tag === "a"));
      if (paired || (allowed && voidElements.has(tag))) output.push(`<${tag}>`);
      const children = "content" in node ? node.content.childNodes : node.childNodes;
      for (const child of children) visit(child, depth + 1, showChildren);
      if (paired) output.push(`</${tag}>`);
    }

    for (const node of document.childNodes) visit(node, 1, true);
    if (!hasText) return null;
    output.push("</body></html>");
    return output.join("");
  } catch {
    return null;
  }
}
