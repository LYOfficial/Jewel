// SPDX-License-Identifier: GPL-3.0-or-later
// Run from web/: node --experimental-strip-types --test scripts/test-preview-files.mjs
import assert from "node:assert/strict";
import test from "node:test";
import { previewFiles } from "../src/components/previewFiles.ts";

function diff(...entries) {
  const lines = [];
  const files = entries.map(([path, body, binary = false]) => {
    const start = lines.length;
    lines.push(...body.split("\n"));
    return { path, start, binary };
  });
  return { files, patch: lines.join("\n") + "\n" };
}

const header = (path) => `diff --git a/${path} b/${path}`;
const both = (path) => ({ path, source: true, target: true });
const edit = (path) => [header(path), "index 8baef1b..0c00383 100644", `--- a/${path}`, `+++ b/${path}`,
  "@@ -1 +1 @@", "-abc", "+def", "\\ No newline at end of file"].join("\n");
const added = `diff --git a/new page.HtM b/new page.HtM
new file mode 100755
index 0000000..0c00383
--- /dev/null
+++ b/new page.HtM\t
@@ -0,0 +1 @@
+def
\\ No newline at end of file`;
const deleted = `diff --git a/old.html b/old.html
deleted file mode 100644
index 8baef1b..0000000
--- a/old.html
+++ /dev/null
@@ -1 +0,0 @@
-abc`;

test("target is old, source is new; preserve raw order and skip other extensions", () => {
  assert.deepEqual(previewFiles(diff(
    ["old.html", deleted], ["doc.html.txt", edit("doc.html.txt")], ["site/首页.HTML", edit("site/首页.HTML")],
    ["new page.HtM", added], ["page.xhtml", edit("page.xhtml")],
  )), [
    { path: "old.html", source: false, target: true }, both("site/首页.HTML"),
    { path: "new page.HtM", source: true, target: false },
  ]);
  assert.deepEqual(previewFiles({ files: [], patch: "" }), []);
});

test("compare Git octal UTF-8 labels with the raw path, including spaces and tab suffixes", () => {
  const quoted = `diff --git "a/\\347\\251\\272 \\346\\240\\274.html" "b/\\347\\251\\272 \\346\\240\\274.html"
index e0ef420..8a90172 100644
--- "a/\\347\\251\\272 \\346\\240\\274.html"\t
+++ "b/\\347\\251\\272 \\346\\240\\274.html"\t
@@ -1 +1 @@
-abc
+def`;
  assert.deepEqual(previewFiles(diff(["空 格.html", quoted])), [both("空 格.html")]);
  assert.deepEqual(previewFiles(diff(["别 名.html", quoted])), []);
  assert.deepEqual(previewFiles(diff(["空 格.html", quoted.replace("\\347", "\\346")])), []);
});

test("accept executable changes with and without edits, plus empty blobs in either object format", () => {
  const chmod = "old mode 100644\nnew mode 100755";
  const changed = edit("b.htm").replace("index ", "old mode 100755\nnew mode 100644\nindex ").replace(" 100644\n---", "\n---");
  assert.deepEqual(previewFiles(diff(
    ["a.htm", `${header("a.htm")}\n${chmod}`], ["b.htm", changed],
    ["c.htm", `${header("c.htm")}\nnew file mode 100644\nindex 0000000..e69de29`],
    ["d.htm", `${header("d.htm")}\ndeleted file mode 100755\nindex 473a0f4..0000000`],
  )), [both("a.htm"), both("b.htm"), { path: "c.htm", source: true, target: false },
    { path: "d.htm", source: false, target: true }]);
});

test("hunk content cannot supply or override headers, even across multiple hunks", () => {
  const body = edit("a.html").split("@@")[0] + `@@ -1,2 +1,3 @@ function GIT binary patch
 diff --git a/other b/other
--- /dev/null
+++ /dev/null
+new file mode 120000
@@ -20 +21,3 @@
-deleted file mode 160000
+GIT binary patch
+diff --git a/link b/link
+index 0000000..8baef1b`;
  assert.deepEqual(previewFiles(diff(["a.html", body])), [both("a.html")]);
  assert.deepEqual(previewFiles(diff(["a.html", `${header("a.html")}\n@@ -0,0 +1 @@\n+new file mode 100644`])), []);
});

test("a split raw T record never exposes the regular half or shifts the following file", () => {
  const link = added.replaceAll("new page.HtM\t", "old.html").replaceAll("new page.HtM", "old.html").replace("100755", "120000");
  for (const pair of [deleted + "\n" + link, deleted.replace("100644", "160000") + "\n" + link.replace("120000", "100644")]) {
    assert.deepEqual(previewFiles(diff(["old.html", pair], ["ok.htm", edit("ok.htm")])), [both("ok.htm")]);
  }
});

test("skip binary, non-regular modes, missing or inconsistent metadata and malformed framing", () => {
  const path = "ok.htm", valid = edit(path);
  assert.deepEqual(previewFiles(diff([path, valid, true])), []);
  for (const mode of ["120000", "160000", "040000", "100600"]) {
    assert.deepEqual(previewFiles(diff(
      [path, valid.replace("100644", mode)], ["old.html", deleted.replace("100644", mode)],
      ["new page.HtM", added.replace("100755", mode)], ["m.htm", `${header("m.htm")}\nold mode 100644\nnew mode ${mode}`],
    )), []);
  }
  for (const broken of [
    header(path), valid.replace(" 100644", ""), valid.replace("8baef1b", "0000000"), valid.replace("8baef1b", "0c00383"),
    valid.replace("index ", "old mode 100644\nindex "), valid.replace("index ", "new file mode 100755\nindex "),
    valid.replace("--- a/ok.htm", "--- /dev/null"), valid.replace("+++ b/ok.htm", "+++ b/other.htm"),
    valid.replace("a/ok.htm", "a/other.htm"), valid.replace("@@ -1", "@@ -1,99"), valid.replace("+def", "+d\0ef"),
    valid.split("---")[0] + "GIT binary patch\nliteral 4", valid + "\nBinary files a/ok.htm and b/ok.htm differ",
    valid + "\nnew file mode 100644", valid.split("@@")[0], valid.split("---")[0],
  ]) assert.deepEqual(previewFiles(diff([path, broken])), [], broken);
  for (const broken of [added.replace("0000000", "abcdef0"), added.replace("/dev/null", "a/new page.HtM\t"),
    added.replace("-0,0", "-1"), added.split("---")[0]]) {
    assert.deepEqual(previewFiles(diff(["new page.HtM", broken])), [], broken);
  }
});

test("reject unsafe paths and bound work to the review patch budget", () => {
  for (const path of ["/a.htm", "../a.htm", "a/./a.htm", "a//a.htm", "a\\a.htm", "C:/a.htm", ".GiT/a.htm", "git~1/a.htm",
    "a\0.htm", "a\r.htm", "a\t.htm", "a\u202e.htm", "\ud800.htm", "空".repeat(1400) + ".html"]) {
    assert.deepEqual(previewFiles(diff([path, edit(path)])), [], path);
  }
  const huge = diff(["a.htm", edit("a.htm")], ["b.txt", "x".repeat(2 * 1024 * 1024)]);
  assert.deepEqual(previewFiles(huge), []);
});
