import assert from "node:assert/strict";
import { test } from "node:test";
import { baseName, childPointer, shortenPaths } from "./text.ts";

test("file names of either kind of path", () => {
  assert.equal(baseName("C:\\Content\\Maps\\Boot.fmap"), "Boot.fmap");
  assert.equal(baseName("/content/Maps/Boot.fmap"), "Boot.fmap");
  assert.equal(baseName("Boot.fmap"), "Boot.fmap");
});

test("child pointers escape ~ and /", () => {
  assert.equal(childPointer("", "settings"), "/settings");
  assert.equal(childPointer("/settings/clear_color", 0), "/settings/clear_color/0");
  assert.equal(childPointer("", "a/b~c"), "/a~1b~0c");
});

test("messages name files by their file names, once", () => {
  const file = "C:\\Users\\x\\Temp\\fe-editor-1\\Content\\Maps\\Boot.fmap";
  assert.equal(
    shortenPaths(`${file}: ${file}: schema_version 99 is not supported (expected 1)`),
    "Boot.fmap: schema_version 99 is not supported (expected 1)",
  );
  assert.equal(shortenPaths("cannot read D:/p/Content/A.fmat: missing"), "cannot read A.fmat: missing");
  assert.equal(shortenPaths("nothing at /settings/sun"), "nothing at /settings/sun");
});
