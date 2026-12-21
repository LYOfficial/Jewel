// SPDX-License-Identifier: GPL-3.0-or-later
// Run from web/: node --experimental-strip-types --test scripts/test-static-document.mjs
import assert from "node:assert/strict";
import test from "node:test";
import { staticDocument } from "../src/components/staticDocument.ts";

function body(source) {
  const result = staticDocument(source);
  assert.ok(result);
  assert.match(result, /^<!doctype html><html><head><meta http-equiv="Content-Security-Policy" content="default-src 'none';style-src 'unsafe-inline';base-uri 'none';form-action 'none'/);
  assert.match(result, /overflow-wrap:anywhere/);
  return result.match(/<body>([\s\S]*)<\/body><\/html>$/)[1];
}

test("rebuilds only HTML formatting, including implicitly closed elements", () => {
  assert.equal(
    body('<!doctype html><html lang=en><head><title>omit</title></head><body id=x><H1 style="color:red">标题</H1><ul><li>A<li>B</ul><table><tr><td colspan=2>C</table>'),
    "<h1>标题</h1><ul><li>A</li><li>B</li></ul><table><tbody><tr><td>C</td></tr></tbody></table>",
  );
  assert.equal(body("<pre><code>1 &lt; 2 &amp; 3 &gt; 2\n</code></pre><hr>ok<br>"),
    "<pre><code>1 &lt; 2 &amp; 3 &gt; 2\n</code></pre><hr>ok<br>");
});

test("escapes decoded text and keeps link labels without navigation", () => {
  assert.equal(body(`2 < 3 & "' &lt;/body&gt;&lt;script&gt; &amp;lt;`),
    "2 &lt; 3 &amp; &quot;&#39; &lt;/body&gt;&lt;script&gt; &amp;lt;");
  assert.equal(body('<p onclick="x()"><a href="https://example.test" ping="/log"><b id=x>label</b></a></p>'),
    "<p><b>label</b></p>");
});

test("drops head metadata, active content, foreign namespaces and unlisted subtrees", () => {
  const source = [
    '<base href="/other"><meta http-equiv=refresh content="0;url=/other"><link rel=stylesheet href=/x>',
    '<style>@import "/x";</style><script src=/x>bad()</script><!-- omit -->',
    '<p>keep</p><img src=/x alt=omit><picture><source srcset=/x></picture>',
    '<form action=/x><input value=omit><button>omit</button></form><textarea>omit</textarea>',
    '<iframe srcdoc="omit">omit</iframe><object data=/x>omit</object><embed src=/x>',
    '<video src=/x>omit</video><audio src=/x>omit</audio><canvas>omit</canvas>',
    '<svg><foreignObject><p>omit</p></foreignObject></svg><math><mtext>omit</mtext></math>',
    '<template><p>omit</p></template><noscript>omit</noscript><x-card>omit</x-card>',
  ].join("");
  assert.equal(body(source), "<p>keep</p>");
});

test("requires visible text and a NUL-free string of at most 128 KiB UTF-8", () => {
  for (const source of [null, "", " \n\t", "<hr><br>&nbsp;&#8203;", "<title>omit</title>",
    "<script>omit</script>", "<form>omit</form>", "<svg><text>omit</text></svg>", "a\0b"]) {
    assert.equal(staticDocument(source), null);
  }
  const exact = "é".repeat(65536);
  assert.ok(staticDocument(exact));
  assert.equal(staticDocument(exact + "a"), null);
  assert.equal(staticDocument("a".repeat(131073)), null);
});

test("rejects lone UTF-16 surrogates and preserves multilingual text with HTML escaping", () => {
  assert.equal(staticDocument("text\uD800"), null);
  assert.equal(staticDocument("\uDC00text"), null);
  assert.equal(body(`<p>你好𠮷 🌍 مرحبا &lt; & "'</p>`),
    "<p>你好𠮷 🌍 مرحبا &lt; &amp; &quot;&#39;</p>");
  assert.equal(body("<p>ok</p>"), "<p>ok</p>");
});

test("bounds parser work and counts discarded nodes", () => {
  for (const source of [
    "<div>".repeat(1000), "<template>".repeat(1000), "<b>".repeat(9000),
    "<br>".repeat(4100), "<template>" + "<!-- -->".repeat(4100) + "</template>",
    '<p title=">" ' + "x ".repeat(5000) + ">",
  ]) assert.equal(staticDocument("keep" + source), null);
  assert.equal(body("<p>still usable</p>"), "<p>still usable</p>");
});
