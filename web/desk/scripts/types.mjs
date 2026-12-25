// Writes src/api/schema.ts from the JSON Schema deskd's own test writes. `--check` compares instead.
import { readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";

const from = resolve(import.meta.dirname, "../../../services/deskd/desk-api.schema.json");
const to = resolve(import.meta.dirname, "../src/api/schema.ts");
const schema = JSON.parse(readFileSync(from, "utf8"));

const name = (ref) => ref.split("/").pop();
const key = (k) => (/^[a-zA-Z_$][\w$]*$/.test(k) ? k : JSON.stringify(k));
const union = (parts) => [...new Set(parts)].join(" | ");

function type(s) {
  if (s === true) return "unknown";
  if (s.$ref) return name(s.$ref);
  if ("const" in s) return JSON.stringify(s.const);
  if (s.enum) return union(s.enum.map((v) => JSON.stringify(v)));
  if (s.oneOf || s.anyOf) return union((s.oneOf ?? s.anyOf).map(type));
  if (Array.isArray(s.type)) return union(s.type.map((t) => type({ ...s, type: t })));
  switch (s.type) {
    case "null":
    case "boolean":
    case "string":
      return s.type;
    case "integer":
    case "number":
      return "number";
    case "array":
      if (s.prefixItems) return `[${s.prefixItems.map(type).join(", ")}]`;
      return `Array<${type(s.items)}>`;
    case "object": {
      if (!s.properties)
        return s.additionalProperties ? `Record<string, ${type(s.additionalProperties)}>` : "object";
      const required = new Set(s.required);
      const fields = Object.entries(s.properties).map(
        ([k, v]) => `${key(k)}${required.has(k) ? "" : "?"}: ${type(v)}`,
      );
      return `{ ${fields.join("; ")} }`;
    }
    default:
      throw new Error(`desk-api.schema.json: a form this generator does not know: ${JSON.stringify(s)}`);
  }
}

const doc = (s) => (s.description ? `/** ${s.description.replaceAll("\n", " ")} */\n` : "");
const text = [
  "// Generated from services/deskd/desk-api.schema.json by `npm run gen`. Do not edit.",
  ...Object.entries(schema.$defs).map(([k, s]) => `${doc(s)}export type ${k} = ${type(s)};`),
].join("\n");

if (process.argv.includes("--check")) {
  if (readFileSync(to, "utf8") !== `${text}\n`) {
    console.error("✗ src/api/schema.ts is not what deskd serves; run `npm run gen`");
    process.exit(1);
  }
  console.log("✓ types: src/api/schema.ts is what deskd serves");
} else writeFileSync(to, `${text}\n`);
