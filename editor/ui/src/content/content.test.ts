import assert from "node:assert/strict";
import { test } from "node:test";
import type { FileEntry } from "../../../schema/ipc";
import { ancestors, badName, canMoveInto, childFolders, freshName, itemsOf, kindOf, movedPaths, newInstance, renamed, takenNames } from "./content.ts";

const file = (name: string): FileEntry => ({ name, path: `C:/Content/${name}` });
const files = [file("Maps/Boot.fmap"), file("Maps/Sky.fmap"), file("Imported/Helmet.fscene"), file("Imported/Helmet/Materials/Base.fmat"), file("Top.fmat")];
const folders = ["Imported", "Imported/Helmet", "Imported/Helmet/Materials", "Maps", "Empty"];

test("kinds come from the extension", () => {
  assert.equal(kindOf("Maps/Boot.fmap").id, "map");
  assert.equal(kindOf("A.FTEX").id, "texture");
  assert.equal(kindOf("notes.txt").id, "other");
});

test("a folder shows its subfolders and files; a search looks everywhere; the filter hides kinds", () => {
  const top = itemsOf(files, folders, "", "", new Set());
  assert.deepEqual(top.folders, ["Empty", "Imported", "Maps"]);
  assert.deepEqual(
    top.files.map((f) => f.name),
    ["Top.fmat"],
  );
  assert.deepEqual(
    itemsOf(files, folders, "Maps", "", new Set(["map"])).files,
    [],
  );
  const found = itemsOf(files, folders, "Maps", "HEL", new Set());
  assert.deepEqual(found.folders, ["Imported/Helmet"]);
  assert.deepEqual(
    found.files.map((f) => f.name),
    ["Imported/Helmet.fscene"],
  );
  assert.deepEqual(childFolders(folders, "Imported"), ["Imported/Helmet"]);
  assert.deepEqual(ancestors("Imported/Helmet/Materials"), ["Imported", "Imported/Helmet", "Imported/Helmet/Materials"]);
});

test("fresh names, renames keeping the extension, and names Windows refuses", () => {
  const taken = takenNames(files, folders);
  assert.equal(freshName(taken, "Maps", "Boot", "fmap"), "Maps/Boot 2.fmap");
  assert.equal(freshName(taken, "", "empty"), "empty 2");
  assert.equal(freshName(taken, "", "New Folder"), "New Folder");
  assert.equal(renamed("Maps/Boot.fmap", "Start", false), "Maps/Start.fmap");
  assert.equal(renamed("Maps/Boot.fmap", "Start.fmap", false), "Maps/Start.fmap");
  assert.equal(renamed("Imported/Helmet", "Hat", true), "Imported/Hat");
  assert.equal(badName("a/b"), 'A name cannot hold < > : " / \\ | ? *');
  assert.equal(badName("  "), "A name cannot be empty");
  assert.equal(badName("ok name"), null);
});

test("moves go elsewhere, never into themselves", () => {
  assert.equal(canMoveInto(["Maps/Boot.fmap"], "Imported"), true);
  assert.equal(canMoveInto(["Maps/Boot.fmap"], "Maps"), false);
  assert.equal(canMoveInto(["Imported"], "Imported/Helmet"), false);
  assert.equal(canMoveInto(["Imported/Helmet"], ""), true);
});

test("moved paths follow renamed folders and files; deleted ones go", () => {
  const after = [file("Maps/Start.fmap"), file("Props/Helmet.fscene"), file("Props/Helmet/Materials/Base.fmat")];
  assert.deepEqual(
    movedPaths(files, after, [
      ["Maps/Boot.fmap", "Maps/Start.fmap"],
      ["Imported", "Props"],
      ["Top.fmat", null],
    ]),
    [
      ["C:/Content/Maps/Boot.fmap", "C:/Content/Maps/Start.fmap"],
      ["C:/Content/Imported/Helmet.fscene", "C:/Content/Props/Helmet.fscene"],
      ["C:/Content/Imported/Helmet/Materials/Base.fmat", "C:/Content/Props/Helmet/Materials/Base.fmat"],
      ["C:/Content/Top.fmat", null],
    ],
  );
});

test("a material makes a new instance beside it; other files do not", () => {
  assert.equal(kindOf("Props/Red Glossy.fmi").id, "material_instance");
  const red: FileEntry = { name: "Props/Red.fmat", path: "C:/Content/Props/Red.fmat", guid: "r" };
  const made = newInstance(red);
  assert.deepEqual(made, {
    base: "Red Instance",
    ext: "fmi",
    root: { format: "fe.material_instance", schema_version: 1, guid: "", name: "", parent: "r" },
  });
  assert.equal(newInstance({ ...red, guid: null }), undefined, "no GUID to point at");
  assert.equal(newInstance({ name: "Props/Red Instance.fmi", path: "x", guid: "i" }), undefined, "an instance is duplicated instead");
});
