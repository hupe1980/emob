import assert from "node:assert/strict";
import { test } from "node:test";
import { catalogue } from "../src/words.ts";

type Entry = [path: string, word: unknown];
const entries = (node: object, at = ""): Entry[] =>
  Object.entries(node).flatMap(([key, value]): Entry[] =>
    value && typeof value === "object" ? entries(value, `${at}${key}.`) : [[at + key, value]],
  );

test("both languages say every word, with the same parts", () => {
  const de = entries(catalogue.de);
  const en = new Map(entries(catalogue.en));
  assert.deepEqual(
    de.map(([path]) => path),
    [...en.keys()],
  );
  for (const [path, word] of de) {
    const other = en.get(path);
    assert.equal(typeof other, typeof word, path);
    if (typeof word === "string") assert.ok(word.trim() && (other as string).trim(), path);
    if (typeof word === "function") assert.equal((other as () => string).length, word.length, path);
  }
});

test("the desk says du, and no sentence shouts", () => {
  for (const [path, word] of entries(catalogue.de)) {
    // At the start of a sentence "Sie" is a thing just named.
    assert.doesNotMatch(String(word), /[\p{L},;:] (Sie|Ihr(e[mnrs]?)?|Ihnen)\b/u, path);
    if (typeof word === "string") assert.doesNotMatch(word, /!/, path);
  }
});
