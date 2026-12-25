// The stack's design lint. A component takes every colour, duration and font size from the tokens
// in src/design/, every visible word and accessible name from the catalogue (src/words.ts), and
// every number and date from src/format.ts. The two files the desk shares with the stack are
// copies, never edited here. EMOB_DESK_ROOT points the lint at another tree.
import { createHash } from "node:crypto";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { basename, join, relative, resolve } from "node:path";
import ts from "typescript";

const root = process.env.EMOB_DESK_ROOT ?? resolve(import.meta.dirname, "..");
const src = join(root, "src");
const problems = [];

// A new copy of the stack's files brings its new sums here.
const copies = {
  "stack.css": "d7a372292c8883af2a484a425a88f5fcf7df77947de4ecb8bd00a78f9b7d2843",
  "Icon.tsx": "286decef7325cd409e634e578c6b23236f1a21df190de240b1ed9fd5060903a4",
};
const upstream = resolve(import.meta.dirname, "../../../../open-utility-stack/design");
const stamps = new Set();
for (const [name, sum] of Object.entries(copies)) {
  const copy = readFileSync(join(src, "design", name));
  stamps.add(copy.toString().match(/\b[0-9a-f]{12}\b/)?.[0]);
  if (createHash("sha256").update(copy).digest("hex") !== sum)
    problems.push(`src/design/${name}: edited here; change the stack's design and copy it`);
  if (existsSync(join(upstream, name)) && !copy.equals(readFileSync(join(upstream, name))))
    problems.push(`src/design/${name}: differs from the stack's design; copy it again`);
}
if (stamps.size !== 1 || stamps.has(undefined))
  problems.push("src/design: stack.css and Icon.tsx carry different stamps; copy both");
if (!existsSync(upstream))
  console.log("  design-lint: no open-utility-stack beside this repository, sums only");

const scale = "xs|sm|base|lg|xl|[2-9]xl";
const palette =
  "slate|gray|zinc|neutral|stone|red|orange|amber|yellow|lime|green|emerald|teal|cyan|sky|blue|indigo|violet|purple|fuchsia|pink|rose|black|white";
const everywhere = [
  [/#[0-9a-fA-F]{3,8}\b/, "a raw colour; use a colour token"],
  [/\b(rgba?|hsla?|oklch|oklab|lab|lch)\(/, "a raw colour; use a colour token"],
  [new RegExp(`\\b(bg|text|border|fill|stroke|outline)-(${palette})\\b`), "a raw colour; use a colour token"],
  [/\b\d*\.?\d+m?s\b(?=[\s;,)])/, "a raw duration; use --dur-fade or --dur-move", /\.css$/],
  [/\b\d+(\.\d+)?ms\b/, "a raw duration; use --dur-fade or --dur-move"],
  [/\bduration-(\d|\[)/, "a raw duration; use --dur-fade or --dur-move"],
  [new RegExp(`\\btext-(${scale})\\b|\\btext-\\[`), "an off-ramp font size; use the type ramp"],
  [/font-size|fontSize/, "a raw font size; use the type ramp"],
  [
    /\bfont-(light|medium|bold|black)\b|\btracking-|\buppercase\b|letter-spacing/,
    "type outside the ramp",
    /\.(tsx|css)$/,
  ],
];
const reads = ["format.ts"];

function walk(dir) {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) return entry.name === "design" ? [] : walk(path);
    return /\.(tsx?|css)$/.test(entry.name) && entry.name !== "schema.ts" ? [path] : [];
  });
}

const named = new Set(["aria-label", "title", "placeholder", "alt", "aria-description", "aria-valuetext"]);
const spoken = /\p{L}{2,}/u;

for (const file of walk(src)) {
  const name = relative(src, file);
  const text = readFileSync(file, "utf8");
  const report = (line, why) => problems.push(`src/${name}:${line}: ${why}`);
  text.split("\n").forEach((line, i) => {
    for (const [rule, why, only] of everywhere)
      if ((!only || only.test(name)) && rule.test(line)) report(i + 1, why);
    if (!reads.includes(name) && /\btoFixed\(|\bNumber\(|\bparseFloat\(|\bIntl\./.test(line))
      report(i + 1, "a number formatted in a component; use format.ts");
  });
  // The gallery is a page for the people who build the desk: its captions are its own.
  if (!name.endsWith(".tsx") || basename(name) === "Gallery.tsx") continue;
  const source = ts.createSourceFile(file, text, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
  const at = (node) => source.getLineAndCharacterOfPosition(node.getStart()).line + 1;
  const literal = (node) =>
    node &&
    (ts.isStringLiteralLike(node) ||
      ts.isTemplateExpression(node) ||
      (ts.isJsxExpression(node) && literal(node.expression)));
  const words = (node) =>
    ts.isJsxExpression(node)
      ? words(node.expression)
      : ts.isTemplateExpression(node)
        ? node.head.text + node.templateSpans.map((s) => s.literal.text).join(" ")
        : node.text;
  (function visit(node) {
    // A command to type and a rule's citation are the same in every language.
    if (ts.isJsxElement(node) && /^(code|pre|Cite)$/.test(node.openingElement.tagName.getText())) return;
    if (ts.isJsxText(node) && spoken.test(node.text))
      report(at(node), "a word outside the catalogue; use words.ts");
    if (
      ts.isJsxExpression(node) &&
      !ts.isJsxAttribute(node.parent) &&
      literal(node.expression) &&
      spoken.test(words(node))
    )
      report(at(node), "a word outside the catalogue; use words.ts");
    if (
      ts.isJsxAttribute(node) &&
      named.has(node.name.getText()) &&
      literal(node.initializer) &&
      spoken.test(words(node.initializer))
    )
      report(at(node), `an ${node.name.getText()} written in the component; use words.ts`);
    ts.forEachChild(node, visit);
  })(source);
}

if (problems.length) {
  console.error(`✗ design-lint: ${problems.length} problem(s)\n${problems.map((p) => `  ${p}`).join("\n")}`);
  process.exit(1);
}
console.log("✓ design-lint: tokens, type ramp, catalogue and the stack's own files");
